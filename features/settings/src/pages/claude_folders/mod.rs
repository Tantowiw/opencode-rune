//! Settings › Providers: which Claude login folder the Claude Agent provider uses.
//!
//! FORK-ONLY (not in the official app, <https://opencode.ai/docs/claude-agent>, "Use a second
//! Claude account"): the Claude Agent row's accounts menu lists the login folders the server config
//! knows (`~/.claude` plus every `configDir` of the provider's models and of the provider itself)
//! and a pick writes `providers["claude-agent"].settings.configDir` into the server's global config
//! file (see [`config`]). It is offered only for a local server whose config file is plain JSON;
//! anywhere else the row is the official one. Add account then creates a second account in a new
//! folder instead of the official Connect step ([`add`], [`check`]); the folders it adds are kept in
//! the app's own storage ([`stored`]).

pub mod add;
pub mod check;
pub mod config;
pub mod dialog;
pub mod models;
mod stored;
pub mod usage;

use std::collections::HashMap;
use std::time::Duration;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::TextEdit;
use rune::machine::Effects;

use self::config::{Choice, DEFAULT_DIR, Folder, Label, Snapshot, Why};
use self::models::{Edit, Report};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

/// The integration whose row this applies to.
pub const PROVIDER: &str = "claude-agent";

/// How long the server takes to pick up a rewritten config (measured ~3 s); a reload after a save
/// waits this long, then asks again a few times until the server reports the folder that was written.
const SETTLE: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_millis(1500);
const RETRIES: u32 = 4;

/// One server's folder switch.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum State {
    /// Not asked yet.
    #[default]
    Unknown,
    /// First read in flight: the row is the official one meanwhile.
    Loading,
    Loaded { folders: Vec<Folder>, active: String },
    /// A pick is being written: `active` is the optimistic choice, `previous` the one to go back to.
    Saving { folders: Vec<Folder>, active: String, previous: String },
    Unavailable { why: Why },
}

pub enum Event {
    /// Providers shown (or its server switched).
    Load,
    /// A read finished.
    Loaded(Result<Snapshot, Why>),
    /// The read that follows a save finished.
    Reloaded(Result<Snapshot, Why>),
    Select(String),
    /// The write finished.
    Saved(Result<(), String>),
    /// Add account made a folder: listed now.
    Stored(Folder),
    /// Remove from list: the folder `dir` (made by Add account, not the active one) isn't listed any
    /// more, nor are its model entries.
    Removed(String),
    /// Rename on a folder other than the default: `dir` is listed as `label` (and kept so); a folder
    /// Add account made has its model entries renamed too.
    Renamed { dir: String, label: String },
    /// A write of model entries finished; `changed`: the config file now differs, so the server
    /// reloads it and the pickers are read again.
    ModelsEdited { changed: bool },
}

pub enum Effect {
    /// Read the folders; after a save, wait for the server to report `expect`.
    Probe { expect: Option<String> },
    Save { dir: String },
    Fail(String),
    SyncCatalogs,
    /// Keep `folder`'s entry (its label, and whether Add account made it) in the app's storage.
    Remember(Folder),
    /// Drop `dir`'s entry from the app's storage.
    Forget(String),
    /// Edit the folder's model entries in the server's config.
    EditModels(Edit),
}

/// The folders a reload found, after those already listed: a folder that nothing in the config
/// names any more (the one a switch back to the default just dropped) stays pickable.
fn merged(known: Vec<Folder>, found: Vec<Folder>) -> Vec<Folder> {
    let mut all = known;
    for f in found {
        match all.iter_mut().find(|k| k.dir == f.dir) {
            Some(k) => {
                k.label = f.label;
                k.stored = f.stored;
                k.added = f.added;
            }
            None => all.push(f),
        }
    }
    all
}

impl State {
    fn folders_mut(&mut self) -> Option<(&mut Vec<Folder>, &str)> {
        match self {
            State::Loaded { folders, active } | State::Saving { folders, active, .. } => Some((folders, active)),
            _ => None,
        }
    }
}

pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    // The list changes under a switch in flight too; the active folder never leaves it.
    match event {
        Event::Stored(folder) => {
            if let Some((folders, _)) = state.folders_mut()
                && !folders.iter().any(|f| f.dir == folder.dir)
            {
                folders.push(folder);
            }
            Effects::none()
        }
        Event::Removed(dir) => {
            let Some((folders, active)) = state.folders_mut() else { return Effects::none() };
            // Only a folder Add account made, and never the one in use.
            if dir == active || !folders.iter().any(|f| f.dir == dir && f.added) {
                return Effects::none();
            }
            folders.retain(|f| f.dir != dir);
            let mut effects = Effects::one(Effect::Forget(dir.clone()));
            effects.extend([Effect::EditModels(Edit::Remove { dir })]);
            effects
        }
        Event::Renamed { dir, label } => {
            let Some((folders, _)) = state.folders_mut() else { return Effects::none() };
            let Some(f) = folders.iter_mut().find(|f| f.dir == dir) else { return Effects::none() };
            let was = std::mem::replace(&mut f.label, Label::Text(label.clone()));
            f.stored = true;
            let mut effects = Effects::one(Effect::Remember(f.clone()));
            if let (true, Label::Text(from)) = (f.added, was)
                && from != label
            {
                effects.extend([Effect::EditModels(Edit::Rename { dir, from, to: label })]);
            }
            effects
        }
        event => step_loaded(state, event),
    }
}

fn step_loaded(state: &mut State, event: Event) -> Effects<Effect> {
    use State::*;
    match (std::mem::take(state), event) {
        (Unknown | Unavailable { .. }, Event::Load) => {
            *state = Loading;
            Effects::one(Effect::Probe { expect: None })
        }
        (Loaded { folders, active }, Event::Load) => {
            *state = Loaded { folders, active };
            Effects::one(Effect::Probe { expect: None })
        }
        // A read is in flight, or a save will read when it's done.
        (s @ (Loading | Saving { .. }), Event::Load) => {
            *state = s;
            Effects::none()
        }
        // The save's own reload follows.
        (s @ Saving { .. }, Event::Loaded(_) | Event::Reloaded(_)) => {
            *state = s;
            Effects::none()
        }
        (Loaded { folders, .. }, Event::Loaded(Ok(snap))) => {
            *state = Loaded { folders: merged(folders, snap.folders), active: snap.active };
            Effects::none()
        }
        (Unknown | Loading | Unavailable { .. }, Event::Loaded(Ok(snap))) => {
            *state = Loaded { folders: snap.folders, active: snap.active };
            Effects::none()
        }
        (Loaded { folders, .. }, Event::Reloaded(Ok(snap))) => {
            *state = Loaded { folders: merged(folders, snap.folders), active: snap.active };
            Effects::one(Effect::SyncCatalogs)
        }
        (Unknown | Loading | Unavailable { .. }, Event::Reloaded(Ok(snap))) => {
            *state = Loaded { folders: snap.folders, active: snap.active };
            Effects::one(Effect::SyncCatalogs)
        }
        // A read that couldn't reach the server doesn't take away a menu that works.
        (s @ Loaded { .. }, Event::Loaded(Err(Why::Request)) | Event::Reloaded(Err(Why::Request))) => {
            *state = s;
            Effects::none()
        }
        (_, Event::Loaded(Err(why)) | Event::Reloaded(Err(why))) => {
            *state = Unavailable { why };
            Effects::none()
        }
        (Loaded { folders, active }, Event::Select(dir)) if dir != active && folders.iter().any(|f| f.dir == dir) => {
            *state = Saving { folders, active: dir.clone(), previous: active };
            Effects::one(Effect::Save { dir })
        }
        // The server reloads the config it was just given; read it once it has.
        (Loaded { folders, active }, Event::ModelsEdited { changed: true }) => {
            *state = Loaded { folders, active: active.clone() };
            Effects::one(Effect::Probe { expect: Some(active) })
        }
        (Saving { folders, active, .. }, Event::Saved(Ok(()))) => {
            *state = Loaded { folders, active: active.clone() };
            Effects::one(Effect::Probe { expect: Some(active) })
        }
        (Saving { folders, previous, .. }, Event::Saved(Err(message))) => {
            *state = Loaded { folders, active: previous };
            Effects::one(Effect::Fail(message))
        }
        (s, _) => {
            *state = s;
            Effects::none()
        }
    }
}

/// Every server's folder switch, and the one Add account dialog.
#[derive(Default)]
pub struct Store {
    servers: HashMap<ServerKey, State>,
    pub add: add::Add,
    /// Checks started, so an answer to an earlier one is told apart.
    pub attempts: u32,
    /// Targets for the dialog's field callbacks when it isn't open any more.
    scratch: [TextEdit; 2],
    /// Each listed folder's plan usage ([`usage`]).
    pub usage: usage::Store,
}

impl Store {
    pub fn get(&self, key: &ServerKey) -> &State {
        static UNKNOWN: State = State::Unknown;
        self.servers.get(key).unwrap_or(&UNKNOWN)
    }

    /// The folders listed for `key` (none until they're read).
    pub fn folders(&self, key: &ServerKey) -> &[Folder] {
        match self.get(key) {
            State::Loaded { folders, .. } | State::Saving { folders, .. } => folders,
            _ => &[],
        }
    }

    pub fn folder_field_mut(&mut self) -> &mut TextEdit {
        match self.add.form_mut() {
            Some(form) => &mut form.folder,
            None => &mut self.scratch[0],
        }
    }

    pub fn name_field_mut(&mut self) -> &mut TextEdit {
        match self.add.form_mut() {
            Some(form) => &mut form.name,
            None => &mut self.scratch[1],
        }
    }
}

/// Steps `key`'s state and runs what it asks for.
pub fn dispatch(host: &mut dyn SettingsHost, key: &ServerKey, event: Event) {
    // The folders Add account made come with every read.
    let event = match event {
        Event::Loaded(Ok(snap)) => Event::Loaded(Ok(stored::with_stored(snap, stored::read(key), config::home().as_deref()))),
        Event::Reloaded(Ok(snap)) => Event::Reloaded(Ok(stored::with_stored(snap, stored::read(key), config::home().as_deref()))),
        event => event,
    };
    // A list just read (or grown) has its folders' usage read too, unless read in the last minute.
    let read_usage = matches!(event, Event::Loaded(Ok(_)) | Event::Reloaded(Ok(_)) | Event::Stored(_));
    let effects = step(host.settings_pages_mut().claude_folders.servers.entry(key.clone()).or_default(), event);
    for effect in effects {
        match effect {
            Effect::Probe { expect } => host.spawn_job(SettingsJob::ForServer {
                server: key.clone(),
                request: SettingsRequest::LoadClaudeFolders { key: key.clone(), expect },
            }),
            Effect::Save { dir } => host.spawn_job(SettingsJob::ForServer {
                server: key.clone(),
                request: SettingsRequest::SetClaudeFolder { key: key.clone(), dir },
            }),
            Effect::Fail(message) => host.toast_fail(t!("common.requestFailed").into(), message),
            Effect::SyncCatalogs => {
                if host.active_server_key() == *key {
                    host.sync_catalogs(None);
                }
            }
            Effect::Remember(folder) => {
                if host.persists() {
                    stored::add(key, &folder);
                }
            }
            Effect::Forget(dir) => {
                if host.persists() {
                    stored::remove(key, &dir);
                }
            }
            Effect::EditModels(edit) => spawn_models(host, key, edit),
        }
    }
    if read_usage {
        usage::refresh(host, key, usage::Trigger::Shown);
    }
}

/// Reads the folders of the server Settings shows (when Providers is shown).
pub fn load(host: &mut dyn SettingsHost) {
    let key = host.settings_pages().server.key.clone();
    dispatch(host, &key, Event::Load);
}

pub fn select(host: &mut dyn SettingsHost, dir: String) {
    let key = host.settings_pages().server.key.clone();
    dispatch(host, &key, Event::Select(dir));
}

/// Remove from list: forgets a stored folder. The folder and its login stay on disk.
pub fn remove(host: &mut dyn SettingsHost, dir: String) {
    let key = host.settings_pages().server.key.clone();
    dispatch(host, &key, Event::Removed(dir));
}

/// Rename on a folder other than the default: its name in the list, kept in the app's storage.
/// Never the server's credential, which is the default folder's login.
pub fn rename(host: &mut dyn SettingsHost, dir: String, label: String) {
    let key = host.settings_pages().server.key.clone();
    dispatch(host, &key, Event::Renamed { dir, label });
}

/// Runs a model-entry edit off the UI thread; its answer comes back to [`models_edited`].
pub(super) fn spawn_models(host: &mut dyn SettingsHost, key: &ServerKey, edit: Edit) {
    host.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::EditClaudeModels { key: key.clone(), edit } });
}

/// A model-entry edit finished. Add account's own dialog shows how its write went; a failed Rename
/// or Remove from list says so (the list and the app's storage are already changed).
pub fn models_edited(host: &mut dyn SettingsHost, key: &ServerKey, edit: Edit, result: Result<Report, String>, tx: &mut rune::Tx) {
    let changed = result.as_ref().is_ok_and(|r| r.changed > 0);
    match (&edit, result) {
        (Edit::Add { dir, .. }, result) => add::models_written(host, dir.clone(), result, tx),
        (_, Err(message)) => host.toast_fail(t!("common.requestFailed").into(), message),
        (_, Ok(_)) => {}
    }
    dispatch(host, key, Event::ModelsEdited { changed });
}

/// The request a [`Effect::Save`] makes.
pub fn choice(dir: &str) -> Choice<'_> {
    if dir == DEFAULT_DIR { Choice::Default } else { Choice::Dir(dir) }
}

/// Waits for the server to pick up what was written. Off the UI thread.
pub fn settle(srv: &opencode_kit::client::Server, expect: Option<&str>) -> Result<Snapshot, Why> {
    let Some(expect) = expect else { return config::probe(srv) };
    rune::task::sleep(SETTLE);
    let mut result = config::probe(srv);
    for _ in 0..RETRIES {
        if result.as_ref().is_ok_and(|s| s.active == expect) {
            break;
        }
        rune::task::sleep(RETRY);
        result = config::probe(srv);
    }
    result
}

/// One row of the accounts menu.
pub struct Row {
    pub dir: String,
    pub label: String,
    pub checked: bool,
    /// Made by Add account and not the active one: Remove from list is offered.
    pub removable: bool,
    /// Its weekly percent, once read ([`usage`]).
    pub weekly: Option<i64>,
}

/// What the Claude Agent row's accounts menu shows.
pub enum Offer {
    /// The official row.
    Official,
    /// The official row, and the reason the folders can't be switched.
    Blocked(&'static str),
    /// The folders instead of the credential; `active` is the trigger's label, `other` the active
    /// folder when it isn't the default (the server's credential is only the default's login, so
    /// the row's Rename names that folder and Remove isn't offered).
    Folders { rows: Vec<Row>, active: String, other: Option<String> },
}

/// `credential` is the active credential's label (the default folder's name).
pub fn offer(host: &dyn SettingsHost, integration: &str, credential: &str) -> Offer {
    if integration != PROVIDER {
        return Offer::Official;
    }
    let (folders, active) = match host.settings_pages().claude_folders.get(&host.settings_pages().server.key) {
        State::Loaded { folders, active } | State::Saving { folders, active, .. } => (folders, active),
        // Fork-only text, so not a locale key (`scripts/tables-check.sh` wants every key in every locale).
        State::Unavailable { why: Why::NotPlainJson } => return Offer::Blocked("Can't switch: config isn't plain JSON"),
        _ => return Offer::Official,
    };
    let name = |f: &Folder| match &f.label {
        Label::Credential => credential.to_owned(),
        Label::Text(text) => text.clone(),
    };
    let usage = &host.settings_pages().claude_folders.usage;
    let rows: Vec<Row> = folders
        .iter()
        .map(|f| Row { dir: f.dir.clone(), label: name(f), checked: f.dir == *active, removable: f.added && f.dir != *active, weekly: usage.weekly(&f.dir) })
        .collect();
    let other = folders.iter().find(|f| f.dir == *active && matches!(f.label, Label::Text(_))).map(|f| f.dir.clone());
    let active = rows.iter().find(|r| r.checked).map_or_else(|| credential.to_owned(), |r| r.label.clone());
    Offer::Folders { rows, active, other }
}