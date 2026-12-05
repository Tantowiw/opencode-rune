//! The MCP server an orchestrator uses to hand work to the ACP agents this app runs (Devin, omp,
//! pi): `opencode-desktop --acp-mcp`. Plan: `docs/acp-delegate-plan.md`; contract:
//! `docs/acp-contract.md` §16.
//!
//! ```text
//! Orchestrator --MCP stdio--> acp-mcp --HTTP + delegate token--> the app's bridge --ACP--> agent
//! ```
//!
//! It runs no agent itself. It finds the bridges the app keeps running (`discover`), starts sessions
//! in them like the app does (so they show in the app, their permission requests wait in its dock,
//! and the user can stop them), and reports what the bridge holds. The delegate token reaches only
//! a short list of routes: this server cannot approve a permission request, read a file or run a
//! command through the bridge. The app has to be running: with it closed every tool says so.
//!
//! Shape: one event loop ([`mcp`]) reads the connection and writes it; each tool call runs on a
//! thread of its own, so a `stop` is heard while a `wait` is open. Behaviours with phases are
//! explicit state machines (`mcp`'s connection, `delegate`, `discover`, `events`).

#![forbid(unsafe_code)]

mod catalog;
mod client;
mod delegate;
mod discover;
mod events;
mod git;
mod ids;
mod mcp;
mod review;
mod roles;
mod schema;
mod session;
mod status;
mod tools;
mod worktrees;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How the server is started.
/// Who started this server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seat {
    /// An orchestrator (OpenCode, Claude Code, …): every tool.
    Orchestrator,
    /// An agent a bridge runs (`OPENCODE_ACP_WORKER` set by `acp_bridge`'s agent spawn): no tools,
    /// so a delegated agent can't delegate again.
    Worker { agent: String },
}

pub struct Config {
    /// Who started this server.
    pub seat: Seat,
    /// `<data folder>/acp-bridge`: where the bridges publish `endpoint.json`.
    pub bridges_dir: PathBuf,
    /// How long a tool call waits for the agent before it answers with where things stand.
    pub wait: Duration,
    /// The roles file (the user's `~/.config/opencode/agent-roles.json` when `None`).
    pub roles_path: Option<PathBuf>,
}

/// What the tool calls share.
pub struct Hub {
    pub seat: Seat,
    pub discovery: Arc<discover::Discovery>,
    pub board: Arc<events::Board>,
    pub wait: Duration,
    pub roles_path: Option<PathBuf>,
    /// The delegations this server started or found, by session id (the bridge holds the records).
    pub known: Mutex<BTreeMap<String, session::Handle>>,
    /// The latest prompt this server sent to each session (a restarted server reads it from the
    /// transcript: the newest one).
    pub prompts: Mutex<BTreeMap<String, String>>,
    /// Held from a delegation's validation to its prompt for a role with `max_parallel`, so two
    /// at once never both see room for one.
    pub gate: Mutex<()>,
}

impl Hub {
    pub fn remember(&self, h: &session::Handle) {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).insert(h.sid.clone(), h.clone());
    }

    pub fn set_prompt(&self, sid: &str, prompt: &str) {
        self.prompts.lock().unwrap_or_else(PoisonError::into_inner).insert(sid.to_owned(), prompt.to_owned());
    }
}

/// Serves MCP on stdin and stdout until stdin closes; the process exit code. Nothing else may print
/// to stdout.
pub fn run(config: Config) -> i32 {
    let hub = Arc::new(Hub {
        seat: config.seat,
        discovery: Arc::new(discover::Discovery::new(config.bridges_dir)),
        board: Arc::new(events::Board::default()),
        wait: config.wait,
        roles_path: config.roles_path,
        known: Mutex::new(BTreeMap::new()),
        prompts: Mutex::new(BTreeMap::new()),
        gate: Mutex::new(()),
    });
    mcp::serve(&hub)
}
