//! The agent's `session/update`s of a live session: text and reasoning streamed into the store
//! and out as events (`docs/acp-contract.md` §9.2), titles.

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::ids;
use crate::link::{Link, Loading};
use crate::turn::{self, Kind, TurnEffect, TurnEvent};

impl Bridge {
    /// A `session/update` from the agent for `sid` (agent session `acp`).
    pub fn on_update(&mut self, sid: &str, acp: &str, update: &Value) {
        if matches!(self.sessions.get(sid).map(|s| &s.link), Some(Link::Loading(Loading::Requested { .. }))) {
            self.replay_update(sid, acp, update);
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
            // Tool calls are Fase 2; for now one only ends the open text block.
            Some("tool_call") => self.turn_event(sid, TurnEvent::Output),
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
                    if let Some(acp) = self.sessions.get(sid).and_then(|s| s.acp.clone()) {
                        self.send_line(&crate::rpc::notification("session/cancel", json!({ "sessionId": acp })));
                    }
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
