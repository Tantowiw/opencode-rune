//! MCP over stdio: JSON-RPC 2.0, one message per line, stdout for nothing else. One event loop
//! reads the connection and writes it; each tool call runs on a thread of its own and reports back
//! as an event, so the reader is never waiting on a tool (a `stop` is heard while a `wait` is open).
//!
//! ```text
//! AwaitingInitialize --initialize--> Ready{calls} --stdin closed--> Closed
//! AwaitingInitialize: only initialize and ping are answered; the rest is -32002 "not initialized"
//! Ready: tools/call adds a call (Running), its Done removes it; notifications/cancelled makes it Cancelled:
//!        its *wait* ends (never the agent's turn) and its answer is not sent; progress goes out only for a
//!        call that sent a progressToken
//! A batch (a JSON array) is not supported: -32600. A call whose thread cannot start still gets an answer.
//! ```
//!
//! A tool that fails answers `isError: true` with its message, not a JSON-RPC error: the model reads it.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::events::Cancel;
use crate::{Hub, schema, tools};

/// The MCP revisions this server answers as (the client's own when it is one of them).
const VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

const INSTRUCTIONS: &str = "Delegate work to coding agents running in OpenCode (Rune). Call list_agents or roles, then delegate with a task that stands alone; wait for the result; check it with result (the diff) before you trust it. The user sees the session in the app and answers its permission requests there. Do not edit the files a delegate is working on until it is done.";

pub enum Event {
    Line(String),
    Eof,
    Done { id: Value, outcome: Result<Value, String> },
    Progress { id: Value, message: String },
}

#[derive(PartialEq, Eq)]
enum CallState {
    Running,
    /// The client cancelled the request: it is not answered.
    Cancelled,
}

struct Call {
    id: Value,
    cancel: Arc<Cancel>,
    state: CallState,
    token: Option<Value>,
    sent: u64,
}

enum Conn {
    AwaitingInitialize,
    Ready { calls: Vec<Call> },
    Closed,
}

enum Effect {
    Send(Value),
    Spawn { id: Value, name: String, args: Value, cancel: Arc<Cancel>, progress: bool },
    Cancel(Arc<Cancel>),
    Exit,
}

fn reply(id: &Value, result: Value) -> Effect {
    Effect::Send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn error(id: &Value, code: i64, message: &str) -> Effect {
    Effect::Send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
}

/// A worker's server (`crate::Seat::Worker`): it lists no tools.
const WORKER_INSTRUCTIONS: &str = "This agent is itself working on a task delegated from OpenCode (Rune), so delegating further is turned off here: this server offers no tools. Do the task yourself.";

fn initialized(id: &Value, params: &Value, seat: &crate::Seat) -> Effect {
    let asked = params["protocolVersion"].as_str().unwrap_or("");
    let version = VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or("2025-06-18");
    reply(
        id,
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "opencode-acp-delegate", "version": env!("CARGO_PKG_VERSION") },
            "instructions": match seat {
                crate::Seat::Orchestrator => INSTRUCTIONS,
                crate::Seat::Worker { .. } => WORKER_INSTRUCTIONS,
            },
        }),
    )
}

fn step(conn: &mut Conn, seat: &crate::Seat, event: Event) -> Vec<Effect> {
    match event {
        Event::Eof => {
            *conn = Conn::Closed;
            vec![Effect::Exit]
        }
        Event::Line(line) => {
            match serde_json::from_str::<Value>(&line) {
                Err(_) => vec![error(&Value::Null, -32700, "Parse error")],
                Ok(Value::Array(_)) => vec![error(&Value::Null, -32600, "Batch requests are not supported: send one message per line")],
                Ok(msg) => line_in(conn, seat, &msg),
            }
        }
        Event::Done { id, outcome } => {
            let Conn::Ready { calls } = conn else { return Vec::new() };
            let Some(at) = calls.iter().position(|c| c.id == id) else { return Vec::new() };
            let call = calls.remove(at);
            // A cancelled request is not answered (MCP: the receiver SHOULD NOT respond).
            if call.state == CallState::Cancelled {
                return Vec::new();
            }
            let result = match outcome {
                Ok(v) => json!({ "content": [{ "type": "text", "text": v.to_string() }], "isError": false }),
                Err(message) => json!({ "content": [{ "type": "text", "text": message }], "isError": true }),
            };
            vec![reply(&id, result)]
        }
        Event::Progress { id, message } => {
            let Conn::Ready { calls } = conn else { return Vec::new() };
            let Some(call) = calls.iter_mut().find(|c| c.id == id && c.state == CallState::Running) else { return Vec::new() };
            let Some(token) = call.token.clone() else { return Vec::new() };
            call.sent += 1;
            vec![Effect::Send(json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "progressToken": token, "progress": call.sent, "message": message } }))]
        }
    }
}

fn line_in(conn: &mut Conn, seat: &crate::Seat, msg: &Value) -> Vec<Effect> {
    let method = msg["method"].as_str().unwrap_or("");
    let id = msg.get("id").filter(|i| !i.is_null());
    let params = &msg["params"];
    // A response to something this server never asked, or a notification it does not use.
    let Some(id) = id else {
        if let (Conn::Ready { calls }, "notifications/cancelled") = (&mut *conn, method)
            && let Some(call) = calls.iter_mut().find(|c| params["requestId"] == c.id)
        {
            call.state = CallState::Cancelled;
            return vec![Effect::Cancel(call.cancel.clone())];
        }
        return Vec::new();
    };
    match (&mut *conn, method) {
        (Conn::Closed, _) => Vec::new(),
        (Conn::AwaitingInitialize, "initialize") => {
            *conn = Conn::Ready { calls: Vec::new() };
            vec![initialized(id, params, seat)]
        }
        (_, "ping") => vec![reply(id, json!({}))],
        (Conn::AwaitingInitialize, "tools/list" | "tools/call") => vec![error(id, -32002, "Server not initialized: send initialize first")],
        (Conn::Ready { .. }, "initialize") => vec![initialized(id, params, seat)],
        (Conn::Ready { .. }, "tools/list") => match seat {
            crate::Seat::Orchestrator => vec![reply(id, json!({ "tools": schema::tools() }))],
            crate::Seat::Worker { .. } => vec![reply(id, json!({ "tools": [] }))],
        },
        (Conn::Ready { .. }, "tools/call") if matches!(seat, crate::Seat::Worker { .. }) => vec![error(id, -32602, WORKER_INSTRUCTIONS)],
        (Conn::Ready { calls }, "tools/call") => {
            let Some(name) = params["name"].as_str().filter(|n| tools::known(n)) else { return vec![error(id, -32602, "Unknown tool")] };
            let cancel = Arc::new(Cancel::default());
            let token = params["_meta"]["progressToken"].clone();
            let token = (!token.is_null()).then_some(token);
            calls.push(Call { id: id.clone(), cancel: cancel.clone(), state: CallState::Running, token: token.clone(), sent: 0 });
            vec![Effect::Spawn { id: id.clone(), name: name.to_owned(), args: params["arguments"].clone(), cancel, progress: token.is_some() }]
        }
        (_, _) => vec![error(id, -32601, "Method not found")],
    }
}

/// Serves until stdin closes; the exit code.
pub fn serve(hub: &Arc<Hub>) -> i32 {
    let (tx, rx) = mpsc::channel();
    let reader = tx.clone();
    let spawned = std::thread::Builder::new().name("acp-mcp-stdin".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(line) if !line.trim().is_empty() => {
                    if reader.send(Event::Line(line)).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        reader.send(Event::Eof).ok();
    });
    if spawned.is_err() {
        eprintln!("acp-mcp: could not read stdin");
        return 1;
    }
    let mut conn = Conn::AwaitingInitialize;
    let mut out = std::io::stdout().lock();
    for event in &rx {
        for effect in step(&mut conn, &hub.seat, event) {
            match effect {
                Effect::Send(v) => {
                    if writeln!(out, "{v}").and_then(|()| out.flush()).is_err() {
                        return 0;
                    }
                }
                Effect::Spawn { id, name, args, cancel, progress } => spawn(hub, &tx, id, name, args, cancel, progress),
                Effect::Cancel(cancel) => cancel.cancel(),
                Effect::Exit => return 0,
            }
        }
    }
    0
}

fn spawn(hub: &Arc<Hub>, tx: &Sender<Event>, id: Value, name: String, args: Value, cancel: Arc<Cancel>, progress: bool) {
    let (hub, tx_done, tx_progress) = (hub.clone(), tx.clone(), tx.clone());
    let (call_id, failed_id) = (id.clone(), id.clone());
    let spawned = std::thread::Builder::new().name(format!("acp-mcp-{name}")).spawn(move || {
        let say = move |message: &str| {
            if progress {
                tx_progress.send(Event::Progress { id: call_id.clone(), message: message.to_owned() }).ok();
            }
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tools::call(&hub, &name, &args, &cancel, &say))).unwrap_or_else(|_| Err("internal error: the tool call failed unexpectedly".to_owned()));
        tx_done.send(Event::Done { id, outcome }).ok();
    });
    if spawned.is_err() {
        eprintln!("acp-mcp: could not start a thread for a tool call");
        // The call is still answered.
        tx.send(Event::Done { id: failed_id, outcome: Err("the server could not start a thread for this call".to_owned()) }).ok();
    }
}
