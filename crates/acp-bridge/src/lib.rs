//! A local bridge that lets OpenCode (Rune) talk to an Agent Client Protocol agent (`devin acp`)
//! as if it were an OpenCode server: it speaks ACP (JSON-RPC 2.0, one message per line) to the
//! agent over stdio and serves the subset of OpenCode's HTTP/SSE API the app uses on
//! `127.0.0.1`, behind Basic auth. The contract is `docs/acp-contract.md`; the plan
//! `docs/acp-plan.md`.
//!
//! The official app has no ACP support: this is a fork-only feature, so behaviour cites the
//! recorded OpenCode 2.3.2 traffic in the contract rather than `anomalyco/opencode` sources.
//!
//! Shape: one event loop ([`bridge`]) owns every piece of state; threads (HTTP connections, the
//! agent's stdout and stderr, a ticker) only send it events. Each behaviour with phases is an
//! explicit state machine with a `step` function returning effects for the loop to run.

#![forbid(unsafe_code)]

mod admin;
mod agent;
mod bridge;
mod config;
mod delegate;
mod endpoint;
mod files;
mod http;
mod ids;
mod link;
mod list;
mod load;
mod payload;
mod permission;
mod policy;
mod prompt;
mod replay;
mod routes;
mod rpc;
mod session;
mod single;
mod sse;
mod store;
mod stream;
mod term;
mod term_ws;
mod tools;
mod turn;

use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;

/// What the bridge is started with. The app computes `data_dir` (its own data folder plus
/// `acp-bridge/<agent>/`) and reads the password: this crate never reaches up into the app.
pub struct Config {
    /// Where the session map and transcripts live (created 0700; files 0600).
    pub data_dir: PathBuf,
    /// The Basic auth password every request must carry (user `opencode`).
    pub password: String,
    /// The agent's command line, e.g. `["devin", "acp"]`.
    pub agent: Vec<String>,
    /// The agent's id in the API (`/api/agent`, `/api/model`, `/api/provider`), e.g. `devin`.
    pub name: String,
    /// The agent's display name, e.g. `Devin`.
    pub title: String,
    /// Whether a parent holds the bridge's stdin (it ends when stdin closes).
    pub parent: admin::Parent,
    /// Whether the agent keeps one session live at a time (`single`; pi through pi-acp).
    pub one_session: bool,
}

pub use admin::Parent;

/// Runs the bridge until its event loop ends; the process exit code.
///
/// Binds `127.0.0.1` on a free port and prints `{"port":N}` as the first stdout line, so the
/// parent learns the port without racing for one.
pub fn run(config: Config) -> i32 {
    // The folder's lock first: a second bridge on the same folder fails before it says a port.
    let disk = match store::Disk::open(&config.data_dir) {
        Ok(disk) => disk,
        Err(error) => {
            eprintln!("acp-bridge: data folder {}: {error}", config.data_dir.display());
            return 1;
        }
    };
    let listener = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("acp-bridge: bind 127.0.0.1: {error}");
            return 1;
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(error) => {
            eprintln!("acp-bridge: local address: {error}");
            return 1;
        }
    };
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{{\"port\":{port}}}").and_then(|()| out.flush()).is_err() {
        return 1;
    }
    drop(out);
    bridge::run(config, disk, listener, port)
}
