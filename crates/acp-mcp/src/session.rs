//! A delegated session as this server holds it: the record the mark left in the bridge, the
//! status read from the bridge, and waiting for it to change. Nothing but the record lives here,
//! and that is in the bridge too (`GET /acp/delegate/:sid`), so a restarted server picks up where
//! the last one was.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::{Failure, encode};
use crate::events::Cancel;
use crate::git::{self, Base};
use crate::status::{self, REPLY_IN_STATUS, State, Turn};
use crate::Hub;

/// How often a wait looks again with nothing said by the event stream (the stream is a wake-up,
/// not the truth).
const RECHECK: Duration = Duration::from_secs(5);

/// What a delegation recorded at its mark.
#[derive(Clone, Debug)]
pub struct Record {
    pub agent: String,
    pub role: Option<String>,
    pub directory: String,
    pub prompt_id: String,
    pub base: Base,
    pub started_ms: i64,
    pub max_runtime_minutes: Option<u64>,
    pub requested: Value,
}

impl Record {
    pub fn to_json(&self) -> Value {
        json!({
            "v": 1, "agent": self.agent, "role": self.role, "directory": self.directory, "prompt_id": self.prompt_id,
            "base": self.base.to_json(), "started_ms": self.started_ms, "max_runtime_minutes": self.max_runtime_minutes, "requested": self.requested,
        })
    }

    fn from_json(v: &Value) -> Option<Record> {
        Some(Record {
            agent: v["agent"].as_str()?.to_owned(),
            role: v["role"].as_str().map(str::to_owned),
            directory: v["directory"].as_str()?.to_owned(),
            prompt_id: v["prompt_id"].as_str()?.to_owned(),
            base: Base::from_json(&v["base"]),
            started_ms: v["started_ms"].as_i64().unwrap_or(0),
            max_runtime_minutes: v["max_runtime_minutes"].as_u64(),
            requested: v["requested"].clone(),
        })
    }
}

/// A delegated session and the bridge it lives in.
#[derive(Clone)]
pub struct Handle {
    pub sid: String,
    pub record: Record,
}

/// Finds `sid`: every running bridge is asked for its record of it.
pub fn find(hub: &Hub, sid: &str) -> Result<Handle, String> {
    if !crate::tools::valid_sid(sid) {
        return Err(format!("{sid} is not a session id"));
    }
    let live = hub.discovery.live();
    if live.is_empty() {
        return Err(hub.discovery.none_found(None));
    }
    for (endpoint, _) in live {
        if let Ok(v) = hub.discovery.call(&endpoint.name, |e| e.get(&format!("/acp/delegate/{}", encode(sid)), Duration::from_secs(10)))
            && let Some(record) = Record::from_json(&v["data"])
        {
            return Ok(Handle { sid: sid.to_owned(), record });
        }
    }
    Err(format!("No delegated session {sid} in any running bridge (it was not started through delegate, or its app is not running)."))
}

/// One read of a handle: the facts and the turn they make.
pub fn look(hub: &Hub, h: &Handle) -> Result<(status::Facts, Turn), String> {
    let facts = hub.discovery.call(&h.record.agent, |e| status::read(e, &h.sid)).map_err(|f| explain(hub, &h.record.agent, &f))?;
    let turn = status::derive(&h.record.prompt_id, &facts);
    Ok((facts, turn))
}

/// A failure in words for the orchestrator.
pub fn explain(hub: &Hub, agent: &str, f: &Failure) -> String {
    match f {
        Failure::Down(_) | Failure::Unauthorized => hub.discovery.none_found(Some(agent)),
        other => other.message(),
    }
}

/// The Status of a session: its state, and, once the turn is over, its answer and changed files.
/// `detail`: the turn's own part (a running session is brief, as a status that timed out is).
pub fn status_json(h: &Handle, facts: &status::Facts, turn: &Turn) -> Value {
    let mut out = json!({
        "session_id": h.sid, "agent": h.record.agent, "state": turn.state.word(), "effective": status::effective(&facts.info),
    });
    if let Some(role) = &h.record.role {
        out["role"] = role.clone().into();
    }
    if let Some(title) = facts.info["title"].as_str() {
        out["title"] = title.into();
    }
    if let Some(p) = &turn.permission {
        out["permission"] = p.clone();
    }
    if turn.state.done() {
        let (reply, more) = status::slice(&turn.reply, 0, REPLY_IN_STATUS);
        out["reply"] = reply.into();
        if more {
            out["reply_truncated"] = true.into();
        }
        if let Some(error) = &turn.error {
            out["error"] = error.clone().into();
        }
        let files = changed(&h.record);
        out["changed_files"] = files.iter().map(|(p, s)| json!({ "path": p, "status": s })).collect();
        if h.record.base.git {
            out["base"] = json!({ "head": h.record.base.head.as_deref().map(|s| s.chars().take(12).collect::<String>()), "includes_user_changes": h.record.base.was_dirty() });
        }
    }
    out
}

/// The files the delegation changed, from git against where it started (none outside git: the
/// turn's own diff is read by `result`).
fn changed(r: &Record) -> Vec<(String, &'static str)> {
    if !r.base.git {
        return Vec::new();
    }
    git::changes(&r.directory, &r.base).into_iter().map(|c| (c.path, c.status)).collect()
}

/// How a wait ended.
pub struct Waited {
    pub looks: Vec<Result<(status::Facts, Turn), String>>,
}

/// Waits until one of `handles` is done or changes state, `deadline` passes or the call is
/// cancelled, whichever is first; what each looked like last. A session already done counts: its
/// result is there to take (pass only the sessions still being waited for).
pub fn wait_for(hub: &Arc<Hub>, handles: &[Handle], deadline: Instant, cancel: &Cancel, progress: &dyn Fn(&str)) -> Waited {
    for h in handles {
        hub.board.watch(&hub.discovery, &h.record.agent);
    }
    let mut first: Option<Vec<State>> = None;
    let mut told = Instant::now();
    loop {
        // The generation first: a wake-up after the reads makes the next sleep end at once.
        let seen = hub.board.generation();
        let looks: Vec<Result<(status::Facts, Turn), String>> = handles.iter().map(|h| look(hub, h)).collect();
        let states: Vec<State> = looks.iter().map(|l| l.as_ref().map_or(State::Failed, |(_, t)| t.state)).collect();
        let changed = first.as_ref().is_some_and(|f| *f != states);
        let done = looks.iter().any(|l| l.as_ref().map_or(true, |(_, t)| t.state.done()));
        let late = Instant::now() >= deadline;
        if done || changed || late || cancel.cancelled() {
            return Waited { looks };
        }
        first.get_or_insert(states.clone());
        if told.elapsed() >= Duration::from_secs(10) {
            told = Instant::now();
            let words: Vec<&str> = states.iter().map(|s| s.word()).collect();
            progress(&format!("waiting: {}", words.join(", ")));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        hub.board.sleep_after(seen, left.min(RECHECK), cancel);
    }
}
