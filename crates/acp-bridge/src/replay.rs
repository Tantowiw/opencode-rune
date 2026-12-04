//! The history `session/load` streams back before it answers, shaped as OpenCode's page. Devin's
//! replay drops diffs and tool inputs (`docs/acp-contract.md` K14), so only what it keeps is
//! shown: text, reasoning, and (from Fase 2) tool calls with the input it still carries.
//!
//! Ids are deterministic (the agent's session id and the update's position), so a session the
//! bridge doesn't own gets the same message ids every time it is loaded: the app merges pages by
//! id, and fresh ids would show the history twice.

use serde_json::{Value, json};

use crate::ids;

#[derive(Debug, Default)]
pub struct Replay {
    messages: Vec<Value>,
    last: i64,
    /// Ids made so far: each new message's seed.
    minted: u64,
    /// The agent's session id, the other half of each seed.
    acp: String,
    open: Open,
}

#[derive(Debug, Default)]
enum Open {
    #[default]
    Nothing,
    User { index: usize, client: String },
    Assistant { index: usize },
}

impl Replay {
    pub fn push(&mut self, update: &Value, agent: &str, acp: &str) {
        if self.acp.is_empty() {
            self.acp = acp.to_owned();
        }
        let stamp = update["_meta"]["cognition.ai/timestamp"].as_str().and_then(ids::parse_iso_ms);
        let text = update["content"]["text"].as_str().unwrap_or("");
        match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => {
                let client = update["_meta"]["cognition.ai/clientMessageId"].as_str().unwrap_or("").to_owned();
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
            _ => {}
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
        index
    }

    fn id(&mut self, at: i64) -> String {
        self.minted += 1;
        ids::ascending_seeded("msg", at, ids::fnv1a(self.acp.as_bytes(), self.minted))
    }

    /// A strictly increasing time: the update's own stamp when it has one.
    fn at(&mut self, stamp: Option<i64>) -> i64 {
        let at = stamp.unwrap_or(self.last + 1).max(self.last + 1);
        self.last = at;
        at
    }

    /// Ends the open assistant message and records the run's end as OpenCode's `idle` message.
    fn close(&mut self) {
        if let Open::Assistant { index } = self.open {
            let at = self.last;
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
