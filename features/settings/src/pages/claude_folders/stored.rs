//! The login folders Add account created, kept in the app's own storage, per server.
//!
//! FORK-ONLY (see [`super`]): not in the server's config, whose schema may reject an unknown key
//! (<https://opencode.ai/docs/claude-agent>, "Use a second Claude account", only names `configDir`).
//! They sit in `opencode.global.dat` under their own key, as `{ "<server key>": [{ dir, label, added? }] }`;
//! `added: false` marks a folder the config names that was only renamed (an entry from before the
//! mark was always made by Add account).

use opencode_kit::servers::ServerKey;
use opencode_platform::storage;
use serde_json::{Value, json};

use super::config::{DEFAULT_DIR, Folder, Label, Snapshot, identity};
use crate::stored::GLOBAL;

const KEY: &str = "rune.claudeFolders";

/// `server`'s stored folders, in the order they were added.
pub fn read(server: &ServerKey) -> Vec<Folder> {
    let Some(all) = storage::read_json(GLOBAL, KEY) else { return Vec::new() };
    let Some(list) = all.get(server.as_str()).and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter_map(|v| {
            let dir = v["dir"].as_str().map(str::trim).filter(|d| !d.is_empty())?;
            let label = v["label"].as_str().map(str::trim).filter(|l| !l.is_empty())?;
            let added = v["added"].as_bool().unwrap_or(true);
            Some(Folder { dir: dir.to_owned(), label: Label::Text(label.to_owned()), stored: true, added })
        })
        .collect()
}

fn write(server: &ServerKey, folders: &[Folder]) {
    storage::update_json(GLOBAL, KEY, |all| {
        let list: Vec<Value> = folders
            .iter()
            .filter_map(|f| match &f.label {
                Label::Text(label) if f.added => Some(json!({ "dir": f.dir, "label": label })),
                Label::Text(label) => Some(json!({ "dir": f.dir, "label": label, "added": false })),
                Label::Credential => None,
            })
            .collect();
        if list.is_empty() {
            all.remove(server.as_str());
        } else {
            all.insert(server.as_str().to_owned(), Value::Array(list));
        }
    });
}

/// Keeps `folder` (its label replaced when its folder is already kept).
pub fn add(server: &ServerKey, folder: &Folder) {
    let mut all = read(server);
    match all.iter_mut().find(|f| f.dir == folder.dir) {
        Some(known) => known.label = folder.label.clone(),
        None => all.push(folder.clone()),
    }
    write(server, &all);
}

/// Forgets the folder `dir` (only the entry: the folder and its login stay).
pub fn remove(server: &ServerKey, dir: &str) {
    let mut all = read(server);
    all.retain(|f| f.dir != dir);
    write(server, &all);
}

/// The server's folders and the stored ones: the default, those stored, then those the config
/// names that no stored one covers (a stored label wins over the config's). The active folder is
/// the one that is the same folder, spelled as it is now listed.
pub fn with_stored(snap: Snapshot, stored: Vec<Folder>, home: Option<&str>) -> Snapshot {
    if stored.is_empty() {
        return snap;
    }
    let default = identity(DEFAULT_DIR, home);
    let mut folders: Vec<Folder> = snap.folders.iter().filter(|f| identity(&f.dir, home) == default).cloned().collect();
    for f in stored {
        let id = identity(&f.dir, home);
        if !folders.iter().any(|k| identity(&k.dir, home) == id) {
            folders.push(f);
        }
    }
    for f in snap.folders {
        let id = identity(&f.dir, home);
        if !folders.iter().any(|k| identity(&k.dir, home) == id) {
            folders.push(f);
        }
    }
    let active = identity(&snap.active, home);
    let active = folders.iter().find(|f| identity(&f.dir, home) == active).map_or(snap.active, |f| f.dir.clone());
    Snapshot { folders, active }
}
