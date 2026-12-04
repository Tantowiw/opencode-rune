//! `--acp-bridge [-- <agent command…>]`: this binary run as the ACP bridge process
//! (`crates/acp-bridge`, `docs/acp-plan.md`). A fork-only feature: the official app has no ACP.
//!
//! It runs from `run_native` before storage, the single-instance claim and any window, and exits
//! when the bridge ends. The agent command defaults to `devin acp`. The bridge's files go under
//! this app's data folder (`dirs::data()` + `acp-bridge/<agent>/`), computed here so the crate
//! never reaches up into the app.
//!
//! The password comes first from the first line of stdin, the way the plugin that starts the
//! bridge passes it; only when stdin is a terminal or says nothing does a development run's
//! `OPENCODE_ACP_PASSWORD` count. Never the command line, which any local process can read; the
//! agent the bridge starts never inherits it (`crates/acp-bridge/src/agent.rs`).

use std::io::{BufRead, IsTerminal};

pub fn run_if_asked() {
    let args: Vec<String> = std::env::args().collect();
    if !args.iter().any(|a| a == "--acp-bridge") {
        return;
    }
    let agent: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) if i + 1 < args.len() => args[i + 1..].to_vec(),
        _ => vec!["devin".into(), "acp".into()],
    };
    let name = std::path::Path::new(&agent[0]).file_stem().and_then(|s| s.to_str()).unwrap_or("agent").to_ascii_lowercase();
    let title = name.chars().next().map(|c| c.to_uppercase().chain(name.chars().skip(1)).collect()).unwrap_or_default();
    let Some(data) = crate::workspace::system::dirs::data() else {
        eprintln!("acp-bridge: no data folder");
        std::process::exit(1);
    };
    let from_stdin = (!std::io::stdin().is_terminal())
        .then(|| {
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line).ok()?;
            Some(line.trim().to_owned()).filter(|p| !p.is_empty())
        })
        .flatten();
    // The process boundary: the one place the bridge's secret is read from the environment.
    #[allow(clippy::disallowed_methods)]
    // A password on stdin means a parent holds stdin (the plugin): the bridge ends when it closes.
    let parent = if from_stdin.is_some() { acp_bridge::Parent::Stdin } else { acp_bridge::Parent::Detached };
    let password = from_stdin.or_else(|| std::env::var("OPENCODE_ACP_PASSWORD").ok().filter(|p| !p.is_empty()));
    let Some(password) = password else {
        eprintln!("acp-bridge: no password (write it as the first line of stdin, or set OPENCODE_ACP_PASSWORD)");
        std::process::exit(2);
    };
    let config = acp_bridge::Config { data_dir: data.join("acp-bridge").join(&name), password, agent, name, title, parent };
    std::process::exit(acp_bridge::run(config));
}
