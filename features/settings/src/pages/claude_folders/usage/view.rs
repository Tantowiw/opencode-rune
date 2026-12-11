//! The Claude Agent usage section on Settings › Providers: a card per login folder, in the
//! accounts menu's order. FORK-ONLY (see [`super`]); its words are English, not locale keys
//! (`scripts/tables-check.sh` wants every key in every locale), but for the ones Desktop's own
//! usage views already have (`usage.go.window.*`, `usage.go.resetsIn`, `usage.duration.*`).

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{badge, status_row};
use rune::{Color, El, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant};
use rune_theme_opencode::icons as ic;

use super::{Failure, Kind, Limit, Severity, Shown, State, Usage};
use crate::host::SettingsHost;
use crate::pages::claude_folders::Row;
use crate::pages::{NAME, catalog};

const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const PERCENT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0).features("\"tnum\", \"lnum\"");
const HEADLINE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).features("\"tnum\", \"lnum\"");
const AVATAR: f32 = 28.0;
/// The usage track: Desktop's usage dialog draws its `Track` 8 tall on `layer-03`
/// (`usage/dialog.tsx`, as `go_meter::track` in session-view); a card row has room for 6.
const TRACK_H: f32 = 6.0;

const EXPIRED: &str = "Login expired — use this account once (any Claude Agent message or `claude` in that folder) to refresh it.";

/// The section, under Connected: its title and refresh button over one card of folders.
pub fn section<H: SettingsHost + 'static>(s: &H, p: &Pal, rows: &[Row]) -> El {
    let now = s.now_ms();
    let usage = &s.settings_pages().claude_folders.usage;
    let cards: Vec<El> = rows.iter().map(|r| card(p, now, r, usage.get(&r.dir))).collect();
    let refresh = IconButton::new(&ic::REFRESH)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Refresh usage")
        .help("Refresh usage")
        .on_press_tx(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            super::refresh_shown(s);
        })
        .build(kit(p))
        .key("settings-claude-usage-refresh");
    let title = row().key("settings-claude-usage-title").w_full().gap(8.0).center_y().child(text("Claude Agent usage").font(NAME).color(p.text)).child(spacer()).child(refresh);
    col().key("claude-usage-section").w_full().gap(8.0).child(title).child(catalog(p, "claude-usage", cards))
}

fn card(p: &Pal, now: i64, r: &Row, state: &State) -> El {
    // The default folder is named by the server's credential; without one, by its path.
    let title = if r.label.trim().is_empty() { r.dir.clone() } else { r.label.clone() };
    let initial: String = title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let avatar = el().key("avatar").size(AVATAR, AVATAR).radius(AVATAR / 2.0).fill(p.layer3).center().child(text(initial).font(NAME).color(p.text)).a11y_hidden();
    let shown = state.usage();
    let mut name = row().gap(8.0).shrink().min_w(0.0).center_y().child(text(title).font(NAME).color(p.text).truncate());
    if r.checked {
        name = name.child(badge(p, t!("rune.settings.workspaces.active")));
    }
    let plan = shown.and_then(|s| s.usage.plan.clone());
    let who = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(name).children(plan.map(|plan| text(plan).font(SMALL).color(p.muted)));
    let lead = shown.and_then(|s| s.usage.headline()).map(|l| {
        let when = l.resets_at.map_or_else(|| label(&l.kind), |at| format!("{} · {}", label(&l.kind), resets(at, now)));
        col().key("headline").items_end().gap(2.0).child(text(format!("{}%", l.shown)).font(HEADLINE).color(ink(p, l))).child(text(when).font(SMALL).color(p.faint))
    });
    let header = row().key("header").w_full().gap(12.0).center_y().child(avatar).child(who).children(lead);
    let mut block = col().key(format!("settings-claude-usage-{}", r.dir)).w_full().py(16.0).gap(12.0).child(header);
    if let Some(shown) = shown {
        block = block.children(summary(p, &shown.usage)).child(details(p, now, &shown.usage));
    }
    block.child(status(p, now, state))
}

/// The line under a card: how fresh it is, or why it isn't.
fn status(p: &Pal, now: i64, state: &State) -> El {
    let faint = |words: String| text(words).key("status").font(SMALL).color(p.faint).wrap();
    match state {
        State::Idle | State::Fetching { prev: None } => status_row(p, "status", "Loading usage…"),
        State::Fetching { prev: Some(_) } => faint("Updating…".to_owned()),
        State::Shown(Shown { at, .. }) => faint(updated(now, *at)),
        State::Failed { why, prev, at } => {
            let at = *at;
            let words = match why {
                Failure::NotSignedIn => "Not signed in".to_owned(),
                Failure::Expired => EXPIRED.to_owned(),
                Failure::Limited { wait_ms } => {
                    let left = (at + wait_ms - now).max(0);
                    format!("Anthropic is limiting how often usage is read; it reads again in {}", wait_words(left))
                }
                Failure::Other(message) => message.clone(),
            };
            let words = match prev {
                Some(Shown { at, .. }) => format!("{words} · {}", updated(now, *at)),
                None => words,
            };
            let color = if *why == Failure::NotSignedIn { p.muted } else { p.warning };
            text(words).key("status").role("status").font(SMALL).color(color).wrap()
        }
    }
}

/// How long is left of a wait: `4 min`, or `under a minute`.
fn wait_words(ms: i64) -> String {
    match (ms + 59_999) / 60_000 {
        0 | 1 => "under a minute".to_owned(),
        n => format!("{n} min"),
    }
}

/// `5-hour 3%   Fable 15%`: every limit but the headline.
fn summary(p: &Pal, usage: &Usage) -> Option<El> {
    let head = usage.headline();
    let rest: Vec<&Limit> = usage.limits.iter().filter(|l| Some(*l) != head).collect();
    (!rest.is_empty()).then(|| {
        row().key("summary").w_full().gap(16.0).wrap().children(rest.into_iter().enumerate().map(|(at, l)| {
            row().key(format!("s-{at}")).gap(4.0).child(text(short(&l.kind)).font(SMALL).color(p.muted)).child(text(format!("{}%", l.shown)).font(PERCENT).color(ink(p, l)))
        }))
    })
}

/// A row per limit: its name and percent over its track and reset.
fn details(p: &Pal, now: i64, usage: &Usage) -> El {
    col().key("details").w_full().gap(10.0).children(usage.limits.iter().enumerate().map(|(at, l)| {
        let name = label(&l.kind);
        col()
            .key(format!("d-{at}"))
            .w_full()
            .gap(4.0)
            .child(row().w_full().gap(8.0).center_y().child(text(name.clone()).font(SMALL).color(p.text).shrink().min_w(0.0).truncate()).child(spacer()).child(text(format!("{}%", l.shown)).font(PERCENT).color(ink(p, l))))
            .child(track(p, l, &name))
            .children(l.resets_at.map(|at| text(resets(at, now)).font(SMALL).color(p.faint)))
    }))
}

fn track(p: &Pal, l: &Limit, name: &str) -> El {
    let frac = l.fraction.clamp(0.0, 1.0);
    let fill = match l.severity {
        Severity::Limited => p.v2.danger.fg,
        Severity::Warning => p.warning,
        Severity::Normal => p.v2.bg_inverse,
    };
    el().key("track")
        .role("progressbar")
        .label(name.to_owned())
        .range_value((frac * 1e4).round() / 1e4, 0.0, 1.0)
        .a11y_value(format!("{}%", l.shown))
        .w_full()
        .h(TRACK_H)
        .radius(TRACK_H / 2.0)
        .fill(p.layer3)
        .clip_rounded(TRACK_H / 2.0)
        .child(el().key("fill").h_full().w_frac(frac as f32).fill(fill))
}

fn ink(p: &Pal, l: &Limit) -> Color {
    match l.severity {
        Severity::Limited => p.v2.danger.fg,
        Severity::Warning => p.warning,
        Severity::Normal => p.text,
    }
}

/// `5-hour`, `Weekly`, `Weekly · Fable`.
fn label(kind: &Kind) -> String {
    match kind {
        Kind::Session => t!("usage.go.window.rolling").to_owned(),
        Kind::Weekly => t!("usage.go.window.weekly").to_owned(),
        Kind::Scoped(name) => format!("{} · {name}", t!("usage.go.window.weekly")),
        Kind::Other(name) => name.clone(),
    }
}

/// `5-hour`, `Weekly`, `Fable`.
fn short(kind: &Kind) -> String {
    match kind {
        Kind::Scoped(name) | Kind::Other(name) => name.clone(),
        kind => label(kind),
    }
}

/// `Resets in 5d 3h` (`format.duration`, `usage/format.ts`, as session-view's `go_meter`).
fn resets(at: i64, now: i64) -> String {
    let minutes = (at - now).div_euclid(60_000).max(1);
    let duration = if minutes >= 1_440 {
        t!("usage.duration.days", days = minutes / 1_440, hours = (minutes % 1_440) / 60)
    } else if minutes >= 60 {
        t!("usage.duration.hours", hours = minutes / 60, minutes = minutes % 60)
    } else {
        t!("usage.duration.minutes", minutes = minutes)
    };
    t!("usage.go.resetsIn", duration = duration)
}

fn updated(now: i64, at: i64) -> String {
    match (now - at).div_euclid(60_000) {
        ..=0 => "Updated just now".to_owned(),
        m @ 1..=59 => format!("Updated {m} min ago"),
        m => format!("Updated {}h ago", m / 60),
    }
}
