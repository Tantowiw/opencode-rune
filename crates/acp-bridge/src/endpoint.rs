//! The delegation endpoint (`docs/acp-delegate-plan.md` §2): a second, scoped credential for a
//! program that hands work to the agent (`crates/acp-mcp`, the MCP server an orchestrator talks
//! to), and the file that tells it where the bridge is.
//!
//! The bridge's password opens everything: answering permission requests, deleting sessions, reading
//! any file, running a shell in a terminal. The **delegate token** opens only [`delegate_allows`]'s
//! routes, checked on the connection thread before the files and terminal routes answer, so a
//! program holding `endpoint.json` can start work, watch it and stop it, but can never approve a
//! permission, read a file or run a command through the bridge. Even within that, it can only
//! prompt, interrupt, re-pick or even read a session the bridge marked as a delegation (`delegate.rs`), and
//! pick modes only up to the user's ceiling (`policy.rs`).
//!
//! `<data folder>/endpoint.json` is `{port, token, name, title, bridge_version, delegate_api,
//! one_session}`, written atomically (temporary file, then rename; 0600 on Unix, the profile folder's
//! ACL on Windows) once the bridge serves, and removed on the way out only while it is still this
//! bridge's own. A file left by a crash is normal: a reader checks a bridge is alive by asking it
//! (`GET /api/info` with the token), never by the file or a process id.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

/// The file's name, in the bridge's data folder.
pub const FILE: &str = "endpoint.json";
/// The version of the delegation routes (`acp/delegate/*` and the scope): a reader that expects
/// another refuses with a clear message instead of misreading a bridge.
pub const DELEGATE_API: u32 = 1;

/// Who a request is, by the credential it carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The password: every route.
    Full,
    /// The delegate token: [`delegate_allows`]'s routes only.
    Delegate,
}

/// A new delegate token: 128 random bits as hex.
pub fn new_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether the delegate token may reach a route (`segs` are the path's decoded segments).
pub fn delegate_allows(method: &str, segs: &[String]) -> bool {
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    match (method, segs.as_slice()) {
        // What the bridge is and offers, and which sessions run (ids only: a one-session agent must
        // not be opened while the user's own turn runs).
        ("GET", ["api", "info" | "agent" | "model"] | ["acp", "status"] | ["api", "session", "active"]) => true,
        // The event stream, cut down to `{type, sessionID}` of delegations (`sse`).
        ("GET", ["api", "event"]) => true,
        // Reading a delegation: `delegate_refusal` lets only marked sessions through. No file, no git
        // (`vcs` takes any folder and runs git there), no list of the user's sessions, no single message.
        ("GET", ["api", "session", _] | ["api", "session", _, "message" | "permission" | "inbox" | "diff"] | ["acp", "delegate", _]) => true,
        // The delegations alone (title and record), never the user's sessions.
        ("GET", ["acp", "delegate"]) => true,
        // Working: make a session, set its model and mode (within the policy ceiling, `policy`), prompt
        // it, stop it, mark it a delegation.
        ("POST", ["api", "session"] | ["api", "session", _, "prompt" | "interrupt" | "model" | "agent"] | ["acp", "delegate", "mark"]) => true,
        _ => false,
    }
}

/// A bridge's published endpoint: removed by [`Published::retract`] while it is still ours.
pub struct Published {
    path: PathBuf,
    token: String,
}

/// What the file says.
pub struct Endpoint<'a> {
    pub port: u16,
    pub token: &'a str,
    pub name: &'a str,
    pub title: &'a str,
    pub one_session: bool,
}

impl Published {
    /// Writes `<dir>/endpoint.json`.
    pub fn write(dir: &Path, e: &Endpoint) -> std::io::Result<Published> {
        let body = json!({
            "port": e.port, "token": e.token, "name": e.name, "title": e.title,
            "bridge_version": env!("CARGO_PKG_VERSION"), "delegate_api": DELEGATE_API, "one_session": e.one_session,
        });
        let (path, tmp) = (dir.join(FILE), dir.join(format!("{FILE}.tmp")));
        // A file left by a crash is cleared first, so the new one is made by this process alone (with its
        // mode from the start), not written into a file somebody else made.
        fs::remove_file(&tmp).ok();
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(&body).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        Ok(Published { path, token: e.token.to_owned() })
    }

    /// Removes the file when it is still this bridge's (a newer bridge in the folder wrote its own).
    pub fn retract(&self) {
        let ours = fs::read(&self.path).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|v| v["token"] == self.token.as_str());
        if ours {
            fs::remove_file(&self.path).ok();
        }
    }
}
