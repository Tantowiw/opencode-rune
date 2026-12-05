//! `--acp-mcp [--data-dir <app data folder>]`: this binary run as the MCP server that hands work to
//! the ACP agents the app runs (`crates/acp-mcp`, `docs/acp-delegate-plan.md`). A fork-only feature.
//!
//! It runs from `run_native` before storage, the single-instance claim and any window, speaks MCP
//! on stdin and stdout (nothing else prints to stdout) and ends when stdin closes. Delegated
//! sessions keep running in the app's bridges.
//!
//! It finds the bridges in this build's own data folder (`dirs::data()`, which `RUNE_DIRS_ROOT`
//! moves) unless `--data-dir` names another build's. `ACP_MCP_WAIT_SECONDS` sets how long a tool
//! call waits for an agent before answering with where things stand (50 by default: a client's own
//! tool timeout may be shorter), and `ACP_MCP_ROLES` the roles file (the user's
//! `~/.config/opencode/agent-roles.json` by default).

use std::path::PathBuf;
use std::time::Duration;

pub fn run_if_asked() {
    let args: Vec<String> = std::env::args().collect();
    if !args.iter().any(|a| a == "--acp-mcp") {
        return;
    }
    let flag = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).filter(|v| !v.trim().is_empty() && !v.starts_with("--"));
    // A relative path means the folder this process starts in, which an orchestrator chooses: made absolute now.
    let absolute = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
    let data = flag("--data-dir").map(PathBuf::from).map(absolute).or_else(crate::workspace::system::dirs::data);
    let Some(data) = data else {
        eprintln!("acp-mcp: no data folder");
        std::process::exit(1);
    };
    // The process boundary: the one place these settings are read from the environment.
    #[allow(clippy::disallowed_methods)]
    let (wait, roles, worker) = (std::env::var("ACP_MCP_WAIT_SECONDS").ok(), std::env::var("ACP_MCP_ROLES").ok(), std::env::var("OPENCODE_ACP_WORKER").ok());
    // Started by an agent a bridge runs (`acp_bridge::agent::WORKER_ENV`): a worker, which can't delegate.
    let seat = worker.filter(|w| !w.is_empty()).map_or(acp_mcp::Seat::Orchestrator, |agent| acp_mcp::Seat::Worker { agent });
    let wait = wait.and_then(|s| s.trim().parse::<f64>().ok()).filter(|s| *s >= 0.0).unwrap_or(50.0);
    let config = acp_mcp::Config { seat, bridges_dir: data.join("acp-bridge"), wait: Duration::from_secs_f64(wait.min(3600.0)), roles_path: roles.filter(|r| !r.is_empty()).map(PathBuf::from).map(absolute) };
    std::process::exit(acp_mcp::run(config));
}
