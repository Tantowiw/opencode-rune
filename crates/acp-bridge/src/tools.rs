//! Agent tool calls as OpenCode tool parts (`docs/acp-contract.md` §9.3, corrected by review):
//! the tool's name and input from ACP's `tool_call` / `tool_call_update`, and each call's state
//! machine (state machine 6).
//!
//! Devin's diffs carry whole files (`oldText`/`newText`), its `rawInput` the edit's snippet
//! (`old_string`/`new_string`); its own tool name is in `_meta["cognition.ai/inferenceToolName"]`
//! (contract K8). An edit becomes `edit {path, oldString, newString}` with the whole texts when
//! both are at most [`PART_LIMIT`] (the app diffs them itself, `crates/session-view/src/tools/
//! files.rs:135-156`), else the snippet when that fits, else `{path}`; a new file `write {path,
//! content}` with the same limit; several diffs several parts. No unified diff is made here.
//!
//! omp (`docs/acp-contract.md` "§ omp") names its tool in the call's `name` (`read`, `edit`,
//! `write`, `bash`, …), sends an edit's diff (whole texts) only with its completion (its
//! `rawInput` is its own line-anchored edit script, never shown), and a command's exit code in
//! `rawOutput.details.exitCode`, failing the call when it isn't 0.
//!
//! Each assistant message spends at most [`MESSAGE_BUDGET`] on tool inputs; past it, parts carry
//! only what names them (path, command, URL, pattern).

use serde_json::{Map, Value, json};

/// Largest text (a whole file, a written file's content, any input) a part carries.
pub const PART_LIMIT: usize = 256 * 1024;
/// Tool input bytes one assistant message may carry.
pub const MESSAGE_BUDGET: usize = 4 * 1024 * 1024;
/// Largest tool output kept.
const OUTPUT_LIMIT: usize = 256 * 1024;
/// What a finished call keeps of its output once the message's budget can't hold all of it.
const OUTPUT_TAIL: usize = 4 * 1024;
/// Longest naming string a slimmed part keeps.
const NAME_LIMIT: usize = 1024;

/// A call's life (state machine 6). Each state carries what is known in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Pending,
    /// Running; `exit` once its command reported one.
    Running { exit: Option<i64> },
    Completed { exit: Option<i64> },
    /// `rejected`: the user refused it in the permission dock.
    Failed { rejected: bool },
    Cancelled,
}

#[derive(Clone, Copy, Debug)]
pub enum ToolEvent {
    /// The agent runs it (`in_progress`).
    Run,
    /// Its command exited with this code (`_meta.terminal_exit`).
    Exited(i64),
    Complete,
    Fail { rejected: bool },
    /// The turn ended, or was stopped, with the call still open.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolEffect {
    /// `session.tool.called`: it runs.
    Called,
    Succeeded,
    Failed,
    Cancelled,
}

pub fn step(state: &mut ToolState, event: ToolEvent) -> Vec<ToolEffect> {
    let called = |s: ToolState| if s == ToolState::Pending { vec![ToolEffect::Called] } else { Vec::new() };
    let exit_of = |s: ToolState| if let ToolState::Running { exit } = s { exit } else { None };
    let (next, effects) = match (*state, event) {
        (ToolState::Pending, ToolEvent::Run) => (ToolState::Running { exit: None }, vec![ToolEffect::Called]),
        (s @ (ToolState::Pending | ToolState::Running { .. }), ToolEvent::Exited(code)) => (ToolState::Running { exit: Some(code) }, called(s)),
        (s @ (ToolState::Pending | ToolState::Running { .. }), ToolEvent::Complete) => (ToolState::Completed { exit: exit_of(s) }, [called(s), vec![ToolEffect::Succeeded]].concat()),
        (s @ (ToolState::Pending | ToolState::Running { .. }), ToolEvent::Fail { rejected }) => (ToolState::Failed { rejected }, [called(s), vec![ToolEffect::Failed]].concat()),
        (s @ (ToolState::Pending | ToolState::Running { .. }), ToolEvent::Cancel) => (ToolState::Cancelled, [called(s), vec![ToolEffect::Cancelled]].concat()),
        (s, _) => (s, Vec::new()),
    };
    *state = next;
    effects
}

impl ToolState {
    pub fn terminal(self) -> bool {
        matches!(self, ToolState::Completed { .. } | ToolState::Failed { .. } | ToolState::Cancelled)
    }

    /// The effects that bring a new part to this state (a part that appears after the call ended).
    pub fn catch_up(self) -> Vec<ToolEffect> {
        match self {
            ToolState::Pending => Vec::new(),
            ToolState::Running { .. } => vec![ToolEffect::Called],
            ToolState::Completed { .. } => vec![ToolEffect::Called, ToolEffect::Succeeded],
            ToolState::Failed { .. } => vec![ToolEffect::Called, ToolEffect::Failed],
            ToolState::Cancelled => vec![ToolEffect::Called, ToolEffect::Cancelled],
        }
    }
}

/// One part of a call in the transcript: its `input` as stored (fitted), a digest of the input
/// it was fitted from (so an unchanged input isn't fitted and said again), and what it cost the
/// message's budget (given back when the input changes).
#[derive(Debug)]
pub struct Part {
    pub id: String,
    pub name: String,
    pub input: Value,
    pub source: u64,
    pub cost: usize,
}

/// One agent tool call: what the agent said about it so far, and its parts in the transcript.
#[derive(Debug)]
pub struct Tool {
    /// The agent's `toolCallId`.
    pub acp: String,
    /// The first part's id (`call_…`); more parts are `<call>_2`, `<call>_3`, …
    pub call: String,
    /// What the agent sent about it, merged (title, kind, rawInput, locations, diffs, tool, preview).
    pub raw: Value,
    /// Parts already in the transcript.
    pub parts: Vec<Part>,
    pub output: String,
    /// A digest of the output last reported as progress (not a copy: output runs to 256 KB).
    pub shown: u64,
    pub state: ToolState,
}

impl Tool {
    pub fn new(acp: &str, call: String) -> Tool {
        Tool { acp: acp.to_owned(), call, raw: json!({}), parts: Vec::new(), output: String::new(), shown: 0, state: ToolState::Pending }
    }

    /// Takes in a `tool_call` or `tool_call_update`; the state events it carries.
    pub fn merge(&mut self, update: &Value) -> Vec<ToolEvent> {
        for key in ["title", "kind", "rawInput", "locations"] {
            if !update[key].is_null() {
                self.raw[key] = update[key].clone();
            }
        }
        // Devin names its tool in `_meta`, omp in `name`; pi in a one-word title (`read`, `write`),
        // except a command's, whose title is the command.
        let titled = update["title"].as_str().filter(|t| self.raw["kind"] != "execute" && !t.is_empty() && t.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
        if let Some(name) = update["_meta"]["cognition.ai/inferenceToolName"].as_str().or_else(|| update["name"].as_str()).or(titled.filter(|_| self.raw["tool"].is_null())) {
            self.raw["tool"] = name.into();
        }
        if let Some(content) = update["content"].as_array() {
            // Diffs only matter while the call can still change; a finished one keeps its parts.
            if !self.state.terminal() && content.iter().any(|c| c["type"] == "diff") {
                self.raw["diffs"] = content.iter().filter(|c| c["type"] == "diff").cloned().collect::<Vec<_>>().into();
            }
            if let Some(text) = content.iter().rev().find_map(|c| c["content"]["text"].as_str().filter(|t| !t.trim().is_empty())) {
                self.output = clip(text, OUTPUT_LIMIT).to_owned();
            }
            if let Some(command) = content.iter().find_map(|c| c["content"]["resource"]["text"].as_str().filter(|_| c["content"]["resource"]["mimeType"] == "text/x-shellscript")) {
                self.raw["preview"] = clip(command, NAME_LIMIT).into();
            }
        }
        // pi streams a command's output as pieces in `_meta.terminal_output.data` (its content only
        // names the terminal): kept whole up to the last [`OUTPUT_LIMIT`] bytes.
        if let Some(content) = update["content"].as_array()
            && content.iter().any(|c| c["type"] == "terminal")
        {
            self.raw["terminal"] = true.into();
        }
        if let Some(data) = update["_meta"]["terminal_output"]["data"].as_str().filter(|_| self.raw["terminal"] == true) {
            self.output.push_str(data);
            if self.output.len() > OUTPUT_LIMIT {
                let mut start = self.output.len() - OUTPUT_LIMIT;
                while !self.output.is_char_boundary(start) {
                    start += 1;
                }
                self.output.drain(..start);
            }
        }
        let mut events = Vec::new();
        let exit = update["_meta"]["terminal_exit"]["exit_code"].as_i64().or_else(|| update["rawOutput"]["details"]["exitCode"].as_i64());
        if let Some(code) = exit {
            events.push(ToolEvent::Exited(code));
        }
        match update["status"].as_str() {
            Some("in_progress") => events.push(ToolEvent::Run),
            Some("completed") => events.push(ToolEvent::Complete),
            // A command that ran to its exit is done whatever its code (omp fails it when it isn't
            // 0): OpenCode's shell part shows it completed, with the code in its metadata.
            Some("failed") if exit.is_some() && self.raw["kind"] == "execute" => events.push(ToolEvent::Complete),
            Some("failed") => events.push(ToolEvent::Fail { rejected: update["_meta"]["cognition.ai/rejected"] == true }),
            _ => {}
        }
        events
    }

    /// Charges the finished call's output to the message's `budget`: once per part that shows it
    /// (a shell part carries it twice, as its content and its `metadata.output`). What the budget
    /// can't hold is cut to its last [`OUTPUT_TAIL`] bytes (a command's end says the most).
    pub fn spend_output(&mut self, budget: &mut usize) {
        let copies = self.parts.len().max(1) + self.parts.iter().filter(|p| p.name == "shell").count();
        let cost = self.output.len() * copies;
        if cost <= *budget {
            *budget -= cost;
            return;
        }
        let mut start = self.output.len().saturating_sub(OUTPUT_TAIL);
        while !self.output.is_char_boundary(start) {
            start += 1;
        }
        self.output = format!("…{}", &self.output[start..]);
        *budget = budget.saturating_sub(self.output.len() * copies);
    }

    /// A digest of the output, to tell new progress from the same again.
    pub fn output_digest(&self) -> u64 {
        self.output.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
    }

    /// Frees what a finished call no longer needs (whole files).
    pub fn settle(&mut self) {
        if self.state.terminal() {
            self.raw["diffs"] = Value::Null;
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
        let fits = |s: &str| s.len() <= PART_LIMIT;
        // Devin's snippet, or pi's one edit (`edits: [{oldText, newText}]`).
        let one = input["edits"].as_array().filter(|e| e.len() == 1).map(|e| &e[0]);
        let snippet = || {
            input["old_string"].as_str().zip(input["new_string"].as_str()).or_else(|| one.and_then(|e| e["oldText"].as_str().zip(e["newText"].as_str()))).filter(|(o, n)| fits(o) && fits(n))
        };
        let diffs = raw["diffs"].as_array().map(Vec::as_slice).unwrap_or_default();
        if !diffs.is_empty() && (kind == "edit" || matches!(tool, "edit" | "write" | "multi_edit")) {
            let single = diffs.len() == 1;
            return diffs
                .iter()
                .map(|d| {
                    let file = rel(d["path"].as_str().unwrap_or(""));
                    match d["oldText"].as_str() {
                        Some(old) => {
                            let new = d["newText"].as_str().unwrap_or("");
                            let texts = if fits(old) && fits(new) { Some((old, new)) } else { snippet().filter(|_| single) };
                            let input = texts.map_or_else(|| json!({ "path": file }), |(o, n)| json!({ "path": file, "oldString": o, "newString": n }));
                            ("edit".to_owned(), input)
                        }
                        None => {
                            let content = if single { input["content"].as_str() } else { None }.or_else(|| d["newText"].as_str()).filter(|c| fits(c));
                            ("write".to_owned(), content.map_or_else(|| json!({ "path": file }), |c| json!({ "path": file, "content": c })))
                        }
                    }
                })
                .collect();
        }
        let part = match (tool, kind) {
            ("write", _) => ("write", input["content"].as_str().filter(|c| fits(c)).map_or_else(|| json!({ "path": path() }), |c| json!({ "path": path(), "content": c }))),
            ("edit" | "multi_edit", _) | (_, "edit") => ("edit", snippet().map_or_else(|| json!({ "path": path() }), |(o, n)| json!({ "path": path(), "oldString": o, "newString": n }))),
            ("read", _) | (_, "read") => ("read", json!({ "path": path() })),
            ("exec", _) | (_, "execute") => {
                // pi sends no input for a command: its title is the command.
                let command = input["command"].as_str().or_else(|| raw["preview"].as_str()).or_else(|| input.is_null().then(|| raw["title"].as_str()).flatten()).unwrap_or("");
                ("shell", json!({ "command": clip(command, PART_LIMIT), "description": raw["title"] }))
            }
            ("grep" | "glob" | "search", _) | (_, "search") => ("grep", json!({ "pattern": input["pattern"].as_str().or_else(|| input["query"].as_str()).unwrap_or(""), "path": input["path"].as_str().map(rel) })),
            ("fetch" | "web_fetch", _) | (_, "fetch") => ("webfetch", json!({ "url": input["url"] })),
            ("todo_write", _) => ("todowrite", json!({ "todos": input["todos"] })),
            // Devin's `skill` (shapes from its own history): `{skill}` or `{command:"invoke", skill}`
            // loads one, shown as OpenCode's skill ("Loaded megaplan skill", the name read from
            // `input.name`, `crates/session-view/src/tools/lists.rs:253`); `{command:"search",
            // keywords, path?}` looks for skills, shown as a search; anything else (`list`) as a call.
            ("skill", _) => match (input["command"].as_str(), input["skill"].as_str()) {
                (None | Some("invoke"), Some(name)) => ("skill", json!({ "name": name })),
                (Some("search"), _) => {
                    let words = input["keywords"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
                    ("grep", json!({ "pattern": clip(&words, NAME_LIMIT), "path": input["path"].as_str().filter(|p| *p != ".").map(rel) }))
                }
                // Until its input arrives it is a skill still loading ("Skill").
                (None, None) => ("skill", json!({})),
                _ => ("skills", input.clone()),
            },
            ("find_file_by_name", _) => ("glob", json!({ "pattern": input["pattern"], "path": input["path"].as_str().map(rel) })),
            ("web_search", _) => ("websearch", json!({ "query": input["query"] })),
            ("code_search", _) => ("grep", json!({ "pattern": clip(input["search_term"].as_str().unwrap_or(""), NAME_LIMIT), "path": input["search_folder_absolute_uri"].as_str().map(rel) })),
            ("view_image", _) => ("read", json!({ "path": path() })),
            // An MCP server's tool, named as OpenCode names one (`<server>_<tool>`).
            ("mcp_call_tool", _) if input["server_name"].is_string() && input["tool_name"].is_string() => {
                let name = format!("{}_{}", input["server_name"].as_str().unwrap_or(""), input["tool_name"].as_str().unwrap_or(""));
                let args = if input["arguments"].is_object() { input["arguments"].clone() } else { json!({}) };
                return vec![(name, args)];
            }
            (other, _) => return vec![(other.to_owned(), if input.is_null() { json!({}) } else { input.clone() })],
        };
        vec![(part.0.to_owned(), part.1)]
    }

    /// The `n`-th part's id.
    pub fn part_id(&self, n: usize) -> String {
        if n == 0 { self.call.clone() } else { format!("{}_{}", self.call, n + 1) }
    }

    /// A shell call's metadata (`crates/session-view/src/tools/mod.rs:191,281`); others carry none.
    pub fn metadata(&self, name: &str) -> Value {
        match (name, self.state) {
            ("shell", ToolState::Completed { exit: Some(exit) }) => json!({ "output": self.output, "status": "exited", "exit": exit }),
            ("shell", _) => json!({ "output": self.output }),
            _ => json!({}),
        }
    }

    /// The failure the app shows.
    pub fn error(&self) -> Value {
        match self.state {
            ToolState::Cancelled => json!({ "type": "aborted", "message": "Step interrupted" }),
            ToolState::Failed { rejected } => {
                let message = if self.output.is_empty() { "The tool failed".to_owned() } else { self.output.clone() };
                json!({ "type": if rejected { "aborted" } else { "error" }, "message": message })
            }
            _ => Value::Null,
        }
    }

    /// The part status OpenCode's page uses.
    pub fn status(&self) -> &'static str {
        match self.state {
            ToolState::Pending => "pending",
            ToolState::Running { .. } => "running",
            ToolState::Completed { .. } => "completed",
            ToolState::Failed { .. } | ToolState::Cancelled => "error",
        }
    }
}

/// `input` within what the message has left (`budget`, spent as it is used) and what it cost:
/// whole when it fits, else only the strings that name it, clipped. The budget counts the JSON
/// as sent; the per-part cap counts the texts themselves, so escaping (quotes, newlines) can't
/// push an edit whose two texts are each within [`PART_LIMIT`] over it.
pub fn fit(input: Value, budget: &mut usize) -> (Value, usize) {
    let size = input.to_string().len();
    if size <= *budget && text_len(&input) <= 2 * PART_LIMIT + 4096 {
        *budget -= size;
        return (input, size);
    }
    let mut slim = Map::new();
    for key in ["path", "command", "url", "pattern", "description"] {
        if let Some(s) = input[key].as_str() {
            slim.insert(key.to_owned(), clip(s, NAME_LIMIT).into());
        }
    }
    let slim = Value::Object(slim);
    let cost = slim.to_string().len();
    *budget = budget.saturating_sub(cost);
    (slim, cost)
}

/// The bytes of a value's strings and keys, unescaped.
fn text_len(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(text_len).sum(),
        Value::Object(o) => o.iter().map(|(k, v)| k.len() + text_len(v)).sum(),
        other => other.to_string().len(),
    }
}

/// A digest of `v` (FNV-1a over its JSON), to tell a changed input from the same one again.
pub fn digest(v: &Value) -> u64 {
    v.to_string().bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// `s` cut to at most `limit` bytes on a character boundary.
pub fn clip(s: &str, limit: usize) -> &str {
    if s.len() <= limit {
        return s;
    }
    let mut end = limit;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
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
