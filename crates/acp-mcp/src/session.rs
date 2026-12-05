//! A delegated session as this server holds it: the record the mark left in the bridge, the
//! status read from the bridge, and waiting for it to change. Nothing but the record lives here,
//! and that is in the bridge too (`GET /acp/delegate/:sid`), so a restarted server picks up where
//! the last one was.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::{Failure, encode};
use crate::events::Cancel;
use crate::git::{self, Base, Worktree};
use crate::status::{self, REPLY_IN_STATUS, State, Turn};
use crate::{Hub, ids};

/// How often a wait looks again with nothing said by the event stream (the stream is a wake-up,
/// not the truth).
const RECHECK: Duration = Duration::from_secs(5);
/// Most files `changed_files` lists.
const LISTED: usize = 500;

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
    /// The task as given (the start of it), for a review to hand on.
    pub task: String,
    /// The worktree it works in, when it was given one.
    pub worktree: Option<Worktree>,
    /// For a review: what it was a review of and the state of the trees before it ran.
    pub review: Option<Value>,
}

impl Record {
    pub fn to_json(&self) -> Value {
        json!({
            "v": 2, "agent": self.agent, "role": self.role, "directory": self.directory, "prompt_id": self.prompt_id,
            "base": self.base.to_json(), "started_ms": self.started_ms, "max_runtime_minutes": self.max_runtime_minutes, "requested": self.requested,
            "task": self.task, "worktree": self.worktree.as_ref().map(Worktree::to_json), "review": self.review,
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
            task: v["task"].as_str().unwrap_or("").to_owned(),
            worktree: Worktree::from_json(&v["worktree"]),
            review: Some(v["review"].clone()).filter(|r| !r.is_null()),
        })
    }
}

/// A delegated session and the bridge it lives in.
#[derive(Clone)]
pub struct Handle {
    pub sid: String,
    pub record: Record,
}

/// Finds `sid`: what this server started or found before, else every running bridge is asked for its
/// record of it.
pub fn find(hub: &Hub, sid: &str) -> Result<Handle, String> {
    if !crate::tools::valid_sid(sid) {
        return Err(format!("{sid} is not a session id"));
    }
    if let Some(h) = hub.known.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(sid) {
        return Ok(h.clone());
    }
    let live = hub.discovery.live();
    if live.is_empty() {
        return Err(hub.discovery.none_found(None));
    }
    for (endpoint, _) in live {
        if let Ok(v) = hub.discovery.call(&endpoint.name, |e| e.get(&format!("/acp/delegate/{}", encode(sid)), Duration::from_secs(10)))
            && let Some(record) = Record::from_json(&v["data"])
        {
            let handle = Handle { sid: sid.to_owned(), record };
            hub.remember(&handle);
            return Ok(handle);
        }
    }
    Err(format!("No delegated session {sid} in any running bridge (it was not started through delegate, or its app is not running)."))
}

/// What one read of a handle gave, or why the bridge could not be read.
pub type Look = Result<(status::Facts, Turn), String>;

/// The prompt a handle's turn is about: the latest this server sent, else the transcript's latest.
fn latest(hub: &Hub, h: &Handle) -> Option<String> {
    hub.prompts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&h.sid).cloned()
}

/// One read of a handle: the facts and the turn they make (`stalled` when it has run, or waited for
/// a permission, longer than its role allows).
pub fn look(hub: &Hub, h: &Handle) -> Look {
    let prompt = latest(hub, h);
    let facts = hub.discovery.call(&h.record.agent, |e| status::read(e, &h.sid, prompt.as_deref())).map_err(|f| explain(hub, &h.record.agent, &f))?;
    let mut turn = status::derive(prompt.as_deref(), &facts);
    if matches!(turn.state, State::Running | State::NeedsPermission)
        && let (Some(started), Some(minutes)) = (turn.started, h.record.max_runtime_minutes)
        && ids::now_ms() - started > i64::try_from(minutes).unwrap_or(i64::MAX).saturating_mul(60_000)
    {
        turn.state = State::Stalled;
    }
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
    if let Some(w) = &h.record.worktree {
        out["worktree"] = json!({ "path": w.path, "branch": w.branch });
    }
    if let Some(p) = &turn.permission {
        out["permission"] = p.clone();
        if let Some(at) = p["asked_at"].as_i64() {
            out["waiting_since"] = at.into();
            out["waiting_seconds"] = ((ids::now_ms() - at) / 1000).max(0).into();
        }
    }
    if turn.state == State::Stalled {
        let since = turn.started.map_or(0, |s| (ids::now_ms() - s) / 60_000);
        out["note"] = format!("Past the role's max_runtime ({} min): running for {since} min. It is not stopped; call stop to end it.", h.record.max_runtime_minutes.unwrap_or(0)).into();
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
        add_changes(&mut out, &h.record);
        if let Some(modified) = crate::review::settle(&h.record) {
            out["reviewer_modified"] = modified.into();
            if modified && let Some(w) = &h.record.worktree {
                out["review_worktree"] = w.path.clone().into();
            }
        }
    }
    out
}

/// `changed_files`, `base` and what to know about them, from git against where the work started.
fn add_changes(out: &mut Value, r: &Record) {
    if !r.base.git {
        out["changed_files"] = json!([]);
        return;
    }
    let files = git::changes(&r.directory, &r.base);
    out["changed_files"] = files.iter().take(LISTED).map(|c| json!({ "path": c.path, "status": c.status })).collect();
    out["base"] = json!({ "head": r.base.head.as_deref().map(|s| s.chars().take(12).collect::<String>()), "includes_user_changes": r.base.was_dirty() });
    let mut notes: Vec<String> = Vec::new();
    if files.len() > LISTED {
        out["changed_files_total"] = files.len().into();
        notes.push(format!("{} changed files; the first {LISTED} are listed", files.len()));
    }
    if r.base.more {
        notes.push(format!("more than {} files were uncommitted when the work started and only that many were remembered: others may be counted as the delegate's", git::FILES));
    }
    if r.base.was_dirty() && r.worktree.is_none() {
        notes.push("the folder had uncommitted changes when the work started; they are not counted as the delegate's unless it changed those files again".to_owned());
    }
    if !notes.is_empty() {
        out["changes_note"] = notes.join("; ").into();
    }
}

/// How a wait ended.
pub struct Waited {
    pub looks: Vec<Look>,
}

/// Waits until one of `handles` is done or changes state, `deadline` passes or the call is
/// cancelled, whichever is first; what each looked like last. A session already done counts: its
/// result is there to take (pass only the sessions still being waited for).
pub fn wait_for(hub: &Arc<Hub>, handles: &[Handle], deadline: Instant, cancel: &Cancel, progress: &dyn Fn(&str)) -> Waited {
    for h in handles {
        hub.board.watch(&hub.discovery, &h.record.agent);
    }
    let began = Instant::now();
    let mut first: Option<Vec<State>> = None;
    let mut told = Instant::now();
    loop {
        // The generation first: a wake-up after the reads makes the next sleep end at once.
        let seen = hub.board.generation();
        let looks: Vec<Look> = handles.iter().map(|h| look(hub, h)).collect();
        let states: Vec<State> = looks.iter().map(|l| l.as_ref().map_or(State::Unreachable, |(_, t)| t.state)).collect();
        let changed = first.as_ref().is_some_and(|f| *f != states);
        let done = states.iter().any(|s| s.done() || *s == State::Unreachable);
        let late = Instant::now() >= deadline;
        if done || changed || late || cancel.cancelled() {
            return Waited { looks };
        }
        first.get_or_insert(states.clone());
        if told.elapsed() >= Duration::from_secs(10) {
            told = Instant::now();
            let words: Vec<String> = handles.iter().zip(&states).map(|(h, s)| format!("{} {}", h.sid.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<String>(), s.word())).collect();
            progress(&format!("{}s: {}", began.elapsed().as_secs(), words.join(", ")));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        hub.board.sleep_after(seen, left.min(RECHECK), cancel);
    }
}
