//! Settings › Providers › Claude Agent › Add account: signing a second Claude account in to a NEW
//! login folder.
//!
//! FORK-ONLY (not in the official app, <https://opencode.ai/docs/claude-agent>, "Use a second
//! Claude account"). The official Connect step shows `claude auth login`, which signs in the
//! default folder `~/.claude` and replaces the main account. This flow shows the documented
//! `CLAUDE_CONFIG_DIR="$HOME/.claude-2" claude auth login` instead, with the next free folder, and
//! its Check (`claude auth status` on that folder, see [`super::check`]) keeps the folder only when it
//! is signed in to an account other than the default folder's.

use opencode_kit::servers::ServerKey;
use rune::machine::Effects;
use rune::{TextEdit, Tx};

use super::check::{self, Account, Verdict};
use super::config::{self, DEFAULT_DIR, Folder, Label};
use super::models::{Edit, Report};
use super::{Event as FolderEvent, dispatch as dispatch_folders, stored};
use crate::CLAUDE_ADD_OVERLAY_ID;
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

/// The two fields of the dialog.
pub struct Form {
    pub folder: TextEdit,
    pub name: TextEdit,
}

impl Form {
    fn new(folder: &str, name: &str) -> Box<Form> {
        let mut form = Form { folder: TextEdit::new(folder), name: TextEdit::new(name) };
        form.name.focused = true;
        Box::new(form)
    }

    /// The folder and name as typed, trimmed.
    fn values(&self) -> (String, String) {
        (self.folder.text.trim().to_owned(), self.name.text.trim().to_owned())
    }
}

/// Why a Check didn't add the folder.
pub enum Failure {
    /// The fields can't be used as typed.
    Invalid(&'static str),
    /// `claude` says nobody is signed in to the folder.
    NotSignedIn,
    /// The folder is signed in to the default folder's account.
    SameAccount,
    /// `claude` couldn't be run or read.
    Error(String),
}

/// The add-account dialog.
#[derive(Default)]
pub enum Add {
    #[default]
    Closed,
    Editing { form: Box<Form> },
    /// `claude auth status` runs; `attempt` tells its answer from an earlier one's.
    Checking { form: Box<Form>, attempt: u32 },
    Failed { form: Box<Form>, why: Failure },
    /// The folder is listed; `models` is how writing its model entries went.
    Added { dir: String, name: String, account: Account, models: Models },
}

/// The model entries written for an added folder ([`super::models`]).
pub enum Models {
    Writing,
    Written(Report),
    /// The folder is listed, but the config couldn't take the entries.
    Failed(String),
}

pub enum Event {
    /// Add account picked: the folder and name proposed.
    Open { folder: String, name: String },
    /// Check pressed. `taken` is the identity of every listed folder, the default's first.
    Check { attempt: u32, taken: Vec<String>, home: Option<String> },
    Checked { attempt: u32, result: Result<Verdict, String> },
    /// Added, and make it the active account.
    UseNow,
    /// The write of the folder's model entries finished.
    ModelsWritten { dir: String, result: Result<Report, String> },
    Close,
}

pub enum Effect {
    Opened,
    Closed,
    Verify { attempt: u32, dir: String },
    /// Keep the folder in the app's storage and list it.
    Keep { dir: String, name: String },
    /// Write the folder's model entries into the server's config.
    WriteModels { dir: String, label: String },
    Select(String),
}

impl Add {
    pub fn is_open(&self) -> bool {
        !matches!(self, Add::Closed)
    }

    pub fn form(&self) -> Option<&Form> {
        match self {
            Add::Editing { form } | Add::Checking { form, .. } | Add::Failed { form, .. } => Some(form),
            Add::Closed | Add::Added { .. } => None,
        }
    }

    pub fn form_mut(&mut self) -> Option<&mut Form> {
        match self {
            Add::Editing { form } | Add::Checking { form, .. } | Add::Failed { form, .. } => Some(form),
            Add::Closed | Add::Added { .. } => None,
        }
    }

    pub fn blur(&mut self) {
        if let Some(form) = self.form_mut() {
            form.folder.focused = false;
            form.name.focused = false;
        }
    }
}

/// A folder the shell would take as it is, inside the double quotes the command puts it in.
fn usable(folder: &str, home: Option<&str>) -> Result<(), &'static str> {
    if folder.is_empty() {
        return Err("Enter a folder.");
    }
    if folder.chars().any(|c| c.is_control() || matches!(c, '"' | '`' | '$')) {
        return Err("The folder can't contain quotes, $ or backticks.");
    }
    if !std::path::Path::new(&config::identity(folder, home)).is_absolute() {
        return Err("Use a folder in your home (~/.claude-2) or a full path.");
    }
    Ok(())
}

pub fn step(state: &mut Add, event: Event) -> Effects<Effect> {
    match (std::mem::take(state), event) {
        (Add::Closed, Event::Open { folder, name }) => {
            *state = Add::Editing { form: Form::new(&folder, &name) };
            Effects::one(Effect::Opened)
        }
        (Add::Editing { form } | Add::Failed { form, .. }, Event::Check { attempt, taken, home }) => {
            let (folder, name) = form.values();
            let id = config::identity(&folder, home.as_deref());
            let problem = usable(&folder, home.as_deref()).err().or_else(|| {
                if name.is_empty() {
                    Some("Enter a name for the account.")
                } else if taken.first() == Some(&id) {
                    Some("That is the default folder, which is the main account. Use another folder.")
                } else if taken.contains(&id) {
                    Some("That folder is already in the list.")
                } else {
                    None
                }
            });
            match problem {
                Some(why) => {
                    *state = Add::Failed { form, why: Failure::Invalid(why) };
                    Effects::none()
                }
                None => {
                    *state = Add::Checking { form, attempt };
                    Effects::one(Effect::Verify { attempt, dir: folder })
                }
            }
        }
        (Add::Checking { form, attempt }, Event::Checked { attempt: got, result }) if got == attempt => match result {
            Ok(Verdict::SignedIn(account)) => {
                let (dir, name) = form.values();
                *state = Add::Added { dir: dir.clone(), name: name.clone(), account, models: Models::Writing };
                Effects::two(Effect::Keep { dir: dir.clone(), name: name.clone() }, Effect::WriteModels { dir, label: name })
            }
            Ok(Verdict::SameAccount(_)) => {
                *state = Add::Failed { form, why: Failure::SameAccount };
                Effects::none()
            }
            Ok(Verdict::NotSignedIn) => {
                *state = Add::Failed { form, why: Failure::NotSignedIn };
                Effects::none()
            }
            Err(message) => {
                *state = Add::Failed { form, why: Failure::Error(message) };
                Effects::none()
            }
        },
        (Add::Added { dir, .. }, Event::UseNow) => Effects::two(Effect::Select(dir), Effect::Closed),
        (Add::Added { dir, name, account, models: Models::Writing }, Event::ModelsWritten { dir: written, result }) if dir == written => {
            let models = match result {
                Ok(report) => Models::Written(report),
                Err(why) => Models::Failed(why),
            };
            *state = Add::Added { dir, name, account, models };
            Effects::none()
        }
        (Add::Closed, Event::Close) => Effects::none(),
        (_, Event::Close) => Effects::one(Effect::Closed),
        (s, _) => {
            *state = s;
            Effects::none()
        }
    }
}

/// Steps the dialog of the server Settings shows and runs what it asks for.
pub fn dispatch(host: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    let key = host.settings_pages().server.key.clone();
    let effects = step(&mut host.settings_pages_mut().claude_folders.add, event);
    for effect in effects {
        match effect {
            Effect::Opened => host.on_overlay_opened(CLAUDE_ADD_OVERLAY_ID, tx.focused().map(str::to_owned)),
            Effect::Closed => host.on_overlay_closed(CLAUDE_ADD_OVERLAY_ID),
            Effect::Verify { attempt, dir } => host.spawn_job(SettingsJob::ForServer {
                server: key.clone(),
                request: SettingsRequest::CheckClaudeFolder { attempt, dir },
            }),
            Effect::Keep { dir, name } => keep(host, &key, Folder { dir, label: Label::Text(name), stored: true, added: true }),
            Effect::WriteModels { dir, label } => super::spawn_models(host, &key, Edit::Add { dir, label }),
            Effect::Select(dir) => {
                if host.can_write() {
                    super::select(host, dir);
                } else {
                    host.toast_fail(opencode_i18n::t!("common.requestFailed").into(), opencode_i18n::t!("rune.jobs.readOnly").into());
                }
            }
        }
    }
}

/// Stores the folder (when this app persists) and lists it.
fn keep(host: &mut dyn SettingsHost, key: &ServerKey, folder: Folder) {
    if host.persists() {
        stored::add(key, &folder);
    }
    dispatch_folders(host, key, FolderEvent::Stored(folder));
}

/// The first `~/.claude-N` (N from 2) that no listed folder covers and that holds no sign-in yet.
fn next_free(host: &dyn SettingsHost) -> (String, String) {
    let home = config::home();
    let key = &host.settings_pages().server.key;
    let known: Vec<String> = host.settings_pages().claude_folders.folders(key).iter().map(|f| config::identity(&f.dir, home.as_deref())).collect();
    let mut n = 2u32;
    loop {
        let dir = format!("~/.claude-{n}");
        if !known.contains(&config::identity(&dir, home.as_deref())) && !check::has_login(&dir) {
            return (dir, format!("Account {n}"));
        }
        n += 1;
    }
}

/// Add account picked in the Claude Agent row's menu.
pub fn open(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let (folder, name) = next_free(host);
    dispatch(host, Event::Open { folder, name }, tx);
}

/// Check pressed.
pub fn press_check(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let home = config::home();
    let key = host.settings_pages().server.key.clone();
    let mut taken = vec![config::identity(DEFAULT_DIR, home.as_deref())];
    taken.extend(host.settings_pages().claude_folders.folders(&key).iter().map(|f| config::identity(&f.dir, home.as_deref())));
    let store = &mut host.settings_pages_mut().claude_folders;
    store.attempts += 1;
    let attempt = store.attempts;
    dispatch(host, Event::Check { attempt, taken, home }, tx);
}

pub fn close(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Close, tx);
}

pub fn use_now(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::UseNow, tx);
}

/// `claude auth status` answered.
pub fn checked(host: &mut dyn SettingsHost, attempt: u32, result: Result<Verdict, String>, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Checked { attempt, result }, tx);
}

/// The write of the added folder's model entries finished.
pub fn models_written(host: &mut dyn SettingsHost, dir: String, result: Result<Report, String>, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::ModelsWritten { dir, result }, tx);
}
