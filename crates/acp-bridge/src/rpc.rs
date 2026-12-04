//! JSON-RPC 2.0 request correlation (state machine 3 in `docs/acp-plan.md` §6).
//!
//! A call is `Pending` from the moment it is written until exactly one terminal outcome:
//! `Answered` (a response with its id), `AgentGone` (the agent exited first) or `TimedOut` (its
//! [`Limit`] passed, reported by a `Tick`). [`step`] is the transition; a terminal outcome removes
//! the call and hands its [`Purpose`] back to the loop.
//!
//! Ids are reserved before a request is sent ([`Rpc::reserve`]), so a state machine can record
//! "request `rpc` sent" in the same transition that asks for it to be sent. Ids the bridge sends
//! are numbers; ids the agent sends (its own requests) are arbitrary JSON (Devin uses UUID
//! strings) and are echoed back as `serde_json::Value`.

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
    /// `authenticate` (`POST /acp/authenticate`).
    Authenticate,
    /// `session/delete` for an app delete (R9).
    Delete { sid: String },
    /// `session/new` that only reads the agent's choices (`config`).
    Probe,
    /// `session/set_config_option` for a session's pick.
    Config { sid: String, id: String },
    /// A request whose answer changes nothing (deleting the probe session).
    Forget,
}

#[derive(Clone, Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

/// Longest `data.details` an error message carries (a trace can run long).
const DETAILS_LIMIT: usize = 2048;

/// What an agent's JSON-RPC error says: its message, with `data.details` when it has them (in
/// place of a bare "Internal error").
fn error_message(e: &Value) -> String {
    let message = e["message"].as_str().unwrap_or("agent error");
    let details = e["data"]["details"].as_str().map(|d| crate::tools::clip(d.trim(), DETAILS_LIMIT)).filter(|d| !d.is_empty());
    match details {
        Some(details) if message == "Internal error" => details.to_owned(),
        Some(details) => format!("{message}: {details}"),
        None => message.to_owned(),
    }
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

/// How long a call may stay pending.
#[derive(Clone, Copy, Debug)]
pub enum Limit {
    /// As long as the agent takes (a prompt turn).
    Unbounded,
    Until(Instant),
}

/// A pending call: the only state a call has before its outcome.
struct Pending {
    purpose: Purpose,
    limit: Limit,
}

enum CallEvent {
    Response(Result<Value, RpcError>),
    AgentGone,
    Tick(Instant),
}

/// The call's transition: `Some(outcome)` ends it, `None` keeps it pending.
fn step(call: &Pending, event: CallEvent) -> Option<Outcome> {
    match (call.limit, event) {
        (_, CallEvent::Response(result)) => Some(Outcome::Answered(result)),
        (_, CallEvent::AgentGone) => Some(Outcome::AgentGone),
        (Limit::Until(at), CallEvent::Tick(now)) if now >= at => Some(Outcome::TimedOut),
        (_, CallEvent::Tick(_)) => None,
    }
}

#[derive(Default)]
pub struct Rpc {
    next: u64,
    pending: HashMap<u64, Pending>,
}

impl Rpc {
    /// A fresh id for a request about to be sent.
    pub fn reserve(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Records request `id` as pending; the line to write.
    pub fn start(&mut self, id: u64, method: &str, params: Value, purpose: Purpose, timeout: Option<Duration>) -> Value {
        let limit = timeout.map_or(Limit::Unbounded, |t| Limit::Until(Instant::now() + t));
        self.pending.insert(id, Pending { purpose, limit });
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    /// A response from the agent: the call it answers, if it is still pending.
    ///
    /// omp answers most failures `-32603 "Internal error"` and says what went wrong in
    /// `data.details` (no model signed in: "No model selected. Use /login, …"): the details are
    /// what the user reads.
    pub fn answer(&mut self, msg: &Value) -> Option<(u64, Purpose, Outcome)> {
        let id = msg["id"].as_u64()?;
        let result = match msg.get("error") {
            Some(e) => Err(RpcError { code: e["code"].as_i64().unwrap_or(0), message: error_message(e) }),
            None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
        };
        let outcome = step(self.pending.get(&id)?, CallEvent::Response(result))?;
        let call = self.pending.remove(&id)?;
        Some((id, call.purpose, outcome))
    }

    /// Calls whose limit passed by `now`.
    pub fn tick(&mut self, now: Instant) -> Vec<(u64, Purpose, Outcome)> {
        let ended: Vec<(u64, Outcome)> = self.pending.iter().filter_map(|(id, call)| step(call, CallEvent::Tick(now)).map(|o| (*id, o))).collect();
        ended.into_iter().filter_map(|(id, outcome)| self.pending.remove(&id).map(|call| (id, call.purpose, outcome))).collect()
    }

    /// Gives up on call `id`: an answer to it, should one come, is ignored (a one-session agent's
    /// prompt in a session it stopped, `single`).
    pub fn abandon(&mut self, id: u64) {
        self.pending.remove(&id);
    }

    /// Every pending call, when the agent is gone.
    pub fn gone(&mut self) -> Vec<(u64, Purpose, Outcome)> {
        let ids: Vec<u64> = self.pending.keys().copied().collect();
        ids.into_iter()
            .filter_map(|id| {
                let outcome = step(self.pending.get(&id)?, CallEvent::AgentGone)?;
                self.pending.remove(&id).map(|call| (id, call.purpose, outcome))
            })
            .collect()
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
