//! A delegation's status, worked out from what the bridge holds (`docs/acp-delegate-plan.md`
//! §3, M8). The bridge is the source of truth: nothing here is remembered, so a restarted server
//! gets the same answer. Done is the delegation's prompt in the transcript followed by an `idle`
//! message with its `outcome` (`POST …/wait` is not used: it answers 204 for idle, a deadline and
//! an unknown session alike, and does not wake for a permission request).

use std::time::Duration;

use serde_json::{Value, json};

use crate::client::{Endpoint, Failure, encode};

const READ: Duration = Duration::from_secs(15);
/// Most of the reply the Status itself carries; `result` has the rest.
pub const REPLY_IN_STATUS: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Queued,
    NeedsPermission,
    Idle,
    Failed,
    Stopped,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Queued => "queued",
            State::NeedsPermission => "needs_permission",
            State::Idle => "idle",
            State::Failed => "failed",
            State::Stopped => "stopped",
        }
    }

    /// The turn is over.
    pub fn done(self) -> bool {
        matches!(self, State::Idle | State::Failed | State::Stopped)
    }
}

/// What one read of a session's bridge gave.
pub struct Facts {
    pub info: Value,
    /// Oldest first.
    pub messages: Vec<Value>,
    pub permissions: Vec<Value>,
    pub inbox: Vec<Value>,
}

/// Reads the session. The inbox goes first: a prompt that is in neither the inbox nor the messages
/// when the messages are read was in the inbox at the first read only if it is still queued.
pub fn read(endpoint: &Endpoint, sid: &str) -> Result<Facts, Failure> {
    let base = format!("/api/session/{}", encode(sid));
    let info = endpoint.get(&base, READ)?["data"].clone();
    let inbox = endpoint.get(&format!("{base}/inbox"), READ)?["data"].as_array().cloned().unwrap_or_default();
    let permissions = endpoint.get(&format!("{base}/permission"), READ)?["data"].as_array().cloned().unwrap_or_default();
    let page = endpoint.get(&format!("{base}/message?limit=200"), READ)?;
    let mut messages = page["data"].as_array().cloned().unwrap_or_default();
    messages.sort_by_key(|m| (m["time"]["created"].as_i64().unwrap_or(0), m["id"].as_str().unwrap_or("").to_owned()));
    Ok(Facts { info, messages, permissions, inbox })
}

/// The turn of one prompt.
pub struct Turn {
    pub state: State,
    /// The assistant's words after its last tool call (the answer), when the turn is over.
    pub reply: String,
    /// Why it failed or stopped, in the agent's words.
    pub error: Option<String>,
    /// What a waiting permission request is about.
    pub permission: Option<Value>,
    /// The tools it ran, in order: `{name, status, summary}`.
    pub tools: Vec<Value>,
}

pub fn derive(prompt_id: &str, f: &Facts) -> Turn {
    let none = |state, permission| Turn { state, reply: String::new(), error: None, permission, tools: Vec::new() };
    let Some(at) = f.messages.iter().position(|m| m["type"] == "user" && m["id"] == prompt_id) else {
        // Not in the transcript: waiting in the inbox (the inbox was read first, so a prompt delivered
        // since is in the messages); in neither, it was withdrawn (a stop before it was sent).
        let waiting = f.inbox.iter().any(|i| i["id"] == prompt_id);
        return none(if waiting { State::Queued } else { State::Stopped }, None);
    };
    let after = &f.messages[at + 1..];
    let end = after.iter().position(|m| m["type"] == "idle" || m["type"] == "user");
    let turn = &after[..end.unwrap_or(after.len())];
    let idle = end.and_then(|i| after.get(i)).filter(|m| m["type"] == "idle");
    let assistant: Vec<&Value> = turn.iter().filter(|m| m["type"] == "assistant").collect();
    let tools = assistant.iter().flat_map(|m| m["content"].as_array().into_iter().flatten()).filter(|p| p["type"] == "tool").map(tool).collect();
    let state = match idle.map(|m| m["outcome"].as_str().unwrap_or("")) {
        Some("succeeded") => State::Idle,
        Some("interrupted") => State::Stopped,
        Some(_) => State::Failed,
        None if !f.permissions.is_empty() => State::NeedsPermission,
        None => State::Running,
    };
    let permission = (state == State::NeedsPermission).then(|| ask(&f.permissions[0]));
    if !state.done() {
        return Turn { state, reply: String::new(), error: None, permission, tools };
    }
    let reply = assistant.last().map(|m| answer(m)).unwrap_or_default();
    let error = assistant.iter().rev().find_map(|m| m["error"]["message"].as_str()).map(str::to_owned).filter(|_| state != State::Idle);
    Turn { state, reply, error, permission: None, tools }
}

/// The text after the last tool call of an assistant message.
fn answer(message: &Value) -> String {
    let parts = message["content"].as_array().cloned().unwrap_or_default();
    let from = parts.iter().rposition(|p| p["type"] == "tool").map_or(0, |i| i + 1);
    parts[from..].iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n").trim().to_owned()
}

fn tool(part: &Value) -> Value {
    let input = &part["state"]["input"];
    let summary = ["command", "path", "pattern", "url", "query", "description"].iter().find_map(|k| input[*k].as_str()).unwrap_or("");
    json!({ "name": part["name"], "status": part["state"]["status"], "summary": cut(summary, 160) })
}

fn ask(request: &Value) -> Value {
    json!({ "tool": request["action"], "summary": request["resources"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).map(|s| cut(&s, 300)) })
}

/// `s` cut to `max` characters (with an ellipsis).
pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_owned() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

/// `reply` from character `offset`, at most `max` characters: the piece, and whether text is left.
pub fn slice(reply: &str, offset: usize, max: usize) -> (String, bool) {
    let rest: String = reply.chars().skip(offset).collect();
    if rest.chars().count() <= max { (rest, false) } else { (rest.chars().take(max).collect(), true) }
}

/// The agent, model, effort and mode the session runs with.
pub fn effective(info: &Value) -> Value {
    json!({ "model": info["model"]["id"], "effort": info["model"]["variant"], "mode": info["agent"] })
}
