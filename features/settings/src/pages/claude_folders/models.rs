//! The per-model entries of a Claude login folder in the server's config.
//!
//! FORK-ONLY (see [`super`], <https://opencode.ai/docs/claude-agent>, "Use a second Claude
//! account"): the composer's model picker offers a second account as models whose settings name its
//! folder, `providers["claude-agent"].models["opus-noc"] = { "modelID": "opus", "name": "Opus 5.5
//! (NOC)", "settings": { "configDir": "~/.claude-2" } }`. Add account writes one such entry per base
//! model for the folder it adds, Rename renames them and Remove from list drops them. A folder's
//! entries are found by their `settings.configDir` (the same folder by expanded path), so ones
//! written by hand count too; only a folder Add account made ([`super::config::Folder::added`]) has
//! its entries edited here.

use std::collections::HashSet;

use opencode_kit::client::Server;
use serde_json::{Map, Value, json};

use super::config::{self, Why};

/// The base models when the config has no per-folder entries to copy the set from.
const DEFAULT_BASES: [&str; 4] = ["opus", "sonnet", "fable", "haiku"];

/// What to do to a folder's model entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Write the folder's entries, named "<model> (<label>)".
    Add { dir: String, label: String },
    /// Rename the entries named "… (<from>)" to "… (<to>)".
    Rename { dir: String, from: String, to: String },
    /// Drop the folder's entries.
    Remove { dir: String },
}

/// How many entries an [`Edit`] touched; for [`Edit::Add`], `kept` is how many the folder already had.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub changed: usize,
    pub kept: usize,
}

/// One `models` entry of a global document.
struct Entry<'a> {
    key: &'a str,
    model: &'a str,
    name: Option<&'a str>,
    dir: Option<&'a str>,
}

fn entries_of(doc: &Value) -> Vec<Entry<'_>> {
    let Some(models) = config::provider(doc)["models"].as_object() else { return Vec::new() };
    models
        .iter()
        .map(|(key, m)| Entry {
            key,
            model: m["modelID"].as_str().unwrap_or(key),
            name: m["name"].as_str(),
            dir: m["settings"]["configDir"].as_str(),
        })
        .collect()
}

/// `label` as part of a model key: lowercase `[a-z0-9-]`, dashes collapsed.
pub fn slug(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if c != '-' || !(out.is_empty() || out.ends_with('-')) {
            out.push(c);
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() { "account".to_owned() } else { out.to_owned() }
}

/// `base`'s name in the picker: the server's own claude-agent model of that id, else the name of
/// a per-folder entry of it without its "(…)" suffix, else the id.
fn display(base: &str, listed: &[(String, String, bool)], all: &[Entry<'_>]) -> String {
    let own = listed.iter().find(|(id, _, has_dir)| id == base && !has_dir).map(|(_, name, _)| name.clone());
    own.or_else(|| {
        all.iter().filter(|e| e.model == base).find_map(|e| {
            let name = e.name?.trim_end();
            let (head, _) = name.strip_suffix(')')?.rsplit_once(" (")?;
            Some(head.trim().to_owned()).filter(|h| !h.is_empty())
        })
    })
    .unwrap_or_else(|| base.to_owned())
}

/// `GET /api/model`'s claude-agent models as (modelID, name, names a folder).
fn listed(srv: &Server) -> Vec<(String, String, bool)> {
    let Ok(v) = srv.get("/api/model") else { return Vec::new() };
    let items = v["data"].as_array().or_else(|| v.as_array());
    let models = items.map(Vec::as_slice).unwrap_or_default();
    models
        .iter()
        .filter(|m| m["providerID"] == config::PROVIDER_ID)
        .filter_map(|m| Some((m["modelID"].as_str()?.to_owned(), m["name"].as_str()?.to_owned(), !m["settings"]["configDir"].is_null())))
        .collect()
}

fn same_dir(a: &str, b: &str, home: Option<&str>) -> bool {
    config::identity(a, home) == config::identity(b, home)
}

const SHAPE: &str = "Can't update models: the config's `providers` has an unexpected shape";

fn object(v: &mut Value) -> Result<&mut Map<String, Value>, String> {
    v.as_object_mut().ok_or_else(|| SHAPE.to_owned())
}

/// The target file's `providers["claude-agent"].models`, made when `create`.
fn models_mut(root: &mut Value, create: bool) -> Result<Option<&mut Map<String, Value>>, String> {
    let mut node = root;
    for key in ["providers", config::PROVIDER_ID, "models"] {
        let map = object(node)?;
        if !create && !map.contains_key(key) {
            return Ok(None);
        }
        node = map.entry(key).or_insert_with(|| Value::Object(Map::new()));
    }
    object(node).map(Some)
}

/// Runs `edit` on the config file the server would use. Off the UI thread.
pub fn run(srv: &Server, edit: &Edit) -> Result<Report, String> {
    if !srv.is_local() {
        return Err("Can't update models: the server isn't on this computer".to_owned());
    }
    let config = srv.get("/api/config").map_err(|e| e.to_string())?;
    let path = config::plain_json_target(&config).map_err(|why| match why {
        Why::NotPlainJson => "Can't update models: config isn't plain JSON".to_owned(),
        Why::NoConfig => "Can't update models: no global config file".to_owned(),
        Why::NotLocal | Why::Request => "Can't update models: couldn't read the config file".to_owned(),
    })?;
    let docs = config::entries(&config).map(config::globals).unwrap_or_default();
    let all: Vec<Entry<'_>> = docs.iter().flat_map(|d| entries_of(d)).collect();
    let home = config::home();
    let names = listed(srv);
    config::rewrite_with(&path, "update models", |root| apply(root, edit, &all, &names, home.as_deref()))
}

/// Edits the target file's entries. `all` is every global document's entries (what the server
/// sees), `names` the server's claude-agent models.
fn apply(root: &mut Value, edit: &Edit, all: &[Entry<'_>], names: &[(String, String, bool)], home: Option<&str>) -> Result<(bool, Report), String> {
    match edit {
        Edit::Add { dir, label } => {
            let mut bases: Vec<&str> = Vec::new();
            for e in all.iter().filter(|e| e.dir.is_some()) {
                if !bases.contains(&e.model) {
                    bases.push(e.model);
                }
            }
            if bases.is_empty() {
                bases = DEFAULT_BASES.to_vec();
            }
            let mut taken: HashSet<String> = all.iter().map(|e| e.key.to_owned()).collect();
            let slug = slug(label);
            let mut report = Report::default();
            let mut fresh: Vec<(String, Value)> = Vec::new();
            for base in bases {
                if all.iter().any(|e| e.model == base && e.dir.is_some_and(|d| same_dir(d, dir, home))) {
                    report.kept += 1;
                    continue;
                }
                let mut key = format!("{base}-{slug}");
                for n in 2.. {
                    if !taken.contains(&key) {
                        break;
                    }
                    key = format!("{base}-{slug}-{n}");
                }
                taken.insert(key.clone());
                let name = format!("{} ({label})", display(base, names, all));
                fresh.push((key, json!({ "modelID": base, "name": name, "settings": { "configDir": dir } })));
            }
            if fresh.is_empty() {
                return Ok((false, report));
            }
            report.changed = fresh.len();
            if let Some(models) = models_mut(root, true)? {
                models.extend(fresh);
            }
            Ok((true, report))
        }
        Edit::Rename { dir, from, to } => {
            let suffix = format!(" ({from})");
            let mut report = Report::default();
            let Some(models) = models_mut(root, false)? else { return Ok((false, report)) };
            for m in models.values_mut() {
                let hit = m["settings"]["configDir"].as_str().is_some_and(|d| same_dir(d, dir, home));
                let renamed = m["name"].as_str().filter(|_| hit).and_then(|name| name.strip_suffix(&suffix)).map(|head| format!("{head} ({to})"));
                if let Some(name) = renamed {
                    m["name"] = Value::String(name);
                    report.changed += 1;
                }
            }
            Ok((report.changed > 0, report))
        }
        Edit::Remove { dir } => {
            let mut report = Report::default();
            let Some(models) = models_mut(root, false)? else { return Ok((false, report)) };
            let before = models.len();
            models.retain(|_, m| !m["settings"]["configDir"].as_str().is_some_and(|d| same_dir(d, dir, home)));
            report.changed = before - models.len();
            if models.is_empty() {
                // `models` is only the entries just dropped: the empty object goes too.
                if let Some(provider) = root["providers"][config::PROVIDER_ID].as_object_mut() {
                    provider.shift_remove("models");
                }
            }
            Ok((report.changed > 0, report))
        }
    }
}
