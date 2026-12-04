//! One session's state: its link to the agent (state machine 9, B1), its turn (4) and streaming
//! block (5), its transcript and inbox.

use serde_json::{Value, json};

/// What the session list and `GET /api/session/:id` say: one record, so the two never differ.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub directory: String,
    pub title: String,
    pub created: i64,
    pub updated: i64,
    pub busy: Option<i64>,
    pub idle: Option<i64>,
    pub viewed: Option<i64>,
    pub outcome: Option<String>,
    /// The bridge ran a turn in it: its transcript file is the record (store wins over replay).
    pub owned: bool,
    /// Another agent process holds it (`_meta["cognition.ai/isLocked"]`): listed, not promptable.
    pub locked: bool,
}

/// The session's link to the agent (B1 in the Fase 0 review).
#[derive(Debug)]
pub enum Link {
    /// `POST /api/session` arrived; `session/new` is request `rpc` (`None` until the agent is Ready).
    Creating { rpc: Option<u64> },
    /// Known (from the map or `session/list`) but not loaded into this agent process.
    Unloaded,
    /// `session/load` is request `rpc` (`None` while queued behind another load); `replay`
    /// collects the history the agent streams back before it answers.
    Loading { rpc: Option<u64>, replay: crate::load::Replay },
    /// Live in the agent: prompts go straight to it.
    Active,
    /// Creating or loading failed.
    Failed { message: String },
}

/// What the bridge holds of the conversation.
#[derive(Debug)]
pub enum Transcript {
    /// Not read yet: an agent session the bridge never ran, before its first load.
    Unknown,
    /// Messages as OpenCode's page shapes them (`docs/acp-contract.md` §4.1).
    Known(Vec<Value>),
}

/// A staged rewind (`revert/stage`), committed or replaced by the next stage.
#[derive(Debug)]
pub enum Revert {
    None,
    Staged { message: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Reasoning,
}

impl Kind {
    pub fn part(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Reasoning => "reasoning",
        }
    }
}

/// The open streaming block of the running step (state machine 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    None,
    Open { kind: Kind, ordinal: u32 },
}

/// A running turn's data: its assistant message and blocks.
#[derive(Debug)]
pub struct Live {
    pub assistant: String,
    pub block: Block,
    texts: u32,
    reasonings: u32,
}

/// One prompt turn (state machine 4): `Idle → Prompting → Streaming → (Cancelling) → Idle`.
/// The agent dying ends the turn as failed, back to `Idle` (`Finish::Failed`).
#[derive(Debug)]
pub enum Turn {
    Idle,
    /// `session/prompt` sent; nothing back yet.
    Prompting(Live),
    /// The agent is answering.
    Streaming(Live),
    /// `session/cancel` sent; waiting for `stopReason: cancelled`.
    Cancelling(Live),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    Succeeded,
    Interrupted,
    Failed(String),
}

pub enum TurnEvent {
    Started { assistant: String },
    Chunk(Kind),
    /// Output that isn't text (a tool call): ends the open block.
    Boundary,
    Cancel,
    Ended(Finish),
}

#[derive(Debug, PartialEq, Eq)]
pub enum TurnEffect {
    FirstToken,
    Open(Kind, u32),
    Delta(Kind, u32),
    Close(Kind, u32),
    SendCancel,
    Finished(Finish),
}

pub fn step(turn: &mut Turn, event: TurnEvent) -> Vec<TurnEffect> {
    let state = std::mem::replace(turn, Turn::Idle);
    let (next, effects) = match (state, event) {
        (Turn::Idle, TurnEvent::Started { assistant }) => {
            (Turn::Prompting(Live { assistant, block: Block::None, texts: 0, reasonings: 0 }), Vec::new())
        }
        (Turn::Prompting(mut live), TurnEvent::Chunk(kind)) => {
            let mut fx = vec![TurnEffect::FirstToken];
            fx.extend(chunk(&mut live, kind));
            (Turn::Streaming(live), fx)
        }
        (Turn::Prompting(live), TurnEvent::Boundary) => (Turn::Streaming(live), vec![TurnEffect::FirstToken]),
        (Turn::Streaming(mut live), TurnEvent::Chunk(kind)) => {
            let fx = chunk(&mut live, kind);
            (Turn::Streaming(live), fx)
        }
        (Turn::Cancelling(mut live), TurnEvent::Chunk(kind)) => {
            let fx = chunk(&mut live, kind);
            (Turn::Cancelling(live), fx)
        }
        (Turn::Streaming(mut live), TurnEvent::Boundary) => {
            let fx = close(&mut live);
            (Turn::Streaming(live), fx)
        }
        (Turn::Cancelling(mut live), TurnEvent::Boundary) => {
            let fx = close(&mut live);
            (Turn::Cancelling(live), fx)
        }
        (Turn::Prompting(live) | Turn::Streaming(live), TurnEvent::Cancel) => (Turn::Cancelling(live), vec![TurnEffect::SendCancel]),
        (Turn::Prompting(mut live) | Turn::Streaming(mut live) | Turn::Cancelling(mut live), TurnEvent::Ended(finish)) => {
            let mut fx = close(&mut live);
            fx.push(TurnEffect::Finished(finish));
            (Turn::Idle, fx)
        }
        (state, _) => (state, Vec::new()),
    };
    *turn = next;
    effects
}

fn chunk(live: &mut Live, kind: Kind) -> Vec<TurnEffect> {
    if let Block::Open { kind: open, ordinal } = live.block
        && open == kind
    {
        return vec![TurnEffect::Delta(kind, ordinal)];
    }
    let mut fx = close(live);
    let count = match kind {
        Kind::Text => &mut live.texts,
        Kind::Reasoning => &mut live.reasonings,
    };
    let ordinal = *count;
    *count += 1;
    live.block = Block::Open { kind, ordinal };
    fx.push(TurnEffect::Open(kind, ordinal));
    fx.push(TurnEffect::Delta(kind, ordinal));
    fx
}

fn close(live: &mut Live) -> Vec<TurnEffect> {
    match std::mem::replace(&mut live.block, Block::None) {
        Block::Open { kind, ordinal } => vec![TurnEffect::Close(kind, ordinal)],
        Block::None => Vec::new(),
    }
}

impl Turn {
    pub fn live(&self) -> Option<&Live> {
        match self {
            Turn::Idle => None,
            Turn::Prompting(l) | Turn::Streaming(l) | Turn::Cancelling(l) => Some(l),
        }
    }

    pub fn idle(&self) -> bool {
        matches!(self, Turn::Idle)
    }
}

pub struct Session {
    pub id: String,
    /// The agent's session id, once known.
    pub acp: Option<String>,
    pub meta: Meta,
    pub link: Link,
    pub turn: Turn,
    pub transcript: Transcript,
    /// Prompts admitted but not yet sent to the agent (`GET …/inbox`).
    pub inbox: Vec<Value>,
    pub revert: Revert,
}

impl Session {
    pub fn new(id: String, acp: Option<String>, meta: Meta, link: Link) -> Session {
        Session { id, acp, meta, link, turn: Turn::Idle, transcript: Transcript::Unknown, inbox: Vec::new(), revert: Revert::None }
    }

    pub fn messages(&self) -> Option<&Vec<Value>> {
        match &self.transcript {
            Transcript::Known(m) => Some(m),
            Transcript::Unknown => None,
        }
    }

    pub fn messages_mut(&mut self) -> Option<&mut Vec<Value>> {
        match &mut self.transcript {
            Transcript::Known(m) => Some(m),
            Transcript::Unknown => None,
        }
    }

    pub fn message_mut(&mut self, id: &str) -> Option<&mut Value> {
        self.messages_mut()?.iter_mut().find(|m| m["id"] == id)
    }

    /// Whether a run is going: a turn, or prompts waiting on a load to send them.
    pub fn running(&self) -> bool {
        !self.turn.idle() || (!self.inbox.is_empty() && matches!(self.link, Link::Loading { .. } | Link::Creating { .. }))
    }

    /// `SessionInfo` (`crates/opencode-kit/src/model/parse.rs:17-38`).
    pub fn info(&self, agent: &str) -> Value {
        let m = &self.meta;
        let mut time = json!({ "created": m.created, "updated": m.updated });
        for (key, value) in [("busy", m.busy), ("idle", m.idle), ("viewed", m.viewed)] {
            if let Some(v) = value {
                time[key] = v.into();
            }
        }
        let canonical = canonical(&m.directory);
        let mut info = json!({
            "id": self.id,
            "projectID": crate::ids::project_id(&canonical),
            "agent": agent,
            "model": { "id": agent, "providerID": agent, "variant": "default" },
            "cost": 0,
            "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            "time": time,
            "title": m.title,
            "location": { "directory": m.directory },
        });
        if let Some(outcome) = &m.outcome {
            info["outcome"] = outcome.clone().into();
        }
        info
    }
}

/// `fs::canonicalize`, falling back to the path as given when it doesn't resolve.
pub fn canonical(dir: &str) -> String {
    std::fs::canonicalize(dir).ok().and_then(|p| p.to_str().map(str::to_owned)).unwrap_or_else(|| dir.to_owned())
}

/// The sort key OpenCode's page uses: `time.created`, then id
/// (`crates/opencode-kit/src/model/parse.rs:188-200`).
fn key(m: &Value) -> (i64, String) {
    (m["time"]["created"].as_i64().unwrap_or(0), m["id"].as_str().unwrap_or("").to_owned())
}

/// One `GET …/message` page: newest first, `limit` long, after `cursor` (opaque to the app).
/// A cursor the bridge didn't make, or one past the end, gives an empty page.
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
    if rest.len() > limit
        && let Some(last) = data.last()
    {
        cursor["next"] = encode(last).into();
    }
    json!({ "data": data, "cursor": cursor })
}
