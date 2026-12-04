//! Making, listing and loading agent sessions: `session/new`, `session/list` (R8) and
//! `session/load` with its replay (state machine 9, B1 of the Fase 0 review).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::{self, AgentEvent};
use crate::bridge::{Bridge, ListState};
use crate::http::Response;
use crate::ids;
use crate::rpc::{Outcome, Purpose};
use crate::session::{Link, Meta, Session, Transcript};

/// `SESSION_INDEX_LIMIT` (`crates/opencode-kit/src/client/worker.rs:31`).
const LIST_LIMIT: usize = 500;
/// Re-read the agent's list at most this often.
const LIST_FRESH: Duration = Duration::from_secs(30);

/// The history `session/load` streams back before it answers, shaped as OpenCode's page. Only
/// text survives Devin's replay well (diffs and tool inputs are dropped, contract K14); tool
/// calls are left to Fase 2.
#[derive(Debug, Default)]
pub struct Replay {
    messages: Vec<Value>,
    last: i64,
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
    pub fn push(&mut self, update: &Value, agent: &str) {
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
                self.messages.push(json!({ "id": ids::ascending_at("msg", at), "time": { "created": at }, "type": "user", "text": text }));
                self.open = Open::User { index: self.messages.len() - 1, client };
            }
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let part = if kind == "agent_message_chunk" { "text" } else { "reasoning" };
                let index = match self.open {
                    Open::Assistant { index } => index,
                    _ => {
                        let at = self.at(stamp);
                        self.messages.push(json!({
                            "id": ids::ascending_at("msg", at), "type": "assistant", "agent": agent,
                            "model": { "id": agent, "providerID": agent, "variant": "default" },
                            "time": { "created": at }, "content": [],
                        }));
                        let index = self.messages.len() - 1;
                        self.open = Open::Assistant { index };
                        index
                    }
                };
                let at = self.at(stamp);
                let content = &mut self.messages[index]["content"];
                let Some(parts) = content.as_array_mut() else { return };
                match parts.last_mut().filter(|p| p["type"] == part) {
                    Some(last) => append(&mut last["text"], text),
                    None => parts.push(if part == "text" { json!({ "type": "text", "text": text }) } else { json!({ "type": "reasoning", "text": text, "time": { "created": at, "completed": at } }) }),
                }
            }
            _ => {}
        }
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
            self.messages.push(json!({ "id": ids::ascending_at("msg", idle), "time": { "created": idle }, "type": "idle", "outcome": "succeeded" }));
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

impl Bridge {
    // ---- session/new ---------------------------------------------------------------------------

    pub fn send_new_session(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else { return };
        let params = json!({ "cwd": s.meta.directory, "mcpServers": [] });
        let rpc = self.request("session/new", params, Purpose::NewSession { sid: sid.to_owned() }, Some(Duration::from_secs(60)));
        if let (Some(rpc), Some(s)) = (rpc, self.sessions.get_mut(sid))
            && matches!(s.link, Link::Creating { .. })
        {
            s.link = Link::Creating { rpc: Some(rpc) };
        }
    }

    pub fn on_created(&mut self, sid: &str, outcome: Outcome) {
        let acp = match outcome {
            Outcome::Answered(Ok(v)) => v["sessionId"].as_str().map(str::to_owned).ok_or_else(|| "no sessionId in session/new".to_owned()),
            Outcome::Answered(Err(e)) => {
                if e.auth_required() {
                    let effect = agent::step(&mut self.agent, AgentEvent::AuthNeeded);
                    self.agent_effect(effect);
                }
                Err(e.message)
            }
            Outcome::AgentGone => Err(self.agent.why()),
            Outcome::TimedOut => Err("session/new timed out".into()),
        };
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match acp {
            Ok(acp) => {
                s.acp = Some(acp.clone());
                s.link = Link::Active;
                self.by_acp.insert(acp, sid.to_owned());
                self.save_map();
                self.pump(sid);
            }
            Err(message) => {
                eprintln!("acp-bridge: session/new failed: {message}");
                s.link = Link::Failed { message };
                self.pump(sid);
            }
        }
    }

    // ---- session/list --------------------------------------------------------------------------

    /// Reads the agent's list when it was never read or is older than [`LIST_FRESH`].
    pub fn start_list(&mut self) {
        let first = match self.list {
            ListState::NotFetched => true,
            ListState::Fetching { .. } | ListState::Refreshing { .. } => return,
            ListState::Fetched { at } if at.elapsed() >= LIST_FRESH => false,
            ListState::Fetched { .. } => return,
        };
        if self.agent.ready() {
            self.list_page(None, 0, first);
        }
    }

    fn list_page(&mut self, cursor: Option<&str>, found: usize, first: bool) {
        // No `cwd`: every folder's sessions (R8).
        let params = cursor.map_or_else(|| json!({}), |c| json!({ "cursor": c }));
        if self.request("session/list", params, Purpose::List, Some(Duration::from_secs(30))).is_some() {
            self.list = if first { ListState::Fetching { found } } else { ListState::Refreshing { found } };
        }
    }

    pub fn on_list(&mut self, outcome: Outcome) {
        let (found, first) = match self.list {
            ListState::Fetching { found } => (found, true),
            ListState::Refreshing { found } => (found, false),
            ListState::NotFetched | ListState::Fetched { .. } => return,
        };
        let page = match outcome {
            Outcome::Answered(Ok(v)) => v,
            other => {
                eprintln!("acp-bridge: session/list: {other:?}");
                self.list = ListState::Fetched { at: Instant::now() };
                return;
            }
        };
        let mut found = found;
        for entry in page["sessions"].as_array().into_iter().flatten() {
            if found >= LIST_LIMIT {
                break;
            }
            // Sessions with nothing said in them aren't conversations to list (R8).
            if entry["_meta"]["cognition.ai/hasUserMessages"] == false {
                continue;
            }
            if self.merge_listed(entry) {
                found += 1;
            }
        }
        match page["nextCursor"].as_str().filter(|_| found < LIST_LIMIT) {
            Some(cursor) => {
                let cursor = cursor.to_owned();
                self.list_page(Some(&cursor), found, first);
            }
            None => {
                self.list = ListState::Fetched { at: Instant::now() };
                self.save_map();
            }
        }
    }

    /// Adds or refreshes one listed session; false when it was skipped.
    fn merge_listed(&mut self, entry: &Value) -> bool {
        let Some(acp) = entry["sessionId"].as_str().filter(|a| !a.is_empty()) else { return false };
        if self.deleted.contains(acp) {
            return false;
        }
        let updated = entry["updatedAt"].as_str().and_then(ids::parse_iso_ms).unwrap_or(0);
        let created = entry["_meta"]["cognition.ai/createdAt"].as_str().and_then(ids::parse_iso_ms).unwrap_or(updated);
        let title = entry["title"].as_str().unwrap_or("").to_owned();
        let directory = entry["cwd"].as_str().unwrap_or("").to_owned();
        let locked = entry["_meta"]["cognition.ai/isLocked"] == true;
        let sid = self.by_acp.get(acp).cloned().unwrap_or_else(|| ids::session_for(acp, created));
        match self.sessions.get_mut(&sid) {
            Some(s) => {
                let m = &mut s.meta;
                if !title.is_empty() && (!m.owned || m.title.is_empty() || updated > m.updated) {
                    m.title = title;
                }
                m.updated = m.updated.max(updated);
                m.locked = locked;
                if m.directory.is_empty() {
                    m.directory = directory.clone();
                }
            }
            None => {
                let meta = Meta { directory: directory.clone(), title, created, updated, locked, ..Meta::default() };
                self.by_acp.insert(acp.to_owned(), sid.clone());
                self.sessions.insert(sid.clone(), Session::new(sid.clone(), Some(acp.to_owned()), meta, Link::Unloaded));
            }
        }
        self.add_project(&directory);
        true
    }

    /// `GET /api/session` (top-level sessions, newest first, at most 500).
    pub fn session_list(&self) -> Response {
        let mut list: Vec<&Session> = self.sessions.values().filter(|s| s.acp.is_some() || matches!(s.link, Link::Creating { .. })).collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.meta.updated));
        let data: Vec<Value> = list.into_iter().take(LIST_LIMIT).map(|s| s.info(&self.name)).collect();
        Response::ok(json!({ "data": data, "cursor": {} }))
    }

    // ---- session/load --------------------------------------------------------------------------

    /// Queues `sid` to load (one load at a time); a no-op unless it is `Unloaded`.
    pub fn request_load(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if !matches!(s.link, Link::Unloaded) || s.acp.is_none() {
            return;
        }
        s.link = Link::Loading { rpc: None, replay: Replay::default() };
        self.loads.push_back(sid.to_owned());
        self.pump_loads();
    }

    pub fn pump_loads(&mut self) {
        if !self.agent.ready() || self.sessions.values().any(|s| matches!(s.link, Link::Loading { rpc: Some(_), .. })) {
            return;
        }
        while let Some(sid) = self.loads.pop_front() {
            let Some(s) = self.sessions.get(&sid) else { continue };
            let (Link::Loading { rpc: None, .. }, Some(acp)) = (&s.link, s.acp.clone()) else { continue };
            let params = json!({ "sessionId": acp, "cwd": s.meta.directory, "mcpServers": [] });
            if let Some(rpc) = self.request("session/load", params, Purpose::Load { sid: sid.clone() }, Some(Duration::from_secs(120)))
                && let Some(Session { link: Link::Loading { rpc: slot, .. }, .. }) = self.sessions.get_mut(&sid)
            {
                *slot = Some(rpc);
            }
            return;
        }
    }

    /// A replayed update of a loading session: into its replay, never broadcast.
    pub fn replay_update(&mut self, sid: &str, update: &Value) {
        let agent = self.name.clone();
        if let Some(Session { link: Link::Loading { replay, .. }, .. }) = self.sessions.get_mut(sid) {
            replay.push(update, &agent);
        }
    }

    pub fn on_load(&mut self, sid: &str, outcome: Outcome) {
        let result = match outcome {
            Outcome::Answered(Ok(_)) => Ok(()),
            Outcome::Answered(Err(e)) => Err(e.message),
            Outcome::AgentGone => Err(self.agent.why()),
            Outcome::TimedOut => Err("session/load timed out".into()),
        };
        self.ensure_transcript(sid);
        if let Some(s) = self.sessions.get_mut(sid) {
            let link = std::mem::replace(&mut s.link, Link::Unloaded);
            match (link, result) {
                (Link::Loading { replay, .. }, Ok(())) => {
                    // The bridge's own record wins over the agent's lossy replay (R3).
                    if matches!(s.transcript, Transcript::Unknown) {
                        s.transcript = Transcript::Known(replay.finish());
                    }
                    s.link = Link::Active;
                }
                (_, Err(message)) => {
                    eprintln!("acp-bridge: session/load {sid}: {message}");
                    s.link = Link::Failed { message };
                }
                (other, Ok(())) => s.link = other,
            }
        }
        self.pump(sid);
        self.pump_loads();
    }
}
