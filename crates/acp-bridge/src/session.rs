//! One session's state: its record ([`Meta`]), its transcript, its link to the agent
//! ([`crate::link::Link`]), its turn ([`crate::turn::Turn`]), its inbox and the gate on queued
//! prompts, and a staged rewind.

use serde_json::{Value, json};

use crate::link::Link;
use crate::turn::Turn;

/// What the session list and `GET /api/session/:id` say: one record, so the two never differ.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub directory: String,
    /// The project of `directory` (`ids::project_id` of its canonical path), worked out once.
    pub project: String,
    pub title: String,
    pub created: i64,
    pub updated: i64,
    pub busy: Option<i64>,
    pub idle: Option<i64>,
    pub viewed: Option<i64>,
    pub outcome: Option<String>,
    /// When the user archived it in the app (the agent has no archive: the bridge keeps it).
    pub archived: Option<i64>,
    /// Another agent process holds it (`_meta["cognition.ai/isLocked"]`): listed, not promptable.
    pub locked: bool,
    /// The record of a delegation (`crate::delegate`) when an orchestrator started this session:
    /// its title shows [`DELEGATED`] first, whatever the agent renames it to.
    pub delegated: Option<Value>,
    /// The delegate token made this session (not saved: the mark follows the create at once).
    pub delegable: bool,
}

/// What a delegation's title starts with, so the session is told from the user's own in the app.
pub const DELEGATED: &str = "⇢ ";

impl Meta {
    /// `title` as this session shows it: a delegation keeps its mark through the agent's renames
    /// and a refreshed listing.
    pub fn titled(&self, title: &str) -> String {
        if self.delegated.is_some() && !title.starts_with(DELEGATED) { format!("{DELEGATED}{title}") } else { title.to_owned() }
    }
}

/// Whose record a transcript in memory is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    /// The bridge's own: every message is written to the session's file (R3).
    Bridge,
    /// A copy of the agent's replay, held in memory only.
    Replay,
}

/// What the bridge holds of the conversation.
#[derive(Debug)]
pub enum Transcript {
    /// An agent session the bridge never ran, before its first load: unknown, never empty.
    Absent,
    /// The bridge's own record, on disk, not read yet.
    Stored,
    /// In memory, as OpenCode's page shapes messages (`docs/acp-contract.md` §4.1).
    Held { messages: Vec<Value>, record: Record },
}

pub enum TranscriptEvent {
    /// The session's file was read (`None`: there is none).
    Read(Option<Vec<Value>>),
    /// A load's replay arrived.
    Replayed(Vec<Value>),
    /// The bridge runs a turn in it: from now on its own record.
    Own,
}

#[derive(Debug, PartialEq)]
pub enum TranscriptEffect {
    None,
    /// Write these messages as the start of the session's file.
    WriteAll(Vec<Value>),
}

pub fn step_transcript(t: &mut Transcript, event: TranscriptEvent) -> TranscriptEffect {
    match (&mut *t, event) {
        (Transcript::Stored, TranscriptEvent::Read(Some(messages))) => {
            *t = Transcript::Held { messages, record: Record::Bridge };
            TranscriptEffect::None
        }
        // The file is gone: the transcript is unknown again, and a load will bring the agent's.
        (Transcript::Stored, TranscriptEvent::Read(None)) => {
            *t = Transcript::Absent;
            TranscriptEffect::None
        }
        // The bridge's own record wins over the agent's lossy replay (R3).
        (Transcript::Absent, TranscriptEvent::Replayed(messages)) => {
            *t = Transcript::Held { messages, record: Record::Replay };
            TranscriptEffect::None
        }
        (Transcript::Absent, TranscriptEvent::Own) => {
            *t = Transcript::Held { messages: Vec::new(), record: Record::Bridge };
            TranscriptEffect::None
        }
        (Transcript::Held { messages, record: record @ Record::Replay }, TranscriptEvent::Own) => {
            *record = Record::Bridge;
            TranscriptEffect::WriteAll(messages.clone())
        }
        _ => TranscriptEffect::None,
    }
}

impl Transcript {
    /// Whether the bridge keeps this session's record (its file exists or will).
    pub fn owned(&self) -> bool {
        matches!(self, Transcript::Stored | Transcript::Held { record: Record::Bridge, .. })
    }
}

/// A staged rewind (`revert/stage`), committed, cleared or replaced by the next stage.
#[derive(Debug)]
pub enum Revert {
    None,
    Staged { message: String },
}

/// Which waiting prompts may go (the inbox, state machine 8). After a Stop with `resume=true`
/// steers go on and queued prompts (`delivery: "queue"`) stay parked until a run ends on its own;
/// after a Stop without it nothing goes until the user sends again
/// (`crates/opencode-kit/src/client.rs:484-490`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Open,
    Parked,
    Halted,
}

pub enum GateEvent {
    Stopped { resume: bool },
    RunSucceeded,
    RunFailed,
    /// A new prompt arrived.
    Admitted,
}

pub fn step_gate(gate: &mut Gate, event: GateEvent) {
    *gate = match (*gate, event) {
        (_, GateEvent::Stopped { resume: true }) => Gate::Parked,
        (_, GateEvent::Stopped { resume: false }) => Gate::Halted,
        (_, GateEvent::RunSucceeded) => Gate::Open,
        (Gate::Halted, GateEvent::Admitted) => Gate::Parked,
        (gate, GateEvent::RunFailed | GateEvent::Admitted) => gate,
    };
}

pub struct Session {
    pub id: String,
    pub meta: Meta,
    pub link: Link,
    pub turn: Turn,
    pub transcript: Transcript,
    /// Prompts admitted but not yet sent to the agent (`GET …/inbox`), in admission order.
    pub inbox: Vec<Value>,
    pub gate: Gate,
    pub revert: Revert,
    /// The model, thinking level and mode it runs with, and the user's picks (`config`).
    pub config: crate::config::SessionConfig,
}

impl Session {
    pub fn new(id: String, meta: Meta, link: Link, transcript: Transcript) -> Session {
        Session { id, meta, link, turn: Turn::Idle, transcript, inbox: Vec::new(), gate: Gate::Open, revert: Revert::None, config: crate::config::SessionConfig::default() }
    }

    /// The agent's session id (from the link), once the agent has made the session.
    /// The bridge's own session with no prompt in its record yet (the agent keeps no such session
    /// across its restarts, [`crate::link::LinkEvent::Renew`]).
    pub fn never_prompted(&self) -> bool {
        matches!(&self.transcript, Transcript::Held { messages, record: Record::Bridge } if !messages.iter().any(|m| m["type"] == "user"))
    }

    pub fn acp(&self) -> Option<String> {
        self.link.acp().map(str::to_owned)
    }

    pub fn messages(&self) -> Option<&Vec<Value>> {
        match &self.transcript {
            Transcript::Held { messages, .. } => Some(messages),
            Transcript::Absent | Transcript::Stored => None,
        }
    }

    pub fn messages_mut(&mut self) -> Option<&mut Vec<Value>> {
        match &mut self.transcript {
            Transcript::Held { messages, .. } => Some(messages),
            Transcript::Absent | Transcript::Stored => None,
        }
    }

    pub fn message_mut(&mut self, id: &str) -> Option<&mut Value> {
        self.messages_mut()?.iter_mut().find(|m| m["id"] == id)
    }

    /// The next prompt to send, as the gate allows: the first steer, else the first queued prompt.
    pub fn next_item(&self) -> Option<usize> {
        let steer = || self.inbox.iter().position(|i| i["delivery"] != "queue");
        let queued = || self.inbox.iter().position(|i| i["delivery"] == "queue");
        match self.gate {
            Gate::Open => steer().or_else(queued),
            Gate::Parked => steer(),
            Gate::Halted => None,
        }
    }

    /// Whether a run is going: a turn, or prompts waiting on a create or load to send them.
    pub fn running(&self) -> bool {
        !self.turn.idle() || (self.next_item().is_some() && matches!(self.link, Link::Loading { .. } | Link::Creating(_)))
    }

    /// `SessionInfo` (`crates/opencode-kit/src/model/parse.rs:17-38`).
    pub fn info(&self, agent: &str, catalog: Option<&crate::config::Catalog>) -> Value {
        let m = &self.meta;
        let mut time = json!({ "created": m.created, "updated": m.updated });
        for (key, value) in [("busy", m.busy), ("idle", m.idle), ("viewed", m.viewed), ("archived", m.archived)] {
            if let Some(v) = value {
                time[key] = v.into();
            }
        }
        let (shown_agent, model) = self.config.shown(agent, catalog);
        let mut info = json!({
            "id": self.id,
            "projectID": m.project,
            "agent": shown_agent,
            "model": model,
            "cost": 0,
            "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            "time": time,
            "title": m.title,
            "location": { "directory": m.directory },
        });
        if let Some(outcome) = &m.outcome {
            info["outcome"] = outcome.clone().into();
        }
        if let Revert::Staged { message } = &self.revert {
            info["revert"] = json!({ "messageID": message });
        }
        info
    }
}

/// The sort key OpenCode's page uses: `time.created`, then id
/// (`crates/opencode-kit/src/model/parse.rs:188-200`).
pub fn key(m: &Value) -> (i64, String) {
    (m["time"]["created"].as_i64().unwrap_or(0), m["id"].as_str().unwrap_or("").to_owned())
}

/// One `GET …/message` page: newest first, `limit` messages (fewer only at the end of the
/// history), after `cursor` (opaque to the app). A cursor the bridge didn't make, or one past the
/// end, gives an empty page. No byte cap: a page shorter than asked reads as the history's start
/// to the app (`apps/desktop/src/session/pages/mod.rs:583`), and a page over its 32 MiB read limit
/// makes the app ask again for fewer (`apps/desktop/src/session/pages/worker.rs:134-138`; the
/// bridge sends `content-length`). Tool inputs are already bounded per message (`tools::MESSAGE_BUDGET`).
pub fn page(messages: &[Value], limit: usize, cursor: Option<&str>) -> Value {
    use base64::Engine;
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let mut sorted: Vec<&Value> = messages.iter().collect();
    sorted.sort_by_key(|m| std::cmp::Reverse(key(m)));
    let after = match cursor {
        None => None,
        Some(c) => match engine.decode(c).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            Some(v) => Some((v["t"].as_i64().unwrap_or(0), v["id"].as_str().unwrap_or("").to_owned())),
            None => return json!({ "data": [], "cursor": {} }),
        },
    };
    let rest: Vec<&Value> = sorted.into_iter().filter(|m| after.as_ref().is_none_or(|a| key(m) < *a)).collect();
    let data: Vec<Value> = rest.iter().take(limit).map(|m| (*m).clone()).collect();
    let encode = |m: &Value| {
        let (t, id) = key(m);
        engine.encode(json!({ "t": t, "id": id }).to_string())
    };
    let mut cursor = json!({});
    if let Some(first) = data.first() {
        cursor["previous"] = encode(first).into();
    }
    if rest.len() > data.len()
        && let Some(last) = data.last()
    {
        cursor["next"] = encode(last).into();
    }
    json!({ "data": data, "cursor": cursor })
}

/// Turns a record left open (the bridge was ended mid-turn: `TerminateProcess` on Windows, a
/// crash or a kill anywhere) closes as interrupted: the reply ends with an `aborted` error, calls
/// still open fail, and an `idle` notice follows, as a stopped turn's would. Read back from disk
/// before any turn of this bridge runs, so whatever is open here was left by an earlier one.
/// The messages it changed or added (to write back).
pub fn close_dangling(messages: &mut Vec<Value>, was_running: bool) -> Vec<Value> {
    let aborted = json!({ "type": "aborted", "message": "Interrupted: the bridge stopped before the turn ended" });
    let mut changed = Vec::new();
    let mut last = 0;
    for m in messages.iter_mut() {
        last = last.max(m["time"]["created"].as_i64().unwrap_or(0));
        if m["type"] != "assistant" || !m["time"]["completed"].is_null() || !m["error"].is_null() {
            continue;
        }
        for part in m["content"].as_array_mut().into_iter().flatten() {
            if part["type"] == "tool" && matches!(part["state"]["status"].as_str(), Some("pending" | "running")) {
                part["state"]["status"] = "error".into();
                part["state"]["error"] = aborted.clone();
            }
        }
        m["time"]["completed"] = m["time"]["created"].clone();
        m["finish"] = "error".into();
        m["error"] = aborted.clone();
        changed.push(m.clone());
    }
    let ends_idle = messages.iter().max_by_key(|m| (m["time"]["created"].as_i64().unwrap_or(0), m["id"].as_str().unwrap_or("").to_owned())).is_some_and(|m| m["type"] == "idle");
    // A turn cut before its reply reached the disk leaves only its prompt: the map says it ran.
    if (!changed.is_empty() || was_running) && !ends_idle && !messages.is_empty() {
        let idle = json!({ "id": crate::ids::ascending("msg"), "time": { "created": last + 1 }, "type": "idle", "outcome": "interrupted" });
        messages.push(idle.clone());
        changed.push(idle);
    }
    changed
}
