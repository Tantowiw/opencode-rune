//! Prompts and turns: admission into the inbox, delivery to the agent, streaming text and
//! reasoning into the store and out as events, and the end of a turn
//! (`docs/acp-contract.md` §9.1–§9.2, K1, K5, K6).
//!
//! Rule: write the store first, then broadcast. A `session.step.started` makes the app re-read
//! the page, which must already hold the open step with the text streamed so far.

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::http::Response;
use crate::ids;
use crate::rpc::Outcome;
use crate::session::{self, Finish, Kind, Link, Transcript, TurnEffect, TurnEvent};

impl Bridge {
    /// `POST /api/session/:id/prompt`: admitted at once (`{data: InboxItem}`, `data.id` the
    /// client's id), then sent when the session can take it.
    pub fn admit(&mut self, sid: &str, body: &Value) -> Response {
        let Some(s) = self.sessions.get(sid) else { return Response::error(404, "Session not found") };
        if s.meta.locked {
            return Response::error(409, &format!("This {} session is open in another {} process; close it there first", self.title, self.title));
        }
        let id = body["id"].as_str().filter(|i| !i.is_empty()).map_or_else(|| ids::ascending("msg"), str::to_owned);
        if s.inbox.iter().any(|i| i["id"] == id.as_str()) || s.messages().is_some_and(|m| m.iter().any(|m| m["id"] == id.as_str())) {
            // A retried send of a prompt already taken: the same receipt again.
            let item = s.inbox.iter().find(|i| i["id"] == id.as_str()).cloned().unwrap_or_else(|| json!({ "id": id, "sessionID": sid, "type": "user" }));
            return Response::ok(json!({ "data": item }));
        }
        // Steer and queue both wait for the turn to end: ACP has no way to add to a running turn
        // (decision R5). `delivery` is always present: items without it are dropped by the app
        // (`crates/opencode-kit/src/model/inbox.rs:62`).
        let delivery = match body["delivery"].as_str() {
            Some("queue") => "queue",
            _ => "steer",
        };
        let mut payload = json!({ "text": body["text"].as_str().unwrap_or("") });
        if body["metadata"].is_object() {
            payload["metadata"] = body["metadata"].clone();
        }
        if body["files"].is_array() {
            payload["files"] = body["files"].clone();
        }
        let item = json!({ "id": id, "sessionID": sid, "time": { "created": ids::now_ms() }, "type": "user", "payload": payload, "delivery": delivery });
        if let Some(s) = self.sessions.get_mut(sid) {
            s.inbox.push(item.clone());
        }
        self.emit("session.inbox.enqueued", sid, true, json!({ "inboxID": id, "sessionID": sid, "item": { "type": "user", "payload": payload, "delivery": delivery } }));
        self.pump(sid);
        Response::ok(json!({ "data": item }))
    }

    /// Moves `sid` on: loads it if prompts wait on an unloaded session, sends the next prompt
    /// when it's idle and live, fails the waiting prompts when it can't be reached.
    pub fn pump(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else { return };
        if s.inbox.is_empty() || !s.turn.idle() {
            return;
        }
        match &s.link {
            Link::Creating { .. } | Link::Loading { .. } => {}
            Link::Unloaded => {
                if self.agent.ready() {
                    self.request_load(sid);
                } else if !self.agent.pending() {
                    let why = self.agent.why();
                    self.fail_inbox(sid, &why);
                }
            }
            Link::Failed { message } => {
                let message = message.clone();
                self.fail_inbox(sid, &message);
            }
            Link::Active => {
                if self.agent.ready() {
                    self.deliver(sid, true);
                } else if !self.agent.pending() {
                    let why = self.agent.why();
                    self.fail_inbox(sid, &why);
                }
            }
        }
    }

    /// Sends the next inbox item: `[execution.started] → inbox.delivered → step.started`, then
    /// `session/prompt`. `new_run`: no run is going (a run goes on while prompts wait).
    fn deliver(&mut self, sid: &str, new_run: bool) {
        self.ensure_transcript(sid);
        let (agent, now) = (self.name.clone(), ids::now_ms());
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if matches!(s.transcript, Transcript::Unknown) {
            s.transcript = Transcript::Known(Vec::new());
        }
        if s.inbox.is_empty() {
            return;
        }
        let item = s.inbox.remove(0);
        let id = item["id"].as_str().unwrap_or("").to_owned();
        let text = item["payload"]["text"].as_str().unwrap_or("").to_owned();
        // A prompt that waited keeps its id but takes its delivery time, so it sorts after the
        // work it waited behind (`crates/opencode-kit/src/model/parse.rs:188-200`).
        let mut user = json!({ "id": id, "time": { "created": now }, "type": "user", "text": text });
        if item["payload"]["metadata"].is_object() {
            user["metadata"] = item["payload"]["metadata"].clone();
        }
        let assistant = ids::ascending("msg");
        let model = json!({ "id": agent, "providerID": agent, "variant": "default" });
        // The reply starts after the prompt, as the server's does, so the two never tie on time.
        let reply = json!({ "id": assistant, "type": "assistant", "agent": agent, "model": model, "time": { "created": now + 1 }, "content": [] });
        if let Some(messages) = s.messages_mut() {
            messages.push(user.clone());
            messages.push(reply.clone());
        }
        if new_run {
            s.meta.busy = Some(now);
        }
        s.meta.updated = now;
        let acp = s.acp.clone().unwrap_or_default();
        session::step(&mut s.turn, TurnEvent::Started { assistant: assistant.clone() });
        self.own(sid);
        self.persist(sid, &[user]);
        if new_run {
            self.emit("session.execution.started", sid, false, json!({ "sessionID": sid }));
        }
        self.emit("session.inbox.delivered", sid, true, json!({ "sessionID": sid, "inboxID": id }));
        self.emit("session.step.started", sid, true, json!({ "sessionID": sid, "agent": agent, "model": model, "assistantMessageID": assistant, "started": now + 1 }));
        let params = json!({ "sessionId": acp, "prompt": [{ "type": "text", "text": text }] });
        self.request("session/prompt", params, crate::rpc::Purpose::Prompt { sid: sid.to_owned() }, None);
    }

    /// Prompts that can't reach the agent: each runs and fails at once, so the app shows why.
    fn fail_inbox(&mut self, sid: &str, message: &str) {
        while self.sessions.get(sid).is_some_and(|s| !s.inbox.is_empty() && s.turn.idle()) {
            self.deliver_offline(sid);
            self.turn_event(sid, TurnEvent::Ended(Finish::Failed(message.to_owned())));
        }
    }

    /// [`Bridge::deliver`] without the agent: the turn exists only to fail.
    fn deliver_offline(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if matches!(s.transcript, Transcript::Unknown) {
            s.transcript = Transcript::Known(Vec::new());
        }
        let item = s.inbox.remove(0);
        let (now, agent) = (ids::now_ms(), self.name.clone());
        let id = item["id"].as_str().unwrap_or("").to_owned();
        let user = json!({ "id": id, "time": { "created": now }, "type": "user", "text": item["payload"]["text"] });
        let assistant = ids::ascending("msg");
        let model = json!({ "id": agent, "providerID": agent, "variant": "default" });
        if let Some(messages) = s.messages_mut() {
            messages.push(user);
            messages.push(json!({ "id": assistant, "type": "assistant", "agent": agent, "model": model, "time": { "created": now }, "content": [] }));
        }
        session::step(&mut s.turn, TurnEvent::Started { assistant: assistant.clone() });
        self.emit("session.execution.started", sid, false, json!({ "sessionID": sid }));
        self.emit("session.inbox.delivered", sid, true, json!({ "sessionID": sid, "inboxID": id }));
        self.emit("session.step.started", sid, true, json!({ "sessionID": sid, "agent": agent, "model": model, "assistantMessageID": assistant, "started": now }));
    }

    /// A `session/update` from the agent.
    pub fn on_update(&mut self, sid: &str, update: &Value) {
        if matches!(self.sessions.get(sid).map(|s| &s.link), Some(Link::Loading { .. })) {
            self.replay_update(sid, update);
            return;
        }
        match update["sessionUpdate"].as_str() {
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let Some(text) = update["content"]["text"].as_str().filter(|t| !t.is_empty()) else { return };
                let kind = if kind == "agent_message_chunk" { Kind::Text } else { Kind::Reasoning };
                self.chunk(sid, kind, text);
            }
            // Tool calls are Fase 2; for now one only ends the open text block.
            Some("tool_call") => self.turn_event(sid, TurnEvent::Boundary),
            Some("session_info_update") => {
                let Some(title) = update["title"].as_str().filter(|t| !t.is_empty()) else { return };
                self.rename(sid, title);
            }
            _ => {}
        }
    }

    pub fn rename(&mut self, sid: &str, title: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if s.meta.title == title {
            return;
        }
        s.meta.title = title.to_owned();
        self.save_map();
        self.emit("session.renamed", sid, true, json!({ "sessionID": sid, "title": title }));
    }

    fn chunk(&mut self, sid: &str, kind: Kind, text: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let effects = session::step(&mut s.turn, TurnEvent::Chunk(kind));
        self.apply(sid, effects, text);
    }

    pub fn turn_event(&mut self, sid: &str, event: TurnEvent) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let effects = session::step(&mut s.turn, event);
        self.apply(sid, effects, "");
    }

    /// Runs a turn's effects: store first, then the event.
    fn apply(&mut self, sid: &str, effects: Vec<TurnEffect>, text: &str) {
        let now = ids::now_ms();
        let Some(assistant) = self.sessions.get(sid).and_then(|s| s.turn.live().map(|l| l.assistant.clone())).or_else(|| self.last_assistant(sid)) else { return };
        for effect in effects {
            match effect {
                TurnEffect::FirstToken => {
                    if let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(&assistant)) {
                        m["time"]["firstToken"] = now.into();
                    }
                    self.emit("session.step.first-token", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant }));
                }
                TurnEffect::Open(kind, ordinal) => {
                    if let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(&assistant))
                        && let Some(parts) = m["content"].as_array_mut()
                    {
                        parts.push(match kind {
                            Kind::Text => json!({ "type": "text", "text": "" }),
                            Kind::Reasoning => json!({ "type": "reasoning", "text": "", "time": { "created": now } }),
                        });
                    }
                    let ty = format!("session.{}.started", kind.part());
                    self.emit(&ty, sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "ordinal": ordinal }));
                }
                TurnEffect::Delta(kind, ordinal) => {
                    if let Some(part) = self.part(sid, &assistant, kind, ordinal) {
                        let mut s = part["text"].as_str().unwrap_or("").to_owned();
                        s.push_str(text);
                        part["text"] = s.into();
                    }
                    let ty = format!("session.{}.delta", kind.part());
                    self.emit(&ty, sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "ordinal": ordinal, "delta": text }));
                }
                TurnEffect::Close(kind, ordinal) => {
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
                    if let Some(acp) = self.sessions.get(sid).and_then(|s| s.acp.clone()) {
                        self.notify("session/cancel", json!({ "sessionId": acp }));
                    }
                }
                TurnEffect::Finished(finish) => self.finish(sid, &assistant, finish),
            }
        }
    }

    fn last_assistant(&self, sid: &str) -> Option<String> {
        let messages = self.sessions.get(sid)?.messages()?;
        messages.iter().rev().find(|m| m["type"] == "assistant").and_then(|m| m["id"].as_str()).map(str::to_owned)
    }

    /// The `ordinal`-th part of `kind` in the assistant message (`ordinal` counts per kind).
    fn part(&mut self, sid: &str, assistant: &str, kind: Kind, ordinal: u32) -> Option<&mut Value> {
        let m = self.sessions.get_mut(sid)?.message_mut(assistant)?;
        m["content"].as_array_mut()?.iter_mut().filter(|p| p["type"] == kind.part()).nth(ordinal as usize)
    }

    /// The agent answered `session/prompt` (or can't).
    pub fn on_prompt_done(&mut self, sid: &str, outcome: Outcome) {
        let finish = match &outcome {
            Outcome::Answered(Ok(v)) => match v["stopReason"].as_str() {
                Some("end_turn") => Finish::Succeeded,
                Some("cancelled") => Finish::Interrupted,
                Some(other) => Finish::Failed(format!("{} stopped: {other}", self.title)),
                None => Finish::Failed("no stopReason".into()),
            },
            Outcome::Answered(Err(e)) => Finish::Failed(e.message.clone()),
            Outcome::AgentGone => Finish::Failed(self.agent.why()),
            Outcome::TimedOut => Finish::Failed("timed out".into()),
        };
        if let (Outcome::Answered(Ok(v)), Some(assistant)) = (&outcome, self.sessions.get(sid).and_then(|s| s.turn.live().map(|l| l.assistant.clone()))) {
            let usage = &v["usage"];
            let read = usage["cachedReadTokens"].as_i64().unwrap_or(0);
            let tokens = json!({
                "input": (usage["inputTokens"].as_i64().unwrap_or(0) - read).max(0),
                "output": usage["outputTokens"].as_i64().unwrap_or(0),
                "reasoning": 0,
                "cache": { "read": read, "write": 0 },
            });
            if let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(&assistant)) {
                m["tokens"] = tokens;
            }
        }
        self.turn_event(sid, TurnEvent::Ended(finish));
    }

    /// The end of a turn: its step's end, then the next waiting prompt in the same run, or the
    /// run's end (`idle` message and `session.execution.*` with one shared id suffix).
    fn finish(&mut self, sid: &str, assistant: &str, finish: Finish) {
        let now = ids::now_ms();
        let tokens = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)).map(|m| {
            m["time"]["streamed"] = now.into();
            m["time"]["completed"] = now.into();
            if m["tokens"].is_null() {
                m["tokens"] = json!({ "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
            }
            match &finish {
                Finish::Succeeded => {
                    m["finish"] = "stop".into();
                    m["rawFinish"] = "end_turn".into();
                    m["cost"] = 0.into();
                }
                Finish::Interrupted => {
                    m["finish"] = "error".into();
                    m["error"] = json!({ "type": "aborted", "message": "Step interrupted" });
                }
                Finish::Failed(message) => {
                    m["finish"] = "error".into();
                    m["error"] = json!({ "type": "error", "message": message });
                }
            }
            m["tokens"].clone()
        });
        let tokens = tokens.unwrap_or_else(|| json!({}));
        let error = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)).map(|m| m["error"].clone()).unwrap_or(Value::Null);
        if let Some(m) = self.sessions.get_mut(sid).and_then(|s| s.message_mut(assistant)).map(|m| m.clone()) {
            self.persist(sid, &[m]);
        }
        self.emit("session.step.streamed", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant }));
        match &finish {
            Finish::Succeeded => self.emit("session.step.ended", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "finish": "stop", "rawFinish": "end_turn", "tokens": tokens, "cost": 0 })),
            _ => self.emit("session.step.failed", sid, true, json!({ "sessionID": sid, "assistantMessageID": assistant, "error": error, "tokens": tokens, "cost": 0 })),
        }
        self.emit("session.usage.updated", sid, false, json!({ "sessionID": sid, "cost": 0, "tokens": tokens }));
        let more = self.sessions.get(sid).is_some_and(|s| !s.inbox.is_empty() && matches!(s.link, Link::Active));
        if finish == Finish::Succeeded && more && self.agent.ready() {
            self.deliver(sid, false);
            return;
        }
        let (idle_id, event_id) = ids::pair();
        let outcome = match &finish {
            Finish::Succeeded => "succeeded",
            Finish::Interrupted => "interrupted",
            Finish::Failed(_) => "failed",
        };
        let idle = json!({ "id": idle_id, "time": { "created": now }, "type": "idle", "outcome": outcome });
        if let Some(s) = self.sessions.get_mut(sid) {
            if let Some(messages) = s.messages_mut() {
                messages.push(idle.clone());
            }
            s.meta.idle = Some(now);
            s.meta.updated = now;
            s.meta.outcome = Some(outcome.to_owned());
        }
        self.persist(sid, &[idle]);
        self.save_map();
        match finish {
            Finish::Succeeded => self.emit_as(event_id, "session.execution.succeeded", sid, false, json!({ "sessionID": sid })),
            Finish::Interrupted => self.emit_as(event_id, "session.execution.interrupted", sid, false, json!({ "sessionID": sid, "reason": "user" })),
            Finish::Failed(message) => self.emit_as(event_id, "session.execution.failed", sid, false, json!({ "sessionID": sid, "error": { "message": message } })),
        }
        // Prompts still waiting after a stop or a failure start a run of their own (contract §12).
        self.pump(sid);
    }

    /// `POST …/interrupt`: `{interrupted}` says whether a turn was stopped.
    pub fn interrupt(&mut self, sid: &str) -> Response {
        let running = self.sessions.get(sid).is_some_and(|s| matches!(s.turn, session::Turn::Prompting(_) | session::Turn::Streaming(_)));
        if running {
            self.turn_event(sid, TurnEvent::Cancel);
        }
        Response::ok(json!({ "interrupted": running }))
    }
}
