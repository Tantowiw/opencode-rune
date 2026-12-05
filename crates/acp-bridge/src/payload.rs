//! Fixed answers: the server, its one agent, model and provider, projects and locations, shaped
//! as recorded from OpenCode 2.3.2 (`docs/acp-contract.md` §3.2).

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::ids;

/// Devin's context window, from its `usage_update.size` (`docs/acp-contract.md` §8.2).
pub const CONTEXT: u64 = 262_144;

impl Bridge {
    /// `GET /api/info`. `version` is the OpenCode API version the bridge mirrors (2.3.2); the app
    /// only needs a string (`crates/opencode-kit/src/servers/probe.rs:90-100`).
    pub fn info(&self) -> Value {
        json!({
            "version": "2.3.2",
            "pid": std::process::id(),
            "urls": [],
            "paths": {},
            // Session terminals (`term`), as the official server says it has them.
            "capabilities": { "persistentPty": true },
            // `one_session`: opening a session here stops the other sessions' turns (`single`), which
            // a delegation must know before it opens one.
            "acp": { "agent": self.name, "bridge": env!("CARGO_PKG_VERSION"), "one_session": self.one_session, "delegate_api": crate::endpoint::DELEGATE_API, "delegate": crate::policy::Policy::load(&self.policy_dir).describe(&self.name) },
        })
    }

    fn located(&self, dir: Option<&str>, data: Value) -> Value {
        json!({ "location": { "directory": dir.unwrap_or(&self.cwd) }, "data": data })
    }

    pub fn providers(&self, dir: Option<&str>) -> Value {
        self.located(dir, json!([{ "id": self.name, "integrationID": self.name, "name": self.title, "activation": "enabled", "package": "acp", "settings": {} }]))
    }

    /// `GET /api/project`: a bare array, one entry per canonical folder (B2).
    pub fn project_list(&self) -> Value {
        let mut active: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
        for s in self.sessions.values() {
            let at = active.entry(s.meta.project.as_str()).or_insert(0);
            *at = (*at).max(s.meta.updated);
        }
        let list: Vec<Value> = self
            .projects
            .iter()
            .filter(|(dir, _)| !self.sandboxes.contains_key(dir.as_str()))
            .map(|(dir, project)| {
                let id = ids::project_id(dir);
                let last = active.get(id.as_str()).copied().unwrap_or(project.added).max(project.added);
                let mut p = json!({ "id": id, "canonical": dir, "time": { "created": project.added, "updated": last, "active": last }, "sandboxes": self.sandboxes_of(dir) });
                if project.git {
                    p["vcs"] = "git".into();
                }
                p
            })
            .collect();
        Value::Array(list)
    }

    /// `GET /api/location`: the directory as asked, its project by real path (B2).
    /// Only a location the app names becomes a project; the bridge's own folder (no query) doesn't.
    pub fn location(&mut self, asked: Option<&str>) -> Value {
        let dir = asked.map_or_else(|| self.cwd.clone(), str::to_owned);
        // A delegation's worktree is in its parent's project (as OpenCode's own worktrees are).
        let real = self.owner_of(&dir);
        if asked.is_some() && self.add_project(&dir) {
            self.save_map();
        }
        let mut project = json!({ "id": ids::project_id(&real), "directory": real, "canonical": real });
        // Review asks `project.vcs` whether the folder has version control
        // (`crates/opencode-code-view/src/data/review.rs:458-466`).
        if self.projects.get(&real).is_some_and(|p| p.git) {
            project["vcs"] = "git".into();
        }
        json!({ "directory": dir, "project": project })
    }
}

