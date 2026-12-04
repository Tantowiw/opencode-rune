//! JSON-RPC 2.0 request correlation (state machine 3 in `docs/acp-plan.md` §6).
//!
//! Each request the bridge sends is `Pending` from the moment it is written until exactly one
//! terminal outcome: `Answered` (a response with its id), `AgentGone` (the agent exited first) or
//! `TimedOut` (its deadline passed). A call lives in `pending` only while it is `Pending`; every
//! transition removes it and hands its [`Purpose`] and [`Outcome`] back to the loop.
//!
//! Ids the bridge sends are numbers; ids the agent sends (its own requests, such as
//! `session/request_permission`) are arbitrary JSON (Devin uses UUID strings) and are echoed back
//! as `serde_json::Value`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Why a request was sent: what the loop does with its outcome.
#[derive(Clone, Debug)]
pub enum Purpose {
    Initialize,
    NewSession { sid: String },
    Load { sid: String },
    Prompt { sid: String },
    List,
    Close,
}

#[derive(Clone, Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    /// ACP's `auth_required` error (`-32000`).
    pub fn auth_required(&self) -> bool {
        self.code == -32000
    }
}

#[derive(Debug)]
pub enum Outcome {
    Answered(Result<Value, RpcError>),
    AgentGone,
    TimedOut,
}

struct Pending {
    purpose: Purpose,
    deadline: Option<Instant>,
}

#[derive(Default)]
pub struct Rpc {
    next: u64,
    pending: HashMap<u64, Pending>,
}

impl Rpc {
    /// A new request: its id and the line to write. `timeout: None` waits as long as the agent
    /// takes (a prompt turn).
    pub fn request(&mut self, method: &str, params: Value, purpose: Purpose, timeout: Option<Duration>) -> (u64, Value) {
        self.next += 1;
        let id = self.next;
        self.pending.insert(id, Pending { purpose, deadline: timeout.map(|t| Instant::now() + t) });
        (id, json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
    }

    /// A response from the agent: the call it answers, if it is still pending.
    pub fn answer(&mut self, msg: &Value) -> Option<(Purpose, Outcome)> {
        let id = msg["id"].as_u64()?;
        let call = self.pending.remove(&id)?;
        let result = match msg.get("error") {
            Some(e) => Err(RpcError { code: e["code"].as_i64().unwrap_or(0), message: e["message"].as_str().unwrap_or("agent error").to_owned() }),
            None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
        };
        Some((call.purpose, Outcome::Answered(result)))
    }

    /// Calls whose deadline passed by `now`.
    pub fn expire(&mut self, now: Instant) -> Vec<(Purpose, Outcome)> {
        let late: Vec<u64> = self.pending.iter().filter(|(_, p)| p.deadline.is_some_and(|d| d <= now)).map(|(id, _)| *id).collect();
        late.into_iter().filter_map(|id| self.pending.remove(&id)).map(|p| (p.purpose, Outcome::TimedOut)).collect()
    }

    /// Every pending call, when the agent exited.
    pub fn gone(&mut self) -> Vec<(Purpose, Outcome)> {
        self.pending.drain().map(|(_, p)| (p.purpose, Outcome::AgentGone)).collect()
    }
}

/// A notification line (no id).
pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// A response line to the agent's request `id`.
pub fn result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// An error response line to the agent's request `id`.
pub fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}
