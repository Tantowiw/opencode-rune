//! Delegations (`docs/acp-delegate-plan.md` §2, §3b, §5): sessions an orchestrator started through
//! the delegate token (`crate::endpoint`), by way of `crates/acp-mcp`.
//!
//! `POST /acp/delegate/mark {sid, title, record}` makes a session a delegation: its title shows
//! [`crate::session::DELEGATED`] first and keeps it through the agent's renames, and the delegate
//! token may then read, prompt, interrupt and re-pick it, and hear its events. `record` is the
//! orchestrator's own notes (where the work started, which prompt is the task's, its worktree), kept
//! in the session map so a restarted orchestrator finds them (`GET /acp/delegate/:sid`).
//!
//! Never the user's own sessions: the token can mark only a session it made itself (`Meta::delegable`,
//! set at create) that has no conversation yet, and it can touch no other session at all. What it
//! picks for a session is held to the user's ceiling (`policy`), also when it prompts.
//!
//! A delegation made in a git worktree (`record.worktree = {path, parent, branch}`) is a *sandbox* of
//! its parent project, as OpenCode's own worktrees are (`crates/opencode-kit/src/project.rs`): the
//! project list gives the parent `sandboxes`, `GET /api/worktree` lists them, and the session's
//! project is the parent's, so the app groups them.

use std::path::Path;

use serde_json::{Value, json};

use crate::bridge::Bridge;
use crate::endpoint::Scope;
use crate::http::{Request, Response};
use crate::ids;
use crate::policy::Policy;

/// Longest title a mark sets, in characters.
const TITLE_LIMIT: usize = 120;
/// Largest record a mark keeps, serialized: a tree with many uncommitted files remembers a hash for
/// each of up to 200 of them.
const RECORD_LIMIT: usize = 64 * 1024;

impl Bridge {
    /// `POST /acp/delegate/mark`.
    pub fn mark(&mut self, body: &Value, scope: Scope) -> Response {
        let Some(sid) = body["sid"].as_str() else { return Response::error(400, "sid required") };
        let title: String = body["title"].as_str().unwrap_or("").trim().chars().take(TITLE_LIMIT).collect();
        if title.is_empty() {
            return Response::error(400, "title required");
        }
        let record = match &body["record"] {
            Value::Null => json!({}),
            record @ Value::Object(_) => record.clone(),
            _ => return Response::error(400, "record must be an object"),
        };
        if record.to_string().len() > RECORD_LIMIT {
            return Response::error(413, &format!("record is larger than {RECORD_LIMIT} bytes"));
        }
        let Some(s) = self.sessions.get(sid) else { return Response::error(404, "Session not found") };
        // A session with a conversation is the user's (or another's): marking it would hand it over. The
        // token marks only one it made: an empty session the user opened in the app is not its to take.
        if s.meta.delegated.is_none() && !s.never_prompted() {
            return Response::error(409, "Only a session with no conversation yet can be marked");
        }
        if scope == Scope::Delegate && s.meta.delegated.is_none() && !s.meta.delegable {
            return Response::error(403, "The delegate token marks only sessions it made itself");
        }
        let directory = s.meta.directory.clone();
        let worktree = match self.worktree_of(&record, &directory) {
            Ok(w) => w,
            Err(why) => return Response::error(400, &why),
        };
        if let Some(s) = self.sessions.get_mut(sid) {
            s.meta.delegated = Some(record);
        }
        if let Some((path, parent)) = worktree {
            self.adopt(sid, &path, &parent);
        }
        self.rename(sid, &title);
        self.save_map_now();
        match self.sessions.get(sid) {
            Some(s) => Response::ok(json!({ "data": s.info(&self.name, crate::config::known(&self.catalog)) })),
            None => Response::error(404, "Session not found"),
        }
    }

    /// `GET /acp/delegate`: every delegation, with its record (what a restarted orchestrator finds its
    /// work by, and what counts a role's running delegations).
    pub fn delegations(&self) -> Response {
        let list: Vec<Value> = self.sessions.values().filter_map(|s| Some(json!({ "session_id": s.id, "title": s.meta.title, "record": s.meta.delegated.as_ref()? }))).collect();
        Response::ok(json!({ "data": list }))
    }

    /// `GET /acp/delegate/:sid`: the record the mark kept.
    pub fn delegation(&self, sid: &str) -> Response {
        match self.sessions.get(sid).and_then(|s| s.meta.delegated.as_ref()) {
            Some(record) => Response::ok(json!({ "data": record })),
            None => Response::error(404, "Not a delegation"),
        }
    }

    /// The refusal for a delegate-token request that reaches a session nobody marked, or asks the agent
    /// for more than the user's ceiling allows.
    pub fn delegate_refusal(&self, req: &Request, segs: &[&str]) -> Option<Response> {
        if req.scope != Scope::Delegate {
            return None;
        }
        let (sid, prompts) = match (req.method.as_str(), segs) {
            ("POST", ["api", "session", sid, "prompt"]) => (*sid, true),
            ("POST", ["api", "session", sid, "interrupt" | "model" | "agent"]) => (*sid, false),
            ("GET", ["api", "session", sid] | ["api", "session", sid, "message" | "permission" | "inbox" | "diff"] | ["acp", "delegate", sid]) if *sid != "active" => (*sid, false),
            _ => return None,
        };
        // An unknown session answers as it always does (404).
        let s = self.sessions.get(sid)?;
        if s.meta.delegated.is_none() {
            return Some(Response::error(403, "The delegate token reaches only sessions marked as delegations"));
        }
        if prompts {
            // The mode it will run in, whoever set it (the user may have raised it in the app).
            let (shown, _) = s.config.shown(&self.name, crate::config::known(&self.catalog));
            let mode = crate::config::known(&self.catalog).filter(|c| !c.modes.is_empty()).map(|_| shown);
            if let Err(why) = Policy::load(&self.policy_dir).check(&self.name, mode.as_deref()) {
                return Some(Response::error(403, &why));
            }
        }
        None
    }

    /// The refusal for a delegate-token pick (`body.agent` is a mode, `body.model` a model) above the
    /// ceiling, on a session being made or re-picked.
    pub fn delegate_picks_refusal(&self, scope: Scope, body: &Value) -> Option<Response> {
        if scope != Scope::Delegate {
            return None;
        }
        let given = body["agent"].as_str();
        let mode = given.map(|g| crate::config::known(&self.catalog).and_then(|c| c.mode_of(g).map(|raw| c.agent_id(raw))).unwrap_or_else(|| mode_name(g)));
        Policy::load(&self.policy_dir).check(&self.name, mode.as_deref()).err().map(|why| Response::error(403, &why))
    }

    // ---- Worktrees as sandboxes -----------------------------------------------------------------

    /// `(worktree, parent)` of a record, canonical, when it names a worktree that is this session's
    /// own folder and a parent that is a folder.
    fn worktree_of(&mut self, record: &Value, directory: &str) -> Result<Option<(String, String)>, String> {
        let Some(w) = record["worktree"].as_object() else { return Ok(None) };
        let (Some(path), Some(parent)) = (w.get("path").and_then(Value::as_str), w.get("parent").and_then(Value::as_str)) else {
            return Err("record.worktree needs path and parent".to_owned());
        };
        if !Path::new(parent).is_absolute() || !Path::new(parent).is_dir() {
            return Err(format!("record.worktree.parent is not a folder: {parent}"));
        }
        let (path, parent) = (self.canonical(path), self.canonical(parent));
        if path != self.canonical(directory) {
            return Err("record.worktree.path is not the session's folder".to_owned());
        }
        Ok(Some((path, parent)))
    }

    /// Makes `path` a sandbox of `parent`'s project and `sid` one of that project's sessions.
    fn adopt(&mut self, sid: &str, path: &str, parent: &str) {
        self.sandboxes.insert(path.to_owned(), parent.to_owned());
        // The worktree's own project row (made when the session was) goes: the parent lists it.
        self.projects.remove(path);
        self.add_project(parent);
        if let Some(s) = self.sessions.get_mut(sid) {
            s.meta.project = ids::project_id(parent);
        }
    }

    /// After the map is read: every delegation's worktree is a sandbox again.
    pub fn restore_sandboxes(&mut self) {
        let found: Vec<(String, String, String)> = self
            .sessions
            .values()
            .filter_map(|s| {
                let w = s.meta.delegated.as_ref()?["worktree"].as_object()?;
                Some((s.id.clone(), w.get("path")?.as_str()?.to_owned(), w.get("parent")?.as_str()?.to_owned()))
            })
            .collect();
        for (sid, path, parent) in found {
            let (path, parent) = (self.canonical(&path), self.canonical(&parent));
            self.adopt(&sid, &path, &parent);
        }
    }

    /// The project directory a folder belongs to: its parent when it is a delegation's worktree.
    pub fn owner_of(&mut self, directory: &str) -> String {
        let canonical = self.canonical(directory);
        self.sandboxes.get(&canonical).cloned().unwrap_or(canonical)
    }

    /// The worktrees of project `id` (`GET /api/worktree?projectID=`), as plain directories: with no
    /// `strategy`, so Settings does not offer to remove ones the bridge did not make through the app.
    pub fn worktrees(&self, id: Option<&str>) -> Response {
        // Only folders that still exist: a worktree removed since (a review's, once it is over) is no sandbox.
        let list: Vec<Value> = self.sandboxes.iter().filter(|(path, parent)| id.is_some_and(|i| ids::project_id(parent) == i) && Path::new(path.as_str()).is_dir()).map(|(path, _)| json!({ "directory": path })).collect();
        Response::ok(Value::Array(list))
    }

    /// The sandboxes of `parent`, for its project entry.
    pub fn sandboxes_of(&self, parent: &str) -> Vec<&str> {
        self.sandboxes.iter().filter(|(path, p)| p.as_str() == parent && Path::new(path.as_str()).is_dir()).map(|(path, _)| path.as_str()).collect()
    }
}

/// A mode as the app names it, from a raw id (`accept-edits`, `smart`, `bypass`, an earlier `code`).
fn mode_name(given: &str) -> String {
    let lower = given.trim().to_lowercase().replace('-', " ");
    match lower.as_str() {
        "smart" => "auto".to_owned(),
        "bypass" => "bypass permissions".to_owned(),
        "code" => "accept edits".to_owned(),
        _ => lower,
    }
}
