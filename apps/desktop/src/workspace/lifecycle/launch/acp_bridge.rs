//! `--acp-bridge [--name <id>] [--title <name>] [--one-session] [-- <agent command…>]`: this binary run as the ACP bridge process
//! (`crates/acp-bridge`, `docs/acp-plan.md`). A fork-only feature: the official app has no ACP.
//!
//! It runs from `run_native` before storage, the single-instance claim and any window, and exits
//! when the bridge ends. The agent command defaults to `devin acp`; `--title` is the agent's name
//! as the user reads it (`omp`, not the command's capitalised `Omp`); `--name` the agent's id (its
//! provider and agent id in the API, and its data folder), the command's name when absent (`pi`,
//! not the adapter `pi-acp`); `--one-session` an agent that keeps one session live at a time (pi
//! through pi-acp, `crates/acp-bridge/src/single.rs`). The bridge's files go under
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
    let split = args.iter().position(|a| a == "--");
    let agent: Vec<String> = match split {
        Some(i) if i + 1 < args.len() => args[i + 1..].to_vec(),
        _ => vec!["devin".into(), "acp".into()],
    };
    // The bridge's own flags come before `--`; everything after it is the agent's.
    let own = &args[..split.unwrap_or(args.len())];
    let flag = |flag: &str| own.iter().position(|a| a == flag).and_then(|i| own.get(i + 1)).filter(|v| !v.trim().is_empty() && !v.starts_with("--"));
    // An id goes into a path and the API: lowercase letters, digits and dashes only.
    let named = flag("--name").cloned();
    if named.as_ref().is_some_and(|n| !n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')) {
        eprintln!("acp-bridge: --name takes lowercase letters, digits and dashes");
        std::process::exit(2);
    }
    let name = named.unwrap_or_else(|| std::path::Path::new(&agent[0]).file_stem().and_then(|s| s.to_str()).unwrap_or("agent").to_ascii_lowercase());
    let one_session = own.iter().any(|a| a == "--one-session");
    let title = match flag("--title") {
        Some(title) => title.clone(),
        None => name.chars().next().map(|c| c.to_uppercase().chain(name.chars().skip(1)).collect()).unwrap_or_default(),
    };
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
    // A password on stdin means a parent holds stdin (the plugin): the bridge ends when it closes.
    let parent = if from_stdin.is_some() { acp_bridge::Parent::Stdin } else { acp_bridge::Parent::Detached };
    // The process boundary: the one place the bridge's secret is read from the environment.
    #[allow(clippy::disallowed_methods)]
    let password = from_stdin.or_else(|| std::env::var("OPENCODE_ACP_PASSWORD").ok().filter(|p| !p.is_empty()));
    let Some(password) = password else {
        eprintln!("acp-bridge: no password (write it as the first line of stdin, or set OPENCODE_ACP_PASSWORD)");
        std::process::exit(2);
    };
    let config = acp_bridge::Config { data_dir: data.join("acp-bridge").join(&name), password, agent, name, title, parent, one_session };
    std::process::exit(acp_bridge::run(config));
}
