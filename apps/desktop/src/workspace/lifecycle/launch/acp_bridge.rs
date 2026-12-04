//! `--acp-bridge [-- <agent command…>]`: this binary run as the ACP bridge process
//! (`crates/acp-bridge`, `docs/acp-plan.md`). A fork-only feature: the official app has no ACP.
//!
//! It runs from `run_native` before storage, the single-instance claim and any window, and exits
//! when the bridge ends. The agent command defaults to `devin acp`. The bridge's files go under
//! this app's data folder (`dirs::data()` + `acp-bridge/<agent>/`), computed here so the crate
//! never reaches up into the app. The password comes from `OPENCODE_ACP_PASSWORD` or, when that
//! is unset, the first line of stdin; never the command line, which any local process can read.

use std::io::BufRead;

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
    // The process boundary: the one place the bridge's secret is read from the environment.
    #[allow(clippy::disallowed_methods)]
    let from_env = std::env::var("OPENCODE_ACP_PASSWORD").ok().filter(|p| !p.is_empty());
    let password = from_env.or_else(|| {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok()?;
        Some(line.trim().to_owned()).filter(|p| !p.is_empty())
    });
    let Some(password) = password else {
        eprintln!("acp-bridge: no password (set OPENCODE_ACP_PASSWORD or write it as the first line of stdin)");
        std::process::exit(2);
    };
    let config = acp_bridge::Config { data_dir: data.join("acp-bridge").join(&name), password, agent, name, title };
    std::process::exit(acp_bridge::run(config));
}
