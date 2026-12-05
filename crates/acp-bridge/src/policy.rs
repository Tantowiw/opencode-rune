//! What the delegate token may ask of an agent (`docs/acp-delegate-plan.md` §2: permission
//! requests always stay with the user). The token can make an agent run in a looser mode only up to
//! a ceiling the user sets in `<data folder>/acp-bridge/delegate-policy.json`, read on every
//! request so an edit applies at once:
//!
//! ```json
//! { "version": 1, "max_mode": { "devin": "accept edits", "omp": "default" }, "allow_modeless": { "pi": false } }
//! ```
//!
//! Without the file: Devin up to `accept edits` (so `accept edits`, `ask` and `plan`; never `auto` or
//! `bypass permissions`, which approve what they judge safe or everything), omp up to `default` (`default`
//! and `plan`). An agent with no ordered modes (Pi asks nothing before it writes or runs a shell)
//! is refused unless `allow_modeless` names it. The password (the app itself) is never limited.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The agents whose modes are ordered here, each from the most to the least restrictive (the app's
/// names for them: `config::permission_id` for Devin, the slug of the mode's name for the rest).
fn order(agent: &str) -> Option<&'static [&'static str]> {
    match agent {
        "devin" => Some(&["plan", "ask", "accept edits", "auto", "bypass permissions"]),
        "omp" => Some(&["plan", "default"]),
        _ => None,
    }
}

/// The ceiling without a policy file.
fn default_max(agent: &str) -> Option<&'static str> {
    match agent {
        "devin" => Some("accept edits"),
        "omp" => Some("default"),
        _ => None,
    }
}

pub struct Policy {
    file: PathBuf,
    max_mode: BTreeMap<String, String>,
    allow_modeless: BTreeMap<String, bool>,
}

impl Policy {
    /// Reads the policy at `dir`/delegate-policy.json (defaults when it is absent or unreadable: the
    /// safe side).
    pub fn load(dir: &Path) -> Policy {
        let file = dir.join("delegate-policy.json");
        let mut policy = Policy { file, max_mode: BTreeMap::new(), allow_modeless: BTreeMap::new() };
        let Ok(bytes) = std::fs::read(&policy.file) else { return policy };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            eprintln!("acp-bridge: {} is not valid JSON: the default delegation policy applies", policy.file.display());
            return policy;
        };
        if v["version"] != 1 {
            eprintln!("acp-bridge: {}: version {} is not supported: the default delegation policy applies", policy.file.display(), v["version"]);
            return policy;
        }
        for (agent, mode) in v["max_mode"].as_object().into_iter().flatten() {
            // A ceiling that names no mode of the agent is no ceiling: the default stays.
            if let (Some(mode), Some(modes)) = (mode.as_str(), order(agent)) && modes.contains(&mode) {
                policy.max_mode.insert(agent.clone(), mode.to_owned());
            }
        }
        for (agent, allowed) in v["allow_modeless"].as_object().into_iter().flatten() {
            policy.allow_modeless.insert(agent.clone(), allowed.as_bool() == Some(true));
        }
        policy
    }

    /// The modes `agent` may be delegated in, most restrictive first; `None` for an agent with no
    /// ordered modes.
    pub fn allowed_modes(&self, agent: &str) -> Option<Vec<&'static str>> {
        let modes = order(agent)?;
        let max = self.max_mode.get(agent).map(String::as_str).or_else(|| default_max(agent))?;
        let at = modes.iter().position(|m| *m == max)?;
        Some(modes[..=at].to_vec())
    }

    /// Whether an agent with no ordered modes may be delegated to at all.
    pub fn modeless_allowed(&self, agent: &str) -> bool {
        order(agent).is_none() && self.allow_modeless.get(agent).copied().unwrap_or(false)
    }

    /// What `/api/info` tells a delegate: the modes it may use and where to change that.
    pub fn describe(&self, agent: &str) -> Value {
        json!({ "allowed_modes": self.allowed_modes(agent), "modeless_allowed": self.modeless_allowed(agent), "policy_file": self.file })
    }

    /// `Ok` when the delegate token may use `mode` (the app's name for it; `None`: no mode is picked)
    /// with `agent`, else the refusal, which says which file to edit.
    pub fn check(&self, agent: &str, mode: Option<&str>) -> Result<(), String> {
        let edit = format!("Edit {} to change this.", self.file.display());
        match self.allowed_modes(agent) {
            Some(allowed) => match mode {
                Some(m) if !allowed.contains(&m) => Err(format!("The delegate token may not run {agent} in mode \"{m}\": its ceiling is \"{}\" (allowed: {}). {edit}", allowed.last().copied().unwrap_or(""), allowed.join(", "))),
                _ => Ok(()),
            },
            None if self.modeless_allowed(agent) => Ok(()),
            None => Err(format!("{agent} has no permission modes (it never asks before it writes or runs a command), so the delegate token may not use it. {edit} (\"allow_modeless\": {{\"{agent}\": true}})")),
        }
    }
}
