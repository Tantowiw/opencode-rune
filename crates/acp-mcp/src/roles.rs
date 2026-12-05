//! Roles (`docs/acp-delegate-plan.md` §3a): the orchestrator names a role, the user decided once
//! which agent, model, effort and mode it means. `~/.config/opencode/agent-roles.json` (global);
//! `<repo>/.opencode/agent-roles.json` may only **restrict** (a stricter mode, fewer in parallel, a
//! role switched off): a cloned repository must not raise a role to Bypass or a costly model. This
//! server only reads the file, never writes it.
//!
//! ```json
//! { "version": 1, "roles": { "implementer": { "agent": "devin", "model": null, "mode": "accept edits",
//!     "worktree": "new", "max_runtime_minutes": 45, "max_parallel": 2 } }, "default_role": "implementer" }
//! ```

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Where a role came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Built in: no file exists yet.
    Default,
    Global,
}

#[derive(Clone, Debug)]
pub struct Role {
    pub name: String,
    pub source: Source,
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    /// `"current"` or `"new"`.
    pub worktree: String,
    pub max_runtime_minutes: Option<u64>,
    pub max_parallel: Option<u64>,
    pub enabled: bool,
    /// What a project file changed, for the `roles` tool.
    pub restricted: Vec<String>,
}

pub struct Roles {
    pub path: PathBuf,
    pub exists: bool,
    pub roles: Vec<Role>,
    pub default_role: Option<String>,
    /// Problems with the file itself (unreadable, wrong version).
    pub problems: Vec<String>,
}

/// The modes of an agent from most to least restrictive: what a project file may move a role down.
fn strictness(agent: &str) -> &'static [&'static str] {
    match agent {
        "devin" => &["plan", "ask", "accept edits", "auto", "bypass permissions"],
        "omp" => &["plan", "default"],
        _ => &[],
    }
}

/// The roles a user gets before writing a file (D6): an implementer on Devin's own model, a
/// reviewer on omp with Opus (omp needs a `/login`), an explorer that asks first.
fn built_in() -> Roles {
    let role = |name: &str, agent: &str, model: Option<&str>, mode: &str, worktree: &str, minutes: u64, parallel: Option<u64>| Role {
        name: name.to_owned(),
        source: Source::Default,
        agent: agent.to_owned(),
        model: model.map(str::to_owned),
        effort: None,
        mode: Some(mode.to_owned()),
        worktree: worktree.to_owned(),
        max_runtime_minutes: Some(minutes),
        max_parallel: parallel,
        enabled: true,
        restricted: Vec::new(),
    };
    Roles {
        path: PathBuf::new(),
        exists: false,
        roles: vec![
            role("implementer", "devin", None, "accept edits", "new", 45, Some(2)),
            role("reviewer", "omp", Some("anthropic/claude-opus-5-5"), "plan", "current", 15, None),
            role("explorer", "devin", None, "ask", "current", 20, None),
        ],
        default_role: Some("implementer".to_owned()),
        problems: Vec::new(),
    }
}

/// The default place of the global file.
pub fn default_path() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join(".config").join("opencode").join("agent-roles.json"))
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned).filter(|s| !s.is_empty())
}

/// Reads the global file, then restricts it by `directory`'s project file.
pub fn load(path: &Path, directory: Option<&str>) -> Roles {
    let mut roles = match std::fs::read(path) {
        Err(_) => Roles { path: path.to_owned(), ..built_in() },
        Ok(bytes) => parse(path, &bytes),
    };
    // The project files from the repository's top folder down to `directory` (a restriction anywhere on
    // the way applies; they only ever restrict, so the order does not matter).
    for dir in project_dirs(directory) {
        restrict(&mut roles, &dir.join(".opencode").join("agent-roles.json"));
    }
    roles
}

/// `directory` and the folders above it up to its repository's top folder (just `directory` outside git).
fn project_dirs(directory: Option<&str>) -> Vec<PathBuf> {
    let Some(directory) = directory else { return Vec::new() };
    let top = crate::git::top(directory).map(PathBuf::from);
    let mut out = vec![PathBuf::from(directory)];
    if let Some(top) = top {
        let mut cur = PathBuf::from(directory);
        while cur != top && cur.starts_with(&top) {
            let Some(parent) = cur.parent().map(Path::to_path_buf) else { break };
            out.push(parent.clone());
            cur = parent;
        }
    }
    out
}

impl Roles {
    /// Whether a role of `agent` is switched off here: the agent is not to be delegated to by name either.
    pub fn disabled(&self, agent: &str) -> Option<&Role> {
        self.roles.iter().find(|r| r.agent == agent && !r.enabled)
    }
}

fn parse(path: &Path, bytes: &[u8]) -> Roles {
    let mut out = Roles { path: path.to_owned(), exists: true, roles: Vec::new(), default_role: None, problems: Vec::new() };
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        out.problems.push("the file is not valid JSON".to_owned());
        return out;
    };
    if v["version"] != 1 {
        out.problems.push(format!("version {} is not supported (expected 1)", v["version"]));
        return out;
    }
    for (name, r) in v["roles"].as_object().into_iter().flatten() {
        let Some(agent) = text(&r["agent"]) else {
            out.problems.push(format!("role {name}: agent is required"));
            continue;
        };
        out.roles.push(Role {
            name: name.clone(),
            source: Source::Global,
            agent,
            model: text(&r["model"]),
            effort: text(&r["effort"]),
            mode: text(&r["mode"]),
            worktree: text(&r["worktree"]).unwrap_or_else(|| "current".to_owned()),
            max_runtime_minutes: r["max_runtime_minutes"].as_u64(),
            max_parallel: r["max_parallel"].as_u64(),
            enabled: true,
            restricted: Vec::new(),
        });
    }
    out.default_role = text(&v["default_role"]);
    out
}

/// A project file's changes, only the ones that restrict.
fn restrict(roles: &mut Roles, path: &Path) {
    let Ok(bytes) = std::fs::read(path) else { return };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        roles.problems.push(format!("{}: not valid JSON, ignored", path.display()));
        return;
    };
    for (name, change) in v["roles"].as_object().into_iter().flatten() {
        let Some(role) = roles.roles.iter_mut().find(|r| r.name == *name) else {
            roles.problems.push(format!("{}: role {name} is not a global role, ignored", path.display()));
            continue;
        };
        if change["enabled"] == false {
            role.enabled = false;
            role.restricted.push("switched off".to_owned());
        }
        if let Some(n) = change["max_parallel"].as_u64() {
            match role.max_parallel {
                Some(now) if n >= now => roles.problems.push(format!("{}: role {name}: max_parallel {n} does not lower {now}, ignored", path.display())),
                _ => {
                    role.max_parallel = Some(n);
                    role.restricted.push(format!("max_parallel {n}"));
                }
            }
        }
        if let Some(mode) = text(&change["mode"]) {
            let order = strictness(&role.agent);
            let rank = |m: &str| order.iter().position(|o| *o == m);
            // A role with no mode runs in the agent's default, which is not known here: it is no floor.
            let stricter = match (role.mode.as_deref().and_then(rank), rank(&mode)) {
                (Some(now), Some(new)) => new < now,
                _ => false,
            };
            if stricter {
                role.mode = Some(mode.clone());
                role.restricted.push(format!("mode {mode}"));
            } else {
                roles.problems.push(format!("{}: role {name}: mode {mode} is not stricter than the role's, ignored", path.display()));
            }
        }
    }
}

/// What a role is checked against: an agent's models (with their efforts) and modes.
pub struct Catalog {
    pub models: Vec<String>,
    pub efforts: Vec<String>,
    pub modes: Vec<String>,
    /// The modes the user's delegation policy lets the delegate token use (`None`: the agent has no
    /// ordered modes), whether an agent with none may be delegated to, and the file that says.
    pub allowed_modes: Option<Vec<String>>,
    pub modeless_allowed: bool,
    pub policy_file: String,
}

/// The problems of a role against the catalog of its agent (`None`: that agent is not running).
pub fn problems(role: &Role, catalog: Option<&Catalog>) -> Vec<String> {
    let mut out = Vec::new();
    if !role.worktree.eq("current") && !role.worktree.eq("new") {
        out.push(format!("worktree must be current or new, not {}", role.worktree));
    }
    let Some(c) = catalog else {
        out.push(format!("the {} bridge is not running: model, effort and mode could not be checked", role.agent));
        return out;
    };
    if let Some(model) = &role.model
        && resolve_model(c, &role.agent, model).is_none()
    {
        out.push(format!("model {model} is not one of {}'s models", role.agent));
    }
    if let Some(effort) = &role.effort
        && !c.efforts.contains(effort)
    {
        out.push(format!("effort {effort} is not among the levels the bridge lists now (those of the model it saw last): {}", c.efforts.join(", ")));
    }
    if let Some(mode) = &role.mode {
        match resolve_mode(c, mode) {
            None => out.push(format!("mode {mode} is not one of: {}", c.modes.join(", "))),
            Some(id) if c.allowed_modes.as_ref().is_some_and(|a| !a.contains(&id)) => {
                out.push(format!("mode {id} is above the delegation policy's ceiling (allowed: {}); edit {} to change it", c.allowed_modes.iter().flatten().cloned().collect::<Vec<_>>().join(", "), c.policy_file));
            }
            Some(_) => {}
        }
    }
    if c.allowed_modes.is_none() && !c.modeless_allowed {
        out.push(format!("{} has no permission modes, so the delegation policy refuses it; edit {} (allow_modeless) to change that", role.agent, c.policy_file));
    }
    out
}

/// The catalog's id for a model as written: the agent's raw id, the app's `<agent>/<id>`, with or
/// without Devin's `@fast`.
pub fn resolve_model(c: &Catalog, agent: &str, model: &str) -> Option<String> {
    let bare = model.strip_prefix(&format!("{agent}/")).unwrap_or(model);
    [model, bare].into_iter().find_map(|m| c.models.iter().find(|id| id.as_str() == m).cloned())
}

/// The catalog's id for a mode as written (any case, spaces or dashes).
pub fn resolve_mode(c: &Catalog, mode: &str) -> Option<String> {
    let slug = |s: &str| s.to_lowercase().split(|ch: char| !ch.is_alphanumeric()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    c.modes.iter().find(|m| slug(m) == slug(mode)).cloned()
}

impl Role {
    pub fn to_json(&self, problems: &[String]) -> Value {
        json!({
            "name": self.name,
            "source": match self.source { Source::Default => "built-in", Source::Global => "global" },
            "agent": self.agent, "model": self.model, "effort": self.effort, "mode": self.mode, "worktree": self.worktree,
            "max_runtime_minutes": self.max_runtime_minutes, "max_parallel": self.max_parallel,
            "enabled": self.enabled, "restricted_by_project": self.restricted, "valid": problems.is_empty(), "problems": problems,
        })
    }
}
