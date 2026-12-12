//! Reading and rewriting the server's global config file for the Claude Agent folder switch.
//!
//! FORK-ONLY (not in the official app): the official OpenCode docs describe a second Claude account
//! as another login folder chosen through `providers["claude-agent"].settings.configDir`
//! (<https://opencode.ai/docs/claude-agent>, "Use a second Claude account"), but the server's
//! `PATCH /api/experimental/config` ignores `providers`, so the app edits the file directly. The
//! server hot-reloads its global config, so no restart is needed.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use opencode_kit::client::Server;
use serde::Serialize as _;
use serde_json::ser::{PrettyFormatter, Serializer};
use serde_json::{Map, Value};

pub(super) const PROVIDER_ID: &str = "claude-agent";
const PROVIDER: &str = PROVIDER_ID;

/// The folder `claude` logs in to when nothing says otherwise (`~/.claude`).
pub const DEFAULT_DIR: &str = "~/.claude";

/// How a folder is named in the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Label {
    /// The default folder: the active credential's label, so Rename keeps working.
    Credential,
    Text(String),
}

/// One `CLAUDE_CONFIG_DIR` the provider can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// As written in the config (`~/.claude-2`), or [`DEFAULT_DIR`] for the default folder.
    pub dir: String,
    pub label: Label,
    /// Listed from the app's own storage (`stored`), not (only) from the config.
    pub stored: bool,
    /// Made by Add account, so it owns the model entries Add account wrote for it: Remove from list
    /// and Rename reach those (a folder the config names by hand, or that was only renamed, isn't).
    pub added: bool,
}

/// The folders found in the config and which of them is active (a [`Folder::dir`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub folders: Vec<Folder>,
    pub active: String,
}

/// Why the switch isn't offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The server doesn't share this machine's files.
    NotLocal,
    /// The server reports no global config document.
    NoConfig,
    /// The file to edit isn't a `.json` file that `serde_json` parses (`.jsonc`, comments).
    NotPlainJson,
    /// The server or the file couldn't be read.
    Request,
}

/// What to write for `providers["claude-agent"].settings.configDir`.
#[derive(Clone, Copy, Debug)]
pub enum Choice<'a> {
    /// Remove the key: `claude` uses `~/.claude`.
    Default,
    Dir(&'a str),
}

/// `GET /api/config` as its entries (`{ type: "document" | "directory", path, info }`).
pub(super) fn entries(v: &Value) -> Option<&[Value]> {
    v["data"].as_array().or_else(|| v.as_array()).map(Vec::as_slice)
}

/// The global documents, in merge order: those before the first `directory` entry
/// (`configured_shell` in `features/terminal-surface/src/calls.rs` has the same convention).
pub(super) fn globals(entries: &[Value]) -> Vec<&Value> {
    let end = entries.iter().position(|e| e["type"] == "directory").unwrap_or(entries.len());
    entries[..end].iter().filter(|e| e["type"] == "document").collect()
}

pub(super) fn provider(doc: &Value) -> &Value {
    &doc["info"]["providers"][PROVIDER]
}

/// The document to edit: the last one that sets the provider's `configDir`, else the last one that
/// has the provider, else the last global document.
fn target_doc<'a>(docs: &[&'a Value]) -> Option<&'a Value> {
    let sets_dir = |d: &&Value| provider(d)["settings"].get("configDir").is_some();
    let has_provider = |d: &&Value| provider(d).is_object();
    docs.iter().rev().copied().find(sets_dir).or_else(|| docs.iter().rev().copied().find(has_provider)).or(docs.last().copied())
}

/// The file `save` would edit, once it's known to be a plain JSON object.
pub fn plain_json_target(v: &Value) -> Result<PathBuf, Why> {
    let entries = entries(v).ok_or(Why::Request)?;
    let docs = globals(entries);
    let doc = target_doc(&docs).ok_or(Why::NoConfig)?;
    let path = PathBuf::from(doc["path"].as_str().filter(|p| !p.is_empty()).ok_or(Why::NoConfig)?);
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        return Err(Why::NotPlainJson);
    }
    let text = fs::read_to_string(&path).map_err(|_| Why::Request)?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(_)) => Ok(path),
        _ => Err(Why::NotPlainJson),
    }
}

/// A folder's identity: `~` expanded, no trailing separator.
pub(super) fn identity(dir: &str, home: Option<&str>) -> String {
    let dir = dir.trim();
    let expanded = match (dir.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("{home}{rest}"),
        _ => dir.to_owned(),
    };
    expanded.trim_end_matches(['/', '\\']).to_owned()
}

/// The text of a trailing `(…)` in a model name: `Opus 5.5 (NOC)` → `NOC`.
fn suffix(name: &str) -> Option<&str> {
    let inner = name.trim_end().strip_suffix(')')?;
    let (_, inner) = inner.rsplit_once('(')?;
    Some(inner.trim()).filter(|s| !s.is_empty())
}

fn file_name(dir: &str) -> String {
    let trimmed = dir.trim_end_matches(['/', '\\']);
    trimmed.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(trimmed).to_owned()
}

struct Seen {
    id: String,
    dir: String,
    /// Names of the models that use this folder.
    names: Vec<String>,
}

fn strings(v: &Value) -> Vec<&str> {
    match v {
        Value::String(s) => vec![s.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// The folders the config names and the active one. Folders: the default, then each model's
/// `settings.configDir` in file order, then the provider's own `configDir` (a string, or an array
/// for rotation) when not yet seen. Active: the provider's `configDir` (an array's first entry), or
/// the default.
pub fn snapshot(v: &Value, home: Option<&str>) -> Result<Snapshot, Why> {
    let docs = globals(entries(v).ok_or(Why::Request)?);
    let default_id = identity(DEFAULT_DIR, home);
    let mut seen: Vec<Seen> = Vec::new();
    let mut note = |dir: &str, name: Option<&str>| {
        let id = identity(dir, home);
        if id.is_empty() || id == default_id {
            return;
        }
        let names = name.map(str::to_owned);
        match seen.iter_mut().find(|s| s.id == id) {
            Some(s) => s.names.extend(names),
            None => seen.push(Seen { id, dir: dir.trim().to_owned(), names: names.into_iter().collect() }),
        }
    };
    for doc in &docs {
        let Some(models) = provider(doc)["models"].as_object() else { continue };
        for model in models.values() {
            if let Some(dir) = model["settings"]["configDir"].as_str() {
                note(dir, model["name"].as_str());
            }
        }
    }
    let own = docs.iter().rev().map(|d| &provider(d)["settings"]["configDir"]).find(|v| !v.is_null());
    let own = own.map(strings).unwrap_or_default();
    for dir in &own {
        note(dir, None);
    }
    let mut folders = vec![Folder { dir: DEFAULT_DIR.to_owned(), label: Label::Credential, stored: false, added: false }];
    for s in seen {
        let mut suffixes = s.names.iter().map(|n| suffix(n));
        let common = suffixes.next().flatten().filter(|first| suffixes.all(|next| next == Some(*first)));
        let label = common.map_or_else(|| file_name(&s.dir), str::to_owned);
        folders.push(Folder { dir: s.dir, label: Label::Text(label), stored: false, added: false });
    }
    let active = own
        .first()
        .and_then(|dir| {
            let id = identity(dir, home);
            folders.iter().find(|f| identity(&f.dir, home) == id)
        })
        .map_or_else(|| DEFAULT_DIR.to_owned(), |f| f.dir.clone());
    Ok(Snapshot { folders, active })
}

pub fn home() -> Option<String> {
    // The local server runs as this user, so its `~` is this process's home (`std::env::var` is
    // reserved for the platform boundary; `var_os` is how `features/office` reads its overrides).
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    home.into_string().ok().filter(|h| !h.is_empty())
}

/// `dir` with its leading `~` replaced by the home folder (a variable doesn't expand it).
pub fn expand(dir: &str) -> String {
    identity(dir, home().as_deref())
}

/// `GET /api/config` with each global document's `info` read again from its file on disk, when that
/// file is plain JSON. The server leaves a provider's own `settings` out of what it answers (since
/// CLI dev-14xx; they can hold an API key), so `configDir` — the active folder — is only in the
/// file. Only for a local server, whose files these are. Off the UI thread.
pub(super) fn read_config(srv: &Server) -> Result<Value, String> {
    let mut config = srv.get("/api/config").map_err(|e| e.to_string())?;
    let wrapped = config["data"].is_array();
    let list = if wrapped { &mut config["data"] } else { &mut config };
    if let Some(items) = list.as_array_mut() {
        let end = items.iter().position(|e| e["type"] == "directory").unwrap_or(items.len());
        for doc in items[..end].iter_mut().filter(|e| e["type"] == "document") {
            let Some(path) = doc["path"].as_str().map(Path::new) else { continue };
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(path)
                && let Ok(info @ Value::Object(_)) = serde_json::from_str::<Value>(&text)
            {
                doc["info"] = info;
            }
        }
    }
    Ok(config)
}

/// Reads the server's config and works out the folders. Off the UI thread.
pub fn probe(srv: &Server) -> Result<Snapshot, Why> {
    if !srv.is_local() {
        return Err(Why::NotLocal);
    }
    let config = read_config(srv).map_err(|_| Why::Request)?;
    plain_json_target(&config)?;
    snapshot(&config, home().as_deref())
}

/// Writes `choice` into the config file the server would use. Off the UI thread.
pub fn save(srv: &Server, choice: Choice<'_>) -> Result<(), String> {
    if !srv.is_local() {
        return Err("Can't switch: the server isn't on this computer".to_owned());
    }
    let config = read_config(srv)?;
    let path = plain_json_target(&config).map_err(|why| match why {
        Why::NotPlainJson => "Can't switch: config isn't plain JSON".to_owned(),
        Why::NoConfig => "Can't switch: no global config file".to_owned(),
        Why::NotLocal | Why::Request => "Can't switch: couldn't read the config file".to_owned(),
    })?;
    rewrite(&path, choice)
}

const SHAPE: &str = "Can't switch: the config's `providers` has an unexpected shape";

fn object(v: &mut Value) -> Result<&mut Map<String, Value>, String> {
    v.as_object_mut().ok_or_else(|| SHAPE.to_owned())
}

/// Sets or removes `providers["claude-agent"].settings.configDir`. Whether the file changed.
fn apply(root: &mut Value, choice: Choice<'_>) -> Result<bool, String> {
    let root = object(root)?;
    match choice {
        Choice::Dir(dir) => {
            let providers = object(root.entry("providers").or_insert_with(|| Value::Object(Map::new())))?;
            let provider = object(providers.entry(PROVIDER).or_insert_with(|| Value::Object(Map::new())))?;
            let settings = object(provider.entry("settings").or_insert_with(|| Value::Object(Map::new())))?;
            // An array here is the provider's account rotation; a pick replaces it with the one folder.
            let next = Value::String(dir.to_owned());
            if settings.get("configDir") == Some(&next) {
                return Ok(false);
            }
            settings.insert("configDir".to_owned(), next);
            Ok(true)
        }
        Choice::Default => {
            let Some(provider) = root.get_mut("providers").and_then(|p| p.get_mut(PROVIDER)) else { return Ok(false) };
            let provider = object(provider)?;
            let Some(settings) = provider.get_mut("settings") else { return Ok(false) };
            let settings = object(settings)?;
            // `shift_remove` keeps the other keys in their order (`remove` swaps the last one in).
            let removed = settings.shift_remove("configDir").is_some();
            if settings.is_empty() {
                provider.shift_remove("settings");
            }
            Ok(removed)
        }
    }
}

/// The file's indent (its first indented line), two spaces when it has none.
fn indent_of(text: &str) -> Vec<u8> {
    text.lines()
        .find(|l| l.starts_with([' ', '\t']) && !l.trim().is_empty())
        .map(|l| l.chars().take_while(|c| matches!(c, ' ' | '\t')).collect::<String>().into_bytes())
        .unwrap_or_else(|| b"  ".to_vec())
}

fn rewrite(path: &Path, choice: Choice<'_>) -> Result<(), String> {
    rewrite_with(path, "switch", |root| apply(root, choice).map(|changed| (changed, ())))
}

static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Reads `path` (a plain JSON object), runs `edit` on it and writes it back, in the file's own
/// indent, line endings and mode, only when `edit` says it changed something. `what` names the
/// action in the error ("Can't <what>: …"). The edit's result comes back with whether it wrote.
pub(super) fn rewrite_with<T>(path: &Path, what: &str, edit: impl FnOnce(&mut Value) -> Result<(bool, T), String>) -> Result<T, String> {
    // One edit at a time: a switch and a model edit run on different threads, and each reads the
    // file whole and replaces it.
    let _one_at_a_time = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Through a symlink to the real file, so the link stays a link.
    let path = fs::canonicalize(path).map_err(|e| e.to_string())?;
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut root: Value = serde_json::from_str(&text).map_err(|_| format!("Can't {what}: config isn't plain JSON"))?;
    if !root.is_object() {
        return Err(format!("Can't {what}: config isn't plain JSON"));
    }
    let (changed, result) = edit(&mut root)?;
    if !changed {
        return Ok(result);
    }
    let mut out = Vec::new();
    let indent = indent_of(&text);
    root.serialize(&mut Serializer::with_formatter(&mut out, PrettyFormatter::with_indent(&indent))).map_err(|e| e.to_string())?;
    let mut out = String::from_utf8(out).map_err(|e| e.to_string())?;
    if text.ends_with('\n') {
        out.push('\n');
    }
    if text.contains("\r\n") {
        out = out.replace('\n', "\r\n");
    }
    write_atomic(&path, out.as_bytes()).map_err(|e| e.to_string())?;
    Ok(result)
}

/// Temp file in the same folder (so the rename stays on one filesystem), the file's permissions,
/// then a rename over it.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.switch-{}.tmp", std::process::id()));
    let permissions = fs::metadata(path)?.permissions();
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Private until it has the file's own mode: the config can hold tokens.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&tmp, permissions)?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        fs::remove_file(&tmp).ok();
    }
    result
}