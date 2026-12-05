//! Settings › Providers: each Claude login folder's plan usage, under the Connected list.
//!
//! FORK-ONLY (not in the official app, whose `GET /api/experimental/usage/limits` answers `null`
//! for Claude Agent): with the Claude Agent row's folder list shown ([`super`]), a card per folder
//! shows its 5-hour, weekly and per-model weekly limits as Claude Code's own `/usage` reads them,
//! from Anthropic's undocumented `GET /api/oauth/usage` with the folder's own sign-in ([`fetch`]).
//! The answer comes back off the UI thread as a settings job; each folder has its own machine.

#[cfg(not(target_arch = "wasm32"))]
mod fetch;
pub mod view;

use std::collections::HashMap;

use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::machine::Effects;

use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::pages::Page;

/// What asks for a read, and how old the last one must be for it to read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Providers shown, or its folder list read: at most once a minute.
    Shown,
    /// The timer while Providers stays on screen: every five minutes (the endpoint answers 429
    /// to a client that asks too often).
    Timer,
    /// The refresh button: not within [`BUTTON_GAP_MS`] of the last read (a click per second would
    /// only keep Anthropic's limit on).
    Button,
}

impl Trigger {
    fn min_age_ms(self) -> i64 {
        match self {
            Trigger::Shown => 60_000,
            Trigger::Timer => 5 * 60_000,
            Trigger::Button => BUTTON_GAP_MS,
        }
    }
}

/// The least time between two reads the refresh button starts.
const BUTTON_GAP_MS: i64 = 15_000;

/// How long the endpoint is left alone after it answers 429 and names no time of its own.
pub const LIMITED_MS: i64 = 5 * 60_000;

/// How often the cards' "Updated …" line is drawn again while Providers stays on screen.
const REDRAW_MS: i64 = 30_000;

/// What a limit is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The rolling 5-hour window (`session`).
    Session,
    /// The weekly window over every model (`weekly_all`).
    Weekly,
    /// A weekly window of one model or surface (`weekly_scoped`), by its name (`Fable`).
    Scoped(String),
    /// A kind this app doesn't know, by its own name.
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Normal,
    Warning,
    /// Used up: requests wait for the reset.
    Limited,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub kind: Kind,
    /// The percent Anthropic shows (`percent`).
    pub shown: i64,
    /// Used, 0..=1 (`percent_precise`).
    pub fraction: f64,
    /// Epoch ms.
    pub resets_at: Option<i64>,
    pub severity: Severity,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// The sign-in's `subscriptionType` (`Team`).
    pub plan: Option<String>,
    pub limits: Vec<Limit>,
}

impl Usage {
    /// The limit a card leads with: the weekly one over every model, else the first weekly one,
    /// else the first.
    pub fn headline(&self) -> Option<&Limit> {
        self.limits
            .iter()
            .find(|l| l.kind == Kind::Weekly)
            .or_else(|| self.limits.iter().find(|l| matches!(l.kind, Kind::Scoped(_))))
            .or_else(|| self.limits.first())
    }
}

/// Why a folder's usage couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    NotSignedIn,
    /// The token's time is up (or Anthropic refused it): the next use of the account refreshes it.
    Expired,
    /// Anthropic answered 429: no trigger, the button included, reads again for `wait_ms`.
    Limited { wait_ms: i64 },
    Other(String),
}

/// A read that came back.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub usage: Usage,
    /// Epoch ms.
    pub at: i64,
}

/// One folder's usage.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    /// Not asked yet.
    #[default]
    Idle,
    /// A read in flight; `prev` stays on screen meanwhile.
    Fetching { prev: Option<Shown> },
    Shown(Shown),
    Failed { why: Failure, at: i64, prev: Option<Shown> },
}

impl State {
    /// The last usage that came back, if any.
    pub fn usage(&self) -> Option<&Shown> {
        match self {
            State::Shown(shown) => Some(shown),
            State::Fetching { prev } | State::Failed { prev, .. } => prev.as_ref(),
            State::Idle => None,
        }
    }

    /// When `trigger` reads again (`None`: a read is in flight).
    fn due(&self, trigger: Trigger) -> Option<i64> {
        match self {
            State::Idle => Some(i64::MIN),
            State::Fetching { .. } => None,
            State::Failed { why: Failure::Limited { wait_ms }, at, .. } => Some(at + (*wait_ms).max(trigger.min_age_ms())),
            State::Shown(Shown { at, .. }) | State::Failed { at, .. } => Some(at + trigger.min_age_ms()),
        }
    }
}

pub enum Event {
    Refresh { now: i64, trigger: Trigger },
    Fetched { result: Result<Usage, Failure>, now: i64 },
}

pub enum Effect {
    Fetch,
}

pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    use State::*;
    match (std::mem::take(state), event) {
        (s @ Fetching { .. }, Event::Refresh { .. }) => {
            *state = s;
            Effects::none()
        }
        (s @ (Shown(_) | Failed { .. }), Event::Refresh { now, trigger }) if s.due(trigger).is_some_and(|due| now < due) => {
            *state = s;
            Effects::none()
        }
        (Idle, Event::Refresh { .. }) => {
            *state = Fetching { prev: None };
            Effects::one(Effect::Fetch)
        }
        (Shown(shown), Event::Refresh { .. }) => {
            *state = Fetching { prev: Some(shown) };
            Effects::one(Effect::Fetch)
        }
        (Failed { prev, .. }, Event::Refresh { .. }) => {
            *state = Fetching { prev };
            Effects::one(Effect::Fetch)
        }
        (Fetching { .. }, Event::Fetched { result: Ok(usage), now }) => {
            *state = State::Shown(self::Shown { usage, at: now });
            Effects::none()
        }
        (Fetching { prev }, Event::Fetched { result: Err(why), now }) => {
            *state = Failed { why, at: now, prev };
            Effects::none()
        }
        // An answer nobody waits for any more.
        (s, Event::Fetched { .. }) => {
            *state = s;
            Effects::none()
        }
    }
}

/// Every folder's usage, by the folder as the list names it (`~/.claude-2`). The sign-ins are
/// this computer's, so the same for every local server.
#[derive(Default)]
pub struct Store {
    folders: HashMap<String, State>,
    /// The redraw timer's due time (app clock, ms) while Providers is on screen.
    redraw: Option<i64>,
}

impl Store {
    pub fn get(&self, dir: &str) -> &State {
        static IDLE: State = State::Idle;
        self.folders.get(dir).unwrap_or(&IDLE)
    }

    /// The weekly percent last read for `dir`, for the accounts menu.
    pub fn weekly(&self, dir: &str) -> Option<i64> {
        self.get(dir).usage().and_then(|s| s.usage.headline()).map(|l| l.shown)
    }
}

fn dirs(host: &dyn SettingsHost, key: &ServerKey) -> Vec<String> {
    host.settings_pages().claude_folders.folders(key).iter().map(|f| f.dir.clone()).collect()
}

/// Reads every listed folder's usage again, those `trigger` finds old enough and not being read.
pub fn refresh(host: &mut dyn SettingsHost, key: &ServerKey, trigger: Trigger) {
    let now = host.now_ms();
    for dir in dirs(host, key) {
        let state = host.settings_pages_mut().claude_folders.usage.folders.entry(dir.clone()).or_default();
        for effect in step(state, Event::Refresh { now, trigger }) {
            match effect {
                Effect::Fetch => host.spawn_job(SettingsJob::ForServer {
                    server: key.clone(),
                    request: SettingsRequest::ClaudeUsage { dir: dir.clone(), now_ms: now },
                }),
            }
        }
    }
}

/// The refresh button.
pub fn refresh_shown(host: &mut dyn SettingsHost) {
    let key = host.settings_pages().server.key.clone();
    refresh(host, &key, Trigger::Button);
}

/// A read came back.
pub fn fetched(host: &mut dyn SettingsHost, dir: String, result: Result<Usage, Failure>) {
    let now = host.now_ms();
    let state = host.settings_pages_mut().claude_folders.usage.folders.entry(dir).or_default();
    let _ = step(state, Event::Fetched { result, now });
}

/// Off the UI thread: `dir`'s usage as of `now_ms`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read(dir: &str, now_ms: i64) -> Result<Usage, Failure> {
    fetch::run(dir, now_ms)
}

/// A page has no keychain and no files: the folder list isn't offered there either.
#[cfg(target_arch = "wasm32")]
pub fn read(_dir: &str, _now_ms: i64) -> Result<Usage, Failure> {
    Err(Failure::Other("Not available in the browser".to_owned()))
}

/// While Providers is on screen, reads each folder again every five minutes and draws the cards
/// again every half minute (their "Updated …" line), waking for whichever is next.
pub fn poll(host: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let shown = host.settings_open() && host.settings_pages().page == Page::Providers;
    let key = host.settings_pages().server.key.clone();
    let dirs = if shown { dirs(host, &key) } else { Vec::new() };
    if dirs.is_empty() {
        host.settings_pages_mut().claude_folders.usage.redraw = None;
        return false;
    }
    let now = host.now_ms();
    let usage = &mut host.settings_pages_mut().claude_folders.usage;
    let redrawn = usage.redraw.is_some_and(|at| at <= now);
    if redrawn || usage.redraw.is_none() {
        usage.redraw = Some(now + REDRAW_MS);
    }
    let next_read = dirs.iter().filter_map(|d| usage.get(d).due(Trigger::Timer)).min();
    let mut changed = redrawn;
    if next_read.is_some_and(|at| at <= now) {
        refresh(host, &key, Trigger::Timer);
        changed = true;
    }
    let usage = &host.settings_pages().claude_folders.usage;
    let next_read = dirs.iter().filter_map(|d| usage.get(d).due(Trigger::Timer)).filter(|at| *at > now).min();
    if let Some(next) = next_read.into_iter().chain(usage.redraw).min() {
        tx.wake_after(std::time::Duration::from_millis((next - now).max(0) as u64));
    }
    changed
}
