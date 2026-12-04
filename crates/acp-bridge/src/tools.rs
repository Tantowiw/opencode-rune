//! Agent tool calls as OpenCode tool parts (`docs/acp-contract.md` §9.3, corrected by review):
//! the tool's name and input from ACP's `tool_call` / `tool_call_update`, and each call's state
//! machine (state machine 6).
//!
//! Devin's diffs carry whole files (`oldText`/`newText`), its `rawInput` the edit's snippet
//! (`old_string`/`new_string`); its own tool name is in `_meta["cognition.ai/inferenceToolName"]`
//! (contract K8). An edit becomes `edit {path, oldString, newString}` with the whole texts when
//! both are at most [`WHOLE_LIMIT`] (the app diffs them itself, `crates/session-view/src/tools/
//! files.rs:135-156`), else the snippet; a new file `write {path, content}`; several diffs several
//! `edit`/`write` parts. No unified diff is made here.

use serde_json::{Value, json};

/// Largest whole file sent as an edit's texts.
const WHOLE_LIMIT: usize = 256 * 1024;

/// A call's life (state machine 6): `Pending → Running → Completed / Failed / Cancelled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

pub enum ToolEvent {
    /// The agent runs it (`in_progress`).
    Run,
    /// `completed`.
    Complete,
    /// `failed`; `rejected` when the user (or the bridge for them) refused it.
    Fail,
    /// The turn ended with the call still open.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolEffect {
    /// `session.tool.input.ended` + `session.tool.called`: it runs.
    Called,
    Succeeded,
    Failed,
    Cancelled,
}

pub fn step(state: &mut ToolState, event: ToolEvent) -> Vec<ToolEffect> {
    let open = matches!(state, ToolState::Pending | ToolState::Running);
    let called = |s: &ToolState| if *s == ToolState::Pending { vec![ToolEffect::Called] } else { Vec::new() };
    let (next, effects) = match (*state, event) {
        (ToolState::Pending, ToolEvent::Run) => (ToolState::Running, vec![ToolEffect::Called]),
        (s, ToolEvent::Complete) if open => (ToolState::Completed, [called(&s), vec![ToolEffect::Succeeded]].concat()),
        (s, ToolEvent::Fail) if open => (ToolState::Failed, [called(&s), vec![ToolEffect::Failed]].concat()),
        (s, ToolEvent::Cancel) if open => (ToolState::Cancelled, [called(&s), vec![ToolEffect::Cancelled]].concat()),
        (s, _) => (s, Vec::new()),
    };
    *state = next;
    effects
}

/// One agent tool call: what the agent said about it so far, and its parts in the transcript.
#[derive(Clone, Debug)]
pub struct Tool {
    /// The agent's `toolCallId`.
    pub acp: String,
    /// The first part's id (`call_…`); more parts are `<call>_2`, `<call>_3`, …
    pub call: String,
    /// Everything the agent sent about it, merged (title, kind, rawInput, content, locations, _meta).
    pub raw: Value,
    /// Parts already in the transcript: `(id, name, input)`.
    pub parts: Vec<(String, String, Value)>,
    pub output: String,
    /// The output last reported as progress.
    pub shown: String,
    pub exit: Option<i64>,
    pub rejected: bool,
    pub state: ToolState,
}

impl Tool {
    pub fn new(acp: &str, call: String) -> Tool {
        Tool { acp: acp.to_owned(), call, raw: json!({}), parts: Vec::new(), output: String::new(), shown: String::new(), exit: None, rejected: false, state: ToolState::Pending }
    }

    /// Takes in a `tool_call` or `tool_call_update`.
    pub fn merge(&mut self, update: &Value) {
        for key in ["title", "kind", "rawInput", "locations"] {
            if !update[key].is_null() {
                self.raw[key] = update[key].clone();
            }
        }
        if let Some(name) = update["_meta"]["cognition.ai/inferenceToolName"].as_str() {
            self.raw["tool"] = name.into();
        }
        if let Some(content) = update["content"].as_array() {
            if content.iter().any(|c| c["type"] == "diff") {
                self.raw["diffs"] = content.iter().filter(|c| c["type"] == "diff").cloned().collect::<Vec<_>>().into();
            }
            if let Some(text) = content.iter().rev().find_map(|c| c["content"]["text"].as_str().filter(|t| !t.trim().is_empty())) {
                self.output = text.to_owned();
            }
            if let Some(command) = content.iter().find_map(|c| c["content"]["resource"]["text"].as_str().filter(|_| c["content"]["resource"]["mimeType"] == "text/x-shellscript")) {
                self.raw["preview"] = command.into();
            }
        }
        if let Some(code) = update["_meta"]["terminal_exit"]["exit_code"].as_i64() {
            self.exit = Some(code);
        }
        if update["_meta"]["cognition.ai/rejected"] == true {
            self.rejected = true;
        }
    }

    /// The parts the call shows as now: `(name, input)`, paths relative to `dirs` when inside one.
    pub fn describe(&self, dirs: &[String]) -> Vec<(String, Value)> {
        let raw = &self.raw;
        let input = &raw["rawInput"];
        let tool = raw["tool"].as_str().or_else(|| raw["kind"].as_str()).unwrap_or("other");
        let kind = raw["kind"].as_str().unwrap_or("");
        let rel = |p: &str| relative(p, dirs);
        let path = || input["file_path"].as_str().or_else(|| input["path"].as_str()).or_else(|| raw["locations"][0]["path"].as_str()).map(rel).unwrap_or_default();
        let diffs = raw["diffs"].as_array().cloned().unwrap_or_default();
        if !diffs.is_empty() && (kind == "edit" || matches!(tool, "edit" | "write" | "multi_edit")) {
            let single = diffs.len() == 1;
            return diffs
                .iter()
                .map(|d| {
                    let file = rel(d["path"].as_str().unwrap_or(""));
                    match d["oldText"].as_str() {
                        Some(old) => {
                            let new = d["newText"].as_str().unwrap_or("");
                            let whole = old.len() <= WHOLE_LIMIT && new.len() <= WHOLE_LIMIT;
                            let (o, n) = match (whole, single, input["old_string"].as_str(), input["new_string"].as_str()) {
                                (false, true, Some(o), Some(n)) => (o, n),
                                _ => (old, new),
                            };
                            ("edit".to_owned(), json!({ "path": file, "oldString": o, "newString": n }))
                        }
                        None => {
                            let content = if single { input["content"].as_str() } else { None }.or_else(|| d["newText"].as_str()).unwrap_or("");
                            ("write".to_owned(), json!({ "path": file, "content": content }))
                        }
                    }
                })
                .collect();
        }
        let part = match (tool, kind) {
            ("write", _) => ("write", json!({ "path": path(), "content": input["content"] })),
            ("edit" | "multi_edit", _) | (_, "edit") => ("edit", json!({ "path": path(), "oldString": input["old_string"], "newString": input["new_string"] })),
            ("read", _) | (_, "read") => ("read", json!({ "path": path() })),
            ("exec", _) | (_, "execute") => {
                let command = input["command"].as_str().or_else(|| raw["preview"].as_str()).unwrap_or("");
                ("shell", json!({ "command": command, "description": raw["title"] }))
            }
            ("grep" | "glob" | "search", _) | (_, "search") => ("grep", json!({ "pattern": input["pattern"].as_str().or_else(|| input["query"].as_str()).unwrap_or(""), "path": input["path"] })),
            ("fetch" | "web_fetch", _) | (_, "fetch") => ("webfetch", json!({ "url": input["url"] })),
            ("todo_write", _) => ("todowrite", json!({ "todos": input["todos"] })),
            (other, _) => return vec![(other.to_owned(), if input.is_null() { json!({}) } else { input.clone() })],
        };
        vec![(part.0.to_owned(), part.1)]
    }

    /// The `n`-th part's id.
    pub fn part_id(&self, n: usize) -> String {
        if n == 0 { self.call.clone() } else { format!("{}_{}", self.call, n + 1) }
    }

    /// A finished shell call's metadata (`crates/session-view/src/tools/mod.rs:191,281`); others carry none.
    pub fn metadata(&self, name: &str, finished: bool) -> Value {
        match (name, self.exit) {
            ("shell", Some(exit)) if finished => json!({ "output": self.output, "status": "exited", "exit": exit }),
            ("shell", _) => json!({ "output": self.output }),
            _ => json!({}),
        }
    }

    /// The failure the app shows.
    pub fn error(&self, cancelled: bool) -> Value {
        if cancelled {
            return json!({ "type": "aborted", "message": "Step interrupted" });
        }
        let message = if self.output.is_empty() { "The tool failed".to_owned() } else { self.output.clone() };
        json!({ "type": if self.rejected { "aborted" } else { "error" }, "message": message })
    }
}

/// `path` relative to the first of `dirs` it is inside (Devin reports `/private/var/…` for a
/// folder the app names `/var/…`, so both spellings are tried).
pub fn relative(path: &str, dirs: &[String]) -> String {
    for dir in dirs.iter().filter(|d| !d.is_empty()) {
        let dir = dir.trim_end_matches('/');
        for base in [dir.to_owned(), format!("/private{dir}")] {
            if let Some(rest) = path.strip_prefix(&base).and_then(|r| r.strip_prefix('/')) {
                return rest.to_owned();
            }
        }
    }
    path.to_owned()
}

/// The ACP `plan` as OpenCode's `todowrite` input (`features/timeline-extras/src/todos.rs:93-110`).
pub fn todos(plan: &Value) -> Value {
    let todos: Vec<Value> = plan["entries"].as_array().into_iter().flatten().map(|e| json!({ "content": e["content"], "status": e["status"], "priority": e["priority"] })).collect();
    json!({ "todos": todos })
}
