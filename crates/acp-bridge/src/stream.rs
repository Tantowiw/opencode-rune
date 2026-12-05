//! The agent's `session/update`s of a live session: text and reasoning streamed into the store
//! and out as events (`docs/acp-contract.md` §9.2), tool calls and plans as tool parts (§9.3,
//! §9.4), titles and usage.

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::ids;
use crate::link::{Link, Loading};
use crate::tools::{self, Part, Tool, ToolEffect, ToolState};
use crate::turn::{self, Kind, TurnEffect, TurnEvent};

impl Bridge {
    /// A `session/update` from the agent for `sid`.
    pub fn on_update(&mut self, sid: &str, update: &Value) {
        // What the session runs with, live or replayed (`config`).
        match update["sessionUpdate"].as_str() {
            Some("config_option_update") => {
                self.learn_catalog(&update["configOptions"], false);
                self.config_seen(sid, crate::config::Picks::read(&update["configOptions"]));
                return;
            }
            Some("current_mode_update") => {
                if !self.follows_modes() {
                    return;
                }
                let mode = update["currentModeId"].as_str().map(str::to_owned);
                self.config_seen(sid, crate::config::Picks { mode, ..Default::default() });
                return;
            }
            _ => {}
        }
        // The startup text the agent announced in its `session/new` answer (pi-acp): sent once
        // after it, outside any turn, but it can reach a prompt the app sent at once.
        if update["sessionUpdate"] == "agent_message_chunk"
            && let Some(acp) = self.sessions.get(sid).and_then(crate::session::Session::acp)
            && self.preludes.get(&acp).is_some_and(|t| update["content"]["text"].as_str() == Some(t.as_str()))
        {
            self.preludes.remove(&acp);
            return;
        }
        if matches!(self.sessions.get(sid).map(|s| &s.link), Some(Link::Loading { phase: Loading::Requested { .. }, .. })) {
            self.replay_update(sid, update);
            return;
        }
        match update["sessionUpdate"].as_str() {
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let Some(text) = update["content"]["text"].as_str().filter(|t| !t.is_empty()) else { return };
                let kind = if kind == "agent_message_chunk" { Kind::Text } else { Kind::Reasoning };
                let Some(s) = self.sessions.get_mut(sid) else { return };
                let effects = turn::step(&mut s.turn, TurnEvent::Chunk(kind));
                self.apply(sid, effects, text);
            }
            Some(kind @ ("tool_call" | "tool_call_update")) => {
                if kind == "tool_call" {
                    self.turn_event(sid, TurnEvent::Output);
                }
                let acp_call = update["toolCallId"].as_str().unwrap_or("").to_owned();
                self.tool_update(sid, &acp_call, update, kind == "tool_call");
            }
            Some("plan") => {
                self.turn_event(sid, TurnEvent::Output);
                let mut plan = Tool::new("plan", ids::ascending("call"));
                plan.raw = json!({ "tool": "todo_write", "rawInput": tools::todos(update) });
                self.track_tool(sid, plan, &json!({ "status": "completed" }));
            }
            // Devin reports no cost (contract K9); omp's cost (`cost.amount`, §13 O10) isn't read
            // yet: the app's session cost stays 0. Subagent contexts repeat the root's report.
            Some("usage_update") if update["_meta"]["cognition.ai/subagent_context"].is_null() => {
                if self.sessions.get(sid).is_some_and(|s| !s.turn.idle()) {
                    self.emit("session.usage.updated", sid, false, json!({ "sessionID": sid, "cost": 0 }));
                }
            }
            Some("session_info_update") => {
                let Some(title) = update["title"].as_str().filter(|t| !t.is_empty()) else { return };
                self.rename(sid, title);
            }
            _ => {}
        }
    }

    /// A `tool_call` / `tool_call_update` for agent call `acp_call` of the running turn. An
    /// update for a call the turn never saw is dropped.
    pub(crate) fn tool_update(&mut self, sid: &str, acp_call: &str, update: &Value, is_call: bool) {
        let Some(live) = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()) else { return };
        let tool = match live.tools.iter().position(|t| t.acp == acp_call) {
            Some(i) => live.tools.remove(i),
            None if is_call => Tool::new(acp_call, ids::ascending("call")),
            None => return,
        };
        self.track_tool(sid, tool, update);
    }

    /// Takes `update` into `tool`, syncs its parts in the transcript, steps its state, and puts
    /// it back in the running turn.
    fn track_tool(&mut self, sid: &str, mut tool: Tool, update: &Value) {
        let mut events = tool.merge(update);
        // A call the user refused in the dock fails as a rejection, marked or not.
        if self.sessions.get(sid).and_then(|s| s.turn.live()).is_some_and(|l| crate::permission::refused(&l.asks, &tool.acp)) {
            for event in &mut events {
                if let tools::ToolEvent::Fail { rejected } = event {
                    *rejected = true;
                }
            }
        }
        let dirs = self.dirs(sid);
        let Some(live) = self.sessions.get(sid).and_then(|s| s.turn.live()) else { return };
        let (assistant, mut budget) = (live.assistant.clone(), live.budget);
        let now = ids::now_ms();
        // New parts appear (in the call's current state); a running call's changed input is said
        // again; a finished call's parts stay as they ended. A changed input gives back what the
        // old one cost before it is fitted, and is said again only when what is stored changes.
        for (n, (name, input)) in tool.describe(&dirs).into_iter().enumerate() {
            let source = tools::digest(&input);
            match tool.parts.get_mut(n) {
                None => {
                    let id = tool.part_id(n);
                    let (input, cost) = tools::fit(input, &mut budget);
                    self.part_write(sid, &assistant, &id, |content| content.push(json!({ "type": "tool", "id": id, "name": name, "executed": false, "state": { "status": "pending", "input": input }, "time": { "created": now } })));
                    self.emit("session.tool.input.started", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "id": id, "name": name }));
                    tool.parts.push(Part { id, name, input, source, cost });
                    for effect in tool.state.catch_up() {
                        self.part_effect(sid, &assistant, &tool, n, effect);
                    }
                }
                Some(part) if part.source != source && !tool.state.terminal() => {
                    let mut trial = budget + part.cost;
                    let (fitted, cost) = tools::fit(input, &mut trial);
                    budget = trial;
                    (part.source, part.cost) = (source, cost);
                    if fitted == part.input {
                        continue;
                    }
                    part.input = fitted;
                    if matches!(tool.state, ToolState::Running { .. }) {
                        self.part_effect(sid, &assistant, &tool, n, ToolEffect::Called);
                    } else {
                        let (id, input) = (tool.parts[n].id.clone(), tool.parts[n].input.clone());
                        self.part_state(sid, &assistant, &id, |state| state["input"] = input);
                    }
                }
                Some(_) => {}
            }
        }
        // A finishing call's output is charged to the message before it is written (m6).
        if events.iter().any(|e| matches!(e, tools::ToolEvent::Complete | tools::ToolEvent::Fail { .. })) {
            tool.spend_output(&mut budget);
        }
        for event in events {
            let effects = tools::step(&mut tool.state, event);
            self.tool_effects(sid, &assistant, &tool, effects);
        }
        // Live output of a running shell.
        if matches!(tool.state, ToolState::Running { .. }) && tool.output_digest() != tool.shown {
            tool.shown = tool.output_digest();
            let shells: Vec<String> = tool.parts.iter().filter(|p| p.name == "shell").map(|p| p.id.clone()).collect();
            for id in shells {
                let metadata = tool.metadata("shell");
                self.part_state(sid, &assistant, &id, |state| state["metadata"] = metadata.clone());
                self.emit("session.tool.progress", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "id": id, "metadata": metadata }));
            }
        }
        tool.settle();
        if let Some(live) = self.sessions.get_mut(sid).and_then(|s| s.turn.live_mut()) {
            live.budget = budget;
            live.tools.push(tool);
        }
    }

    /// Runs a tool's effects on all its parts.
    pub fn tool_effects(&mut self, sid: &str, assistant: &str, tool: &Tool, effects: Vec<ToolEffect>) {
        for effect in effects {
            for n in 0..tool.parts.len() {
                self.part_effect(sid, assistant, tool, n, effect);
            }
        }
    }

    /// One effect on part `n`: store first, then the event. The input goes out once, with
    /// `called` (the app doesn't read `input.ended`).
    fn part_effect(&mut self, sid: &str, assistant: &str, tool: &Tool, n: usize, effect: ToolEffect) {
        let now = ids::now_ms();
        let Some(Part { id, name, input, .. }) = tool.parts.get(n) else { return };
        match effect {
            ToolEffect::Called => {
                self.part_state(sid, assistant, id, |state| (state["status"], state["input"]) = ("running".into(), input.clone()));
                self.part_time(sid, assistant, id, "ran", now);
                self.emit("session.tool.called", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "id": id, "input": input, "executed": false }));
            }
            ToolEffect::Succeeded => {
                let content = if tool.output.is_empty() { json!([]) } else { json!([{ "type": "text", "text": tool.output }]) };
                let metadata = tool.metadata(name);
                self.part_state(sid, assistant, id, |state| (state["status"], state["content"], state["metadata"]) = ("completed".into(), content.clone(), metadata.clone()));
                self.part_time(sid, assistant, id, "completed", now);
                self.emit("session.tool.success", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "id": id, "content": content, "metadata": metadata, "executed": false }));
            }
            ToolEffect::Failed | ToolEffect::Cancelled => {
                let error = tool.error();
                self.part_state(sid, assistant, id, |state| (state["status"], state["error"]) = ("error".into(), error.clone()));
                self.part_time(sid, assistant, id, "completed", now);
                self.emit("session.tool.failed", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "id": id, "error": error, "executed": false }));
            }
        }
    }

    /// Edits the assistant message's content array (`write` gets it when the part `id` isn't there yet).
    fn part_write(&mut self, sid: &str, assistant: &str, id: &str, write: impl FnOnce(&mut Vec<Value>)) {
        if let Some(content) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)).and_then(|m| m["content"].as_array_mut())
            && !content.iter().any(|p| p["id"] == id)
        {
            write(content);
        }
    }

    fn part_state(&mut self, sid: &str, assistant: &str, id: &str, edit: impl FnOnce(&mut Value)) {
        if let Some(part) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)).and_then(|m| m["content"].as_array_mut()).and_then(|c| c.iter_mut().find(|p| p["id"] == id)) {
            edit(&mut part["state"]);
        }
    }

    fn part_time(&mut self, sid: &str, assistant: &str, id: &str, key: &str, at: i64) {
        if let Some(part) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)).and_then(|m| m["content"].as_array_mut()).and_then(|c| c.iter_mut().find(|p| p["id"] == id)) {
            part["time"][key] = at.into();
        }
    }

    pub fn rename(&mut self, sid: &str, title: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let title = s.meta.titled(title);
        let title = title.as_str();
        if s.meta.title == title {
            return;
        }
        s.meta.title = title.to_owned();
        self.save_map();
        self.emit("session.renamed", sid, true, json!({ "sessionID": sid, "title": title }));
    }

    /// Steps `sid`'s turn and runs the effects.
    pub fn turn_event(&mut self, sid: &str, event: TurnEvent) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let effects = turn::step(&mut s.turn, event);
        self.apply(sid, effects, "");
    }

    /// Runs a turn's effects: store first, then the event. `text` is the chunk a `Delta` adds.
    fn apply(&mut self, sid: &str, effects: Vec<TurnEffect>, text: &str) {
        let now = ids::now_ms();
        for effect in effects {
            match effect {
                TurnEffect::FirstToken { assistant } => {
                    if let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(&assistant)) {
                        m["time"]["firstToken"] = now.into();
                    }
                    self.emit("session.step.first-token", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant }));
                }
                TurnEffect::Open { assistant, kind, ordinal } => {
                    if let Some(parts) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(&assistant)).and_then(|m| m["content"].as_array_mut()) {
                        parts.push(match kind {
                            Kind::Text => json!({ "type": "text", "text": "" }),
                            Kind::Reasoning => json!({ "type": "reasoning", "text": "", "time": { "created": now } }),
                        });
                    }
                    let ty = format!("session.{}.started", kind.part());
                    self.emit(&ty, sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "ordinal": ordinal }));
                }
                TurnEffect::Delta { assistant, kind, ordinal } => {
                    if let Some(part) = self.part(sid, &assistant, kind, ordinal) {
                        let mut s = part["text"].as_str().unwrap_or("").to_owned();
                        s.push_str(text);
                        part["text"] = s.into();
                    }
                    let ty = format!("session.{}.delta", kind.part());
                    self.emit(&ty, sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "ordinal": ordinal, "delta": text }));
                }
                TurnEffect::Close { assistant, kind, ordinal } => {
                    let mut full = String::new();
                    if let Some(part) = self.part(sid, &assistant, kind, ordinal) {
                        full = part["text"].as_str().unwrap_or("").to_owned();
                        if kind == Kind::Reasoning {
                            part["time"]["completed"] = now.into();
                        }
                    }
                    let ty = format!("session.{}.ended", kind.part());
                    self.emit(&ty, sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "ordinal": ordinal, "text": full }));
                }
                TurnEffect::SendCancel => {
                    if let Some(acp) = self.sessions.get(sid).and_then(crate::session::Session::acp) {
                        self.send_line(&crate::rpc::notification("session/cancel", json!({ "sessionId": acp })));
                    }
                    // Waiting permission requests don't wait for the agent's answer to the cancel.
                    self.cancel_asks(sid);
                }
                TurnEffect::Finished { live, finish } => self.finish(sid, live, finish),
            }
        }
    }

    /// The `ordinal`-th part of `kind` in the assistant message (`ordinal` counts per kind).
    fn part(&mut self, sid: &str, assistant: &str, kind: Kind, ordinal: u32) -> Option<&mut Value> {
        let m = self.sessions.get_mut(sid)?.message_mut(assistant)?;
        m["content"].as_array_mut()?.iter_mut().filter(|p| p["type"] == kind.part()).nth(ordinal as usize)
    }
}
