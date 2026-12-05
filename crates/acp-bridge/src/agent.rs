//! The agent process (state machine 1 in `docs/acp-plan.md` §6): spawning `devin acp`, reading
//! its stdout as one JSON-RPC message per line, writing to its stdin from a thread of its own (an
//! agent that stops reading must never freeze the event loop), keeping the last lines of its
//! stderr.
//!
//! The agent runs without the bridge's secrets: `OPENCODE_ACP_PASSWORD` and
//! `OPENCODE_SERVER_PASSWORD` are removed from its environment, so neither it nor a shell command
//! it runs can call the bridge (and, from Fase 2, approve its own permission requests).
//!
//! Devin's stderr is a busy tracing log that can carry commands and paths: it is drained and
//! dropped, never written to the bridge's own log (Fase 3's status page may keep a short tail).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::bridge::Event;
use crate::rpc::RpcError;

/// Variables the agent must not inherit.
pub const SECRETS: [&str; 2] = ["OPENCODE_ACP_PASSWORD", "OPENCODE_SERVER_PASSWORD"];

/// Set on the agent's process (and so inherited by what it starts): it is a worker. An agent that
/// reads OpenCode's MCP servers (Devin does) starts `--acp-mcp` itself, and that MCP then offers no
/// tools, so a delegated agent never delegates again (`docs/acp-delegate-plan.md` §5).
pub const WORKER_ENV: &str = "OPENCODE_ACP_WORKER";

/// What the agent's threads send the loop.
pub enum Incoming {
    Line(Value),
    /// Its stdout closed: it exited (or is about to).
    Eof,
    /// A write to its stdin failed: it can't take requests anymore.
    WriteFailed(String),
}

/// Where the agent is in its life. The running process lives in the states that have one.
#[derive(Debug)]
pub enum AgentState {
    /// Not started yet.
    Spawning,
    /// Started; `initialize` sent.
    Initializing { process: Process },
    /// Initialized: sessions can be made, loaded and prompted.
    Ready { process: Process },
    /// The agent says it needs a sign-in before it makes sessions; `reason` says why it stands here.
    AuthRequired { process: Process, reason: AuthReason },
    /// `authenticate` sent (the agent's own login flow, Devin's opens the browser).
    Authenticating { process: Process },
    /// Gone (or never started), with why.
    Exited { reason: String },
}

/// Why a sign-in is wanted: the agent asked, or the last sign-in failed (with the agent's words).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthReason {
    Asked,
    Failed(String),
}

pub enum AgentEvent {
    Spawned { process: Process },
    Initialized(Result<Value, RpcError>),
    AuthNeeded,
    /// The user asked to sign in (`POST /acp/authenticate`).
    AuthStart,
    /// `authenticate` answered.
    Authenticated(Result<(), String>),
    Gone { reason: String },
}

/// What a transition asks the loop to do.
#[derive(Debug)]
pub enum AgentEffect {
    None,
    /// Now `Ready`: start the work that waited (session list, creates, loads).
    Ready,
    /// Now unusable: fail what waits on it, and stop `stop` when the process is still around.
    Unusable { stop: Option<Process> },
    /// Send `authenticate`.
    Authenticate,
}

pub fn step(state: &mut AgentState, event: AgentEvent) -> AgentEffect {
    let current = std::mem::replace(state, AgentState::Spawning);
    let (next, effect) = match (current, event) {
        (exited @ AgentState::Exited { .. }, _) => (exited, AgentEffect::None),
        (AgentState::Spawning, AgentEvent::Spawned { process }) => (AgentState::Initializing { process }, AgentEffect::None),
        (AgentState::Initializing { process }, AgentEvent::Initialized(Ok(_))) => (AgentState::Ready { process }, AgentEffect::Ready),
        (AgentState::Initializing { process }, AgentEvent::Initialized(Err(e))) => {
            (AgentState::Exited { reason: format!("initialize failed: {}", e.message) }, AgentEffect::Unusable { stop: Some(process) })
        }
        (AgentState::Ready { process }, AgentEvent::AuthNeeded) => (AgentState::AuthRequired { process, reason: AuthReason::Asked }, AgentEffect::Unusable { stop: None }),
        // Signing in only when the agent wants it: a Ready agent stays Ready (a failed sign-in
        // there would turn a healthy agent into one that asks for a sign-in).
        (AgentState::AuthRequired { process, .. }, AgentEvent::AuthStart) => (AgentState::Authenticating { process }, AgentEffect::Authenticate),
        (AgentState::Authenticating { process }, AgentEvent::Authenticated(Ok(()))) => (AgentState::Ready { process }, AgentEffect::Ready),
        (AgentState::Authenticating { process }, AgentEvent::Authenticated(Err(why))) => (AgentState::AuthRequired { process, reason: AuthReason::Failed(why) }, AgentEffect::None),
        (AgentState::Initializing { process } | AgentState::Ready { process } | AgentState::AuthRequired { process, .. } | AgentState::Authenticating { process }, AgentEvent::Gone { reason }) => {
            (AgentState::Exited { reason }, AgentEffect::Unusable { stop: Some(process) })
        }
        (AgentState::Spawning, AgentEvent::Gone { reason }) => (AgentState::Exited { reason }, AgentEffect::Unusable { stop: None }),
        (other, _) => (other, AgentEffect::None),
    };
    *state = next;
    effect
}

impl AgentState {
    pub fn ready(&self) -> bool {
        matches!(self, AgentState::Ready { .. })
    }

    /// Whether work that waits for `Ready` can still hope for it.
    pub fn pending(&self) -> bool {
        matches!(self, AgentState::Spawning | AgentState::Initializing { .. } | AgentState::Authenticating { .. })
    }

    pub fn authenticating(&self) -> bool {
        matches!(self, AgentState::Authenticating { .. })
    }

    /// Where it stands, for `GET /acp/status` (the plugin's server entry follows it).
    pub fn status(&self) -> &'static str {
        match self {
            AgentState::Spawning | AgentState::Initializing { .. } => "starting",
            AgentState::Ready { .. } => "ready",
            AgentState::AuthRequired { .. } => "auth",
            AgentState::Authenticating { .. } => "authenticating",
            AgentState::Exited { .. } => "failed",
        }
    }

    /// The running process, in the states that have one.
    pub fn process(&self) -> Option<&Process> {
        match self {
            AgentState::Initializing { process } | AgentState::Ready { process } | AgentState::AuthRequired { process, .. } | AgentState::Authenticating { process } => Some(process),
            AgentState::Spawning | AgentState::Exited { .. } => None,
        }
    }

    /// Why the agent can't take work, for an error the app shows.
    pub fn why(&self, title: &str) -> String {
        match self {
            AgentState::Spawning | AgentState::Initializing { .. } => format!("{title} is starting"),
            AgentState::Ready { .. } => format!("{title} is unavailable"),
            AgentState::AuthRequired { reason: AuthReason::Asked, .. } => format!("{title} needs you to sign in (Sign in on its server)"),
            AgentState::AuthRequired { reason: AuthReason::Failed(why), .. } => format!("Signing in to {title} failed: {why}"),
            AgentState::Authenticating { .. } => format!("{title} is signing in"),
            AgentState::Exited { reason } => format!("{title} stopped ({reason})"),
        }
    }
}

/// The running process and its pipes.
pub struct Process {
    child: Child,
    /// Lines for the writer thread; dropping it closes the agent's stdin.
    writer: Option<Sender<Vec<u8>>>,
}

impl std::fmt::Debug for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Process({})", self.child.id())
    }
}

impl Process {
    /// Spawns `command` with piped stdio; its stdout lines and write failures go to `tx`.
    pub fn spawn(command: &[String], tx: Sender<Event>) -> std::io::Result<Process> {
        let (program, args) = command.split_first().ok_or_else(|| std::io::Error::other("empty agent command"))?;
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for name in SECRETS {
            cmd.env_remove(name);
        }
        cmd.env(WORKER_ENV, program);
        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no agent stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no agent stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no agent stderr"))?;
        let out = tx.clone();
        std::thread::Builder::new().name("acp-agent-out".into()).spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                // Invalid UTF-8 is replaced, not taken as the end of the stream.
                let line = String::from_utf8_lossy(&buf);
                if line.trim().is_empty() {
                    continue;
                }
                // A line that isn't JSON (a stray log) is not a protocol message: skipped.
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && out.send(Event::Agent(Incoming::Line(value))).is_err()
                {
                    return;
                }
            }
            out.send(Event::Agent(Incoming::Eof)).ok();
        })?;
        let (writer, lines) = mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new().name("acp-agent-in".into()).spawn(move || {
            for line in lines {
                if let Err(error) = stdin.write_all(&line).and_then(|()| stdin.flush()) {
                    tx.send(Event::Agent(Incoming::WriteFailed(error.to_string()))).ok();
                    return;
                }
            }
        })?;
        // Drained so the agent never blocks on a full pipe.
        std::thread::Builder::new().name("acp-agent-err".into()).spawn(move || {
            std::io::copy(&mut BufReader::new(stderr), &mut std::io::sink()).ok();
        })?;
        Ok(Process { child, writer: Some(writer) })
    }

    /// Queues one message line for the writer thread; never blocks.
    pub fn send(&self, msg: &Value) -> bool {
        let Ok(mut line) = serde_json::to_vec(msg) else { return false };
        line.push(b'\n');
        self.writer.as_ref().is_some_and(|w| w.send(line).is_ok())
    }

    /// Closes its stdin (an ACP agent exits on EOF), waits briefly, then kills it if it lingers;
    /// how it ended.
    pub fn stop(&mut self) -> String {
        self.writer = None;
        let until = Instant::now() + Duration::from_millis(1500);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.to_string(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(30)),
                Ok(None) | Err(_) => {
                    self.child.kill().ok();
                    return self.child.wait().map_or_else(|e| e.to_string(), |s| format!("killed ({s})"));
                }
            }
        }
    }
}
