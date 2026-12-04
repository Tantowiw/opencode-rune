//! Fixed answers: the server, its one agent, model and provider, projects and locations, shaped
//! as recorded from OpenCode 2.3.2 (`docs/acp-contract.md` §3.2).

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::ids;
use crate::session::canonical;

/// Devin's context window, from its `usage_update.size` (`docs/acp-contract.md` §8.2).
const CONTEXT: u64 = 262_144;

impl Bridge {
    /// `GET /api/info`. `version` is the OpenCode API version the bridge mirrors (2.3.2); the app
    /// only needs a string (`crates/opencode-kit/src/servers/probe.rs:90-100`).
    pub fn info(&self) -> Value {
        json!({
            "version": "2.3.2",
            "pid": std::process::id(),
            "urls": [],
            "paths": {},
            "capabilities": {},
            "acp": { "agent": self.name, "bridge": env!("CARGO_PKG_VERSION") },
        })
    }

    fn located(&self, dir: Option<&str>, data: Value) -> Value {
        json!({ "location": { "directory": dir.unwrap_or(&self.cwd) }, "data": data })
    }

    pub fn agents(&self, dir: Option<&str>) -> Value {
        self.located(
            dir,
            json!([{
                "id": self.name, "name": self.title,
                "description": format!("{} over the Agent Client Protocol", self.title),
                "mode": "primary", "hidden": false, "permissions": [],
                "request": { "settings": {}, "headers": {}, "body": {} },
            }]),
        )
    }

    pub fn models(&self, dir: Option<&str>) -> Value {
        self.located(
            dir,
            json!([{
                "id": self.name, "modelID": self.name, "providerID": self.name, "type": "chat", "name": self.title,
                "compatibility": {}, "package": "acp", "settings": {},
                "capabilities": { "tools": true, "input": ["text"], "output": ["text"], "temperature": false },
                "variants": [], "time": { "released": 0 },
                "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }],
                "status": "active", "enabled": true, "limit": { "context": CONTEXT, "output": 32_768 },
            }]),
        )
    }

    pub fn providers(&self, dir: Option<&str>) -> Value {
        self.located(dir, json!([{ "id": self.name, "integrationID": self.name, "name": self.title, "activation": "enabled", "package": "acp", "settings": {} }]))
    }

    /// `GET /api/project`: a bare array, one entry per canonical folder (B2).
    pub fn project_list(&self) -> Value {
        let mut active: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        for s in self.sessions.values() {
            let dir = canonical(&s.meta.directory);
            let at = active.entry(dir).or_insert(0);
            *at = (*at).max(s.meta.updated);
        }
        let list: Vec<Value> = self
            .projects
            .iter()
            .map(|(dir, added)| {
                let last = active.get(dir).copied().unwrap_or(*added).max(*added);
                let mut p = json!({ "id": ids::project_id(dir), "canonical": dir, "time": { "created": added, "updated": last, "active": last }, "sandboxes": [] });
                if std::path::Path::new(dir).join(".git").exists() {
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
        let real = canonical(&dir);
        if asked.is_some() && self.add_project(&dir) {
            self.save_map();
        }
        json!({ "directory": dir, "project": { "id": ids::project_id(&real), "directory": real, "canonical": real } })
    }
}
