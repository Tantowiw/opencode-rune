//! The agent process (state machine 1 in `docs/acp-plan.md` §6): spawning `devin acp`, reading
//! its stdout as one JSON-RPC message per line, keeping the last lines of its stderr, writing
//! requests to its stdin.
//!
//! Devin's stderr is a busy tracing log (dozens of lines a second), so only the last
//! [`TAIL_LINES`] are kept, to explain an exit.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::bridge::Event;
use crate::rpc::RpcError;

const TAIL_LINES: usize = 8;

/// What the agent's reader threads send the loop.
pub enum Incoming {
    Line(Value),
    /// Its stdout closed: it exited (or is about to).
    Eof,
}

/// Where the agent is in its life.
#[derive(Debug)]
pub enum AgentState {
    /// Started, `initialize` not sent yet.
    Spawning,
    /// `initialize` sent.
    Initializing,
    /// Initialized: sessions can be made, loaded and prompted.
    Ready,
    /// The agent says it needs a sign-in before it makes sessions (handled in Fase 3).
    AuthRequired,
    /// Gone (or never started), with why and its last stderr lines.
    Exited { reason: String, tail: Vec<String> },
}

pub enum AgentEvent {
    InitializeSent,
    Initialized(Result<Value, RpcError>),
    AuthNeeded,
    Gone { reason: String, tail: Vec<String> },
}

/// What a transition asks the loop to do.
#[derive(Debug, PartialEq, Eq)]
pub enum AgentEffect {
    None,
    /// Now `Ready`: start the work that waited (session list, creates, loads).
    Ready,
    /// Now unusable: fail what waits on it.
    Unusable,
}

pub fn step(state: &mut AgentState, event: AgentEvent) -> AgentEffect {
    match (&*state, event) {
        (AgentState::Exited { .. }, _) => AgentEffect::None,
        (_, AgentEvent::Gone { reason, tail }) => {
            *state = AgentState::Exited { reason, tail };
            AgentEffect::Unusable
        }
        (AgentState::Spawning, AgentEvent::InitializeSent) => {
            *state = AgentState::Initializing;
            AgentEffect::None
        }
        (AgentState::Initializing, AgentEvent::Initialized(Ok(_))) => {
            *state = AgentState::Ready;
            AgentEffect::Ready
        }
        (AgentState::Initializing, AgentEvent::Initialized(Err(e))) => {
            *state = AgentState::Exited { reason: format!("initialize failed: {}", e.message), tail: Vec::new() };
            AgentEffect::Unusable
        }
        (AgentState::Ready, AgentEvent::AuthNeeded) => {
            *state = AgentState::AuthRequired;
            AgentEffect::Unusable
        }
        _ => AgentEffect::None,
    }
}

impl AgentState {
    pub fn ready(&self) -> bool {
        matches!(self, AgentState::Ready)
    }

    /// Whether work that waits for `Ready` can still hope for it.
    pub fn pending(&self) -> bool {
        matches!(self, AgentState::Spawning | AgentState::Initializing)
    }

    /// Why the agent can't take work, for an error the app shows.
    pub fn why(&self) -> String {
        match self {
            AgentState::Spawning | AgentState::Initializing => "The agent is starting".into(),
            AgentState::Ready => String::new(),
            AgentState::AuthRequired => "The agent needs you to sign in (run `devin auth login`)".into(),
            AgentState::Exited { reason, tail } => {
                let tail = tail.last().map(|l| format!(": {l}")).unwrap_or_default();
                format!("The agent stopped ({reason}){tail}")
            }
        }
    }
}

/// The running process and its pipes.
pub struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    tail: Arc<Mutex<VecDeque<String>>>,
}

impl Process {
    /// Spawns `command` with piped stdio; its stdout lines go to `tx` as [`Event::Agent`].
    pub fn spawn(command: &[String], tx: Sender<Event>) -> std::io::Result<Process> {
        let (program, args) = command.split_first().ok_or_else(|| std::io::Error::other("empty agent command"))?;
        let mut child = Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no agent stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no agent stderr"))?;
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        std::thread::Builder::new().name("acp-agent-out".into()).spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                // A line that isn't JSON (a stray log) is not a protocol message: skipped.
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && tx.send(Event::Agent(Incoming::Line(value))).is_err()
                {
                    return;
                }
            }
            tx.send(Event::Agent(Incoming::Eof)).ok();
        })?;
        let keep = tail.clone();
        std::thread::Builder::new().name("acp-agent-err".into()).spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                let mut tail = keep.lock().unwrap_or_else(PoisonError::into_inner);
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        })?;
        Ok(Process { child, stdin, tail })
    }

    /// Writes one message line.
    pub fn send(&mut self, msg: &Value) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| std::io::Error::other("agent stdin closed"))?;
        let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
        line.push(b'\n');
        stdin.write_all(&line)?;
        stdin.flush()
    }

    /// The last stderr lines.
    pub fn tail(&self) -> Vec<String> {
        self.tail.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }

    /// How it ended, once its stdout closed (waits briefly for the exit status).
    pub fn reap(&mut self) -> String {
        let until = Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.to_string(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                Ok(None) => return "stdout closed".into(),
                Err(e) => return e.to_string(),
            }
        }
    }

    /// Closes its stdin (an ACP agent exits on EOF), then kills it if it lingers.
    pub fn stop(&mut self) {
        self.stdin = None;
        let until = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < until {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        self.child.kill().ok();
        self.child.wait().ok();
    }
}
