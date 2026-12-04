//! Fixed answers: the server, its one agent, model and provider, projects and locations, shaped
//! as recorded from OpenCode 2.3.2 (`docs/acp-contract.md` §3.2).

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::ids;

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
        let mut active: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
        for s in self.sessions.values() {
            let at = active.entry(s.meta.project.as_str()).or_insert(0);
            *at = (*at).max(s.meta.updated);
        }
        let list: Vec<Value> = self
            .projects
            .iter()
            .map(|(dir, project)| {
                let id = ids::project_id(dir);
                let last = active.get(id.as_str()).copied().unwrap_or(project.added).max(project.added);
                let mut p = json!({ "id": id, "canonical": dir, "time": { "created": project.added, "updated": last, "active": last }, "sandboxes": [] });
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
        let real = self.canonical(&dir);
        if asked.is_some() && self.add_project(&dir) {
            self.save_map();
        }
        json!({ "directory": dir, "project": { "id": ids::project_id(&real), "directory": real, "canonical": real } })
    }
}

/// Most entries one `GET /api/fs/list` answers with.
const FS_LIST_LIMIT: usize = 5000;

impl Bridge {
    /// `GET /api/fs/list[?location[directory]=…]&path=…`: one folder's entries, for the app's
    /// folder picker on a server it doesn't share a disk with (`features/projects/src/remote_picker/
    /// mod.rs:366-388`; contract §3). `path` is absolute, or relative to the location's folder;
    /// entries come back absolute (the picker resolves either, `crates/opencode-kit/src/servers/
    /// fs.rs:87`), folders ending in `/`. The bridge runs on the user's own machine, so this lists
    /// what the user's own file manager would; it is behind the bridge's password like the rest.
    pub fn fs_list(&self, location: Option<&str>, path: Option<&str>) -> crate::http::Response {
        let base = location.unwrap_or(&self.cwd).to_owned();
        // The picker sends `~` and `~/…` as typed (`Search folders or enter ~/path…`).
        let home = std::env::var_os("HOME").and_then(|h| h.into_string().ok()).unwrap_or_default();
        let path = path.map(|p| match p.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
            _ => p.to_owned(),
        });
        let target = match path.as_deref().filter(|p| !p.is_empty()) {
            Some(p) if std::path::Path::new(p).is_absolute() => std::path::PathBuf::from(p),
            Some(p) => std::path::Path::new(&base).join(p),
            None => std::path::PathBuf::from(&base),
        };
        let Ok(read) = std::fs::read_dir(&target) else { return crate::http::Response::error(404, "Not a folder") };
        let data: Vec<Value> = read
            .flatten()
            .take(FS_LIST_LIMIT)
            .filter_map(|entry| {
                let dir = entry.file_type().ok()?.is_dir();
                let mut path = entry.path().to_str()?.to_owned();
                if dir {
                    path.push('/');
                }
                Some(json!({ "path": path, "type": if dir { "directory" } else { "file" } }))
            })
            .collect();
        crate::http::Response::ok(json!({ "location": { "directory": base }, "data": data }))
    }
}
