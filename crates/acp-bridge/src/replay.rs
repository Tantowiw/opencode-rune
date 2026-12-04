//! The history `session/load` streams back before it answers, shaped as OpenCode's page. Devin's
//! replay drops diffs and tool inputs (`docs/acp-contract.md` K14), so only what it keeps is
//! shown: text, reasoning, and tool calls with the input it still carries (an edit shows as its
//! file's row without a diff).
//!
//! omp's replay carries no times and no client message ids: its messages are timed from when the
//! session began (`since`, from its UUIDv7 id), a millisecond apart, and a user message ends
//! where its `messageId` changes.
//!
//! Ids are deterministic (the agent's session id and the update's position), so a session the
//! bridge doesn't own gets the same message ids every time it is loaded: the app merges pages by
//! id, and fresh ids would show the history twice.

use serde_json::{Value, json};

use crate::ids;
use crate::tools::{self, Tool, ToolEvent, ToolState};

#[derive(Debug, Default)]
pub struct Replay {
    messages: Vec<Value>,
    last: i64,
    /// When the session began: the clock of updates without a time of their own (omp). Updates
    /// with one (Devin's) keep theirs.
    base: i64,
    /// Ids made so far: each new message's seed.
    minted: u64,
    /// The agent's session id, the other half of each seed.
    acp: String,
    open: Open,
    /// Tool calls of the open assistant message.
    tools: Vec<Tool>,
    /// Tool input bytes the open assistant message may still carry.
    budget: usize,
}

#[derive(Debug, Default)]
enum Open {
    #[default]
    Nothing,
    User { index: usize, client: String },
    Assistant { index: usize },
}

impl Replay {
    /// A replay whose untimed updates count from `since` (ms since the epoch; 0 when unknown).
    pub fn since(since: i64) -> Replay {
        Replay { base: since.max(0), ..Replay::default() }
    }

    pub fn push(&mut self, update: &Value, agent: &str, acp: &str) {
        if self.acp.is_empty() {
            self.acp = acp.to_owned();
        }
        let stamp = update["_meta"]["cognition.ai/timestamp"].as_str().and_then(ids::parse_iso_ms);
        let text = update["content"]["text"].as_str().unwrap_or("");
        match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => {
                let client = update["_meta"]["cognition.ai/clientMessageId"].as_str().or_else(|| update["messageId"].as_str()).unwrap_or("").to_owned();
                if let Open::User { index, client: open } = &self.open
                    && *open == client
                {
                    let index = *index;
                    append(&mut self.messages[index]["text"], text);
                    return;
                }
                self.close();
                let at = self.at(stamp);
                let id = self.id(at);
                self.messages.push(json!({ "id": id, "time": { "created": at }, "type": "user", "text": text }));
                self.open = Open::User { index: self.messages.len() - 1, client };
            }
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let part = if kind == "agent_message_chunk" { "text" } else { "reasoning" };
                let index = self.assistant(agent, stamp);
                let at = self.at(stamp);
                let Some(parts) = self.messages[index]["content"].as_array_mut() else { return };
                match parts.last_mut().filter(|p| p["type"] == part) {
                    Some(last) => append(&mut last["text"], text),
                    None => parts.push(if part == "text" { json!({ "type": "text", "text": text }) } else { json!({ "type": "reasoning", "text": text, "time": { "created": at, "completed": at } }) }),
                }
            }
            Some(kind @ ("tool_call" | "tool_call_update")) => {
                let acp_call = update["toolCallId"].as_str().unwrap_or("").to_owned();
                let index = self.assistant(agent, stamp);
                let at = self.at(stamp);
                let mut tool = match self.tools.iter().position(|t| t.acp == acp_call) {
                    Some(i) => self.tools.remove(i),
                    None if kind == "tool_call" => {
                        self.minted += 1;
                        Tool::new(&acp_call, ids::ascending_seeded("call", at, ids::fnv1a(self.acp.as_bytes(), self.minted)))
                    }
                    None => return,
                };
                let events = tool.merge(update);
                // Replayed diffs are empty (contract K14): without them an edit is just its row.
                if tool.raw["diffs"].as_array().is_some_and(|d| d.iter().all(|d| d["newText"].as_str().is_none_or(str::is_empty))) {
                    tool.raw["diffs"] = Value::Null;
                }
                for event in events {
                    tools::step(&mut tool.state, event);
                }
                self.write_tool(index, &tool, at);
                self.tools.push(tool);
            }
            _ => {}
        }
    }

    /// Writes `tool`'s parts into message `index` as they stand.
    fn write_tool(&mut self, index: usize, tool: &Tool, at: i64) {
        let Some(content) = self.messages[index]["content"].as_array_mut() else { return };
        for (n, (name, input)) in tool.describe(&[]).into_iter().enumerate() {
            let id = tool.part_id(n);
            // A part written before gives back what its stored input cost, then the input as it
            // stands now is fitted (a call's input can grow over its updates).
            if let Some(old) = content.iter().find(|p| p["id"] == id.as_str()) {
                self.budget += old["state"]["input"].to_string().len();
            }
            let (input, _) = tools::fit(input, &mut self.budget);
            let mut state = json!({ "status": tool.status(), "input": input });
            match tool.state {
                ToolState::Completed { .. } => {
                    state["metadata"] = tool.metadata(&name);
                    if !tool.output.is_empty() {
                        state["content"] = json!([{ "type": "text", "text": tool.output }]);
                    }
                }
                ToolState::Failed { .. } | ToolState::Cancelled => state["error"] = tool.error(),
                ToolState::Pending | ToolState::Running { .. } => {}
            }
            let part = json!({ "type": "tool", "id": id, "name": name, "executed": false, "state": state, "time": { "created": at } });
            match content.iter_mut().find(|p| p["id"] == id.as_str()) {
                Some(slot) => *slot = part,
                None => content.push(part),
            }
        }
    }

    /// The open assistant message, made when the agent starts answering.
    fn assistant(&mut self, agent: &str, stamp: Option<i64>) -> usize {
        if let Open::Assistant { index } = self.open {
            return index;
        }
        let at = self.at(stamp);
        let id = self.id(at);
        self.messages.push(json!({
            "id": id, "type": "assistant", "agent": agent,
            "model": { "id": agent, "providerID": agent, "variant": "default" },
            "time": { "created": at }, "content": [],
        }));
        let index = self.messages.len() - 1;
        self.open = Open::Assistant { index };
        self.budget = tools::MESSAGE_BUDGET;
        index
    }

    fn id(&mut self, at: i64) -> String {
        self.minted += 1;
        ids::ascending_seeded("msg", at, ids::fnv1a(self.acp.as_bytes(), self.minted))
    }

    /// A strictly increasing time: the update's own stamp when it has one.
    fn at(&mut self, stamp: Option<i64>) -> i64 {
        let floor = if stamp.is_some() { self.last } else { self.last.max(self.base) };
        let at = stamp.unwrap_or(floor + 1).max(floor + 1);
        self.last = at;
        at
    }

    /// Ends the open assistant message and records the run's end as OpenCode's `idle` message.
    fn close(&mut self) {
        if let Open::Assistant { index } = self.open {
            let at = self.last;
            // Calls the history never saw finish ended with the run.
            for mut tool in std::mem::take(&mut self.tools) {
                if !tools::step(&mut tool.state, ToolEvent::Cancel).is_empty() {
                    self.write_tool(index, &tool, at);
                }
            }
            self.messages[index]["time"]["completed"] = at.into();
            self.messages[index]["finish"] = "stop".into();
            let idle = self.at(None);
            let id = self.id(idle);
            self.messages.push(json!({ "id": id, "time": { "created": idle }, "type": "idle", "outcome": "succeeded" }));
        }
        self.open = Open::Nothing;
    }

    pub fn finish(mut self) -> Vec<Value> {
        self.close();
        self.messages
    }
}

fn append(slot: &mut Value, text: &str) {
    let mut s = slot.as_str().unwrap_or("").to_owned();
    s.push_str(text);
    *slot = s.into();
}
