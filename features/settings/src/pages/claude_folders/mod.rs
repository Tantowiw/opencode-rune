//! Settings › Providers: which Claude login folder the Claude Agent provider uses.
//!
//! FORK-ONLY (not in the official app, <https://opencode.ai/docs/claude-agent>, "Use a second
//! Claude account"): the Claude Agent row's accounts menu lists the login folders the server config
//! knows (`~/.claude` plus every `configDir` of the provider's models and of the provider itself)
//! and a pick writes `providers["claude-agent"].settings.configDir` into the server's global config
//! file (see [`config`]). It is offered only for a local server whose config file is plain JSON;
//! anywhere else the row is the official one.

pub mod config;

use std::collections::HashMap;
use std::time::Duration;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::machine::Effects;

use self::config::{Choice, DEFAULT_DIR, Folder, Label, Snapshot, Why};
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
}

pub enum Effect {
    /// Read the folders; after a save, wait for the server to report `expect`.
    Probe { expect: Option<String> },
    Save { dir: String },
    Fail(String),
    SyncCatalogs,
}

/// The folders a reload found, after those already listed: a folder that nothing in the config
/// names any more (the one a switch back to the default just dropped) stays pickable.
fn merged(known: Vec<Folder>, found: Vec<Folder>) -> Vec<Folder> {
    let mut all = known;
    for f in found {
        match all.iter_mut().find(|k| k.dir == f.dir) {
            Some(k) => k.label = f.label,
            None => all.push(f),
        }
    }
    all
}

pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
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

/// Every server's folder switch.
#[derive(Default)]
pub struct Store {
    servers: HashMap<ServerKey, State>,
}

impl Store {
    pub fn get(&self, key: &ServerKey) -> &State {
        static UNKNOWN: State = State::Unknown;
        self.servers.get(key).unwrap_or(&UNKNOWN)
    }
}

/// Steps `key`'s state and runs what it asks for.
pub fn dispatch(host: &mut dyn SettingsHost, key: &ServerKey, event: Event) {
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
        }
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
}

/// What the Claude Agent row's accounts menu shows.
pub enum Offer {
    /// The official row.
    Official,
    /// The official row, and the reason the folders can't be switched.
    Blocked(&'static str),
    /// The folders instead of the credential; `active` is the trigger's label.
    Folders { rows: Vec<Row>, active: String },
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
    let rows: Vec<Row> = folders.iter().map(|f| Row { dir: f.dir.clone(), label: name(f), checked: f.dir == *active }).collect();
    let active = rows.iter().find(|r| r.checked).map_or_else(|| credential.to_owned(), |r| r.label.clone());
    Offer::Folders { rows, active }
}