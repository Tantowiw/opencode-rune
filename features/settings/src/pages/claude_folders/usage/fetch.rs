//! Reading one Claude login folder's plan usage, off the UI thread. Read-only: the folder's OAuth
//! token is read where Claude Code keeps it, sent once to the usage endpoint and dropped; it is
//! never logged, stored, shown, refreshed or written back.
//!
//! FORK-ONLY (see [`super`]). `GET https://api.anthropic.com/api/oauth/usage` is where Claude
//! Code's own `/usage` reads the plan's limits from. It is undocumented, so every field is read
//! defensively: a limit of a kind this app doesn't know is still shown, by its own name.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{Failure, Kind, Limit, Severity, Usage};
use crate::pages::claude_folders::config::{self, DEFAULT_DIR};

const URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// The header Claude Code sends with an OAuth token to Anthropic's API.
const BETA: &str = "oauth-2025-04-20";
const TIMEOUT: Duration = Duration::from_secs(15);
/// `security` answers at once; a keychain that waits on a dialog is given up on.
const KEYCHAIN_LIMIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(40);

/// A folder's sign-in. Not `Debug`: the token never reaches a log.
struct Login {
    token: String,
    /// Epoch ms.
    expires_at: Option<i64>,
    plan: Option<String>,
}

/// `dir`'s usage, as of `now_ms`.
pub fn run(dir: &str, now_ms: i64) -> Result<Usage, Failure> {
    let login = login(dir)?;
    if login.expires_at.is_some_and(|at| at <= now_ms) {
        return Err(Failure::Expired);
    }
    let agent: ureq::Agent = net_trust::build_agent(net_trust::agent_config().timeout_global(Some(TIMEOUT)).http_status_as_error(false).build());
    let mut resp = agent
        .get(URL)
        .header("Authorization", format!("Bearer {}", login.token))
        .header("anthropic-beta", BETA)
        .call()
        .map_err(|e| Failure::Other(format!("Couldn't reach Anthropic: {e}")))?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(Failure::Expired);
    }
    if status == 429 {
        // `Retry-After` in seconds when Anthropic names one, else a few minutes; never under a minute or over an hour.
        let secs = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<i64>().ok());
        let wait_ms = secs.map_or(super::LIMITED_MS, |s| s.saturating_mul(1000)).clamp(60_000, 3_600_000);
        return Err(Failure::Limited { wait_ms });
    }
    if !(200..300).contains(&status) {
        return Err(Failure::Other(format!("Anthropic answered {status}")));
    }
    let body = resp.body_mut().with_config().limit(4 << 20).read_to_string().map_err(|e| Failure::Other(format!("Couldn't read the answer: {e}")))?;
    let v: Value = serde_json::from_str(&body).map_err(|_| Failure::Other("Anthropic gave an answer this app doesn't understand".to_owned()))?;
    let limits = parse(&v);
    if limits.is_empty() {
        return Err(Failure::Other("No limits in Anthropic's answer".to_owned()));
    }
    Ok(Usage { plan: login.plan, limits })
}

/// The folder's sign-in: the macOS keychain item Claude Code keeps for it, else the folder's
/// `.credentials.json` (where Claude Code keeps it on Linux and Windows).
fn login(dir: &str) -> Result<Login, Failure> {
    let home = config::home();
    let path = config::identity(dir, home.as_deref());
    let default = path == config::identity(DEFAULT_DIR, home.as_deref());
    if cfg!(target_os = "macos")
        && let Some(secret) = keychain(&service(&path, default))?
    {
        return parse_login(&secret);
    }
    match std::fs::read_to_string(std::path::Path::new(&path).join(".credentials.json")) {
        Ok(text) => parse_login(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Failure::NotSignedIn),
        Err(e) => Err(Failure::Other(format!("Couldn't read the folder's sign-in: {e}"))),
    }
}

/// Claude Code's keychain service for a folder: `Claude Code-credentials` for the default one
/// (no `CLAUDE_CONFIG_DIR`), else suffixed with the first 8 hex digits of the SHA-256 of the
/// folder's absolute path.
fn service(path: &str, default: bool) -> String {
    if default {
        return "Claude Code-credentials".to_owned();
    }
    let digest = Sha256::digest(path.as_bytes());
    let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("Claude Code-credentials-{hex}")
}

/// The keychain item's secret, `None` when there is none. Reads only (`find-generic-password`).
fn keychain(service: &str) -> Result<Option<String>, Failure> {
    let mut child = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Failure::Other(format!("Couldn't read the keychain: {e}")))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < KEYCHAIN_LIMIT => rune::task::sleep(POLL),
            Ok(None) => {
                child.kill().ok();
                child.wait().ok();
                return Err(Failure::Other("The keychain didn't answer in time".to_owned()));
            }
            Err(e) => return Err(Failure::Other(format!("Couldn't read the keychain: {e}"))),
        }
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_string(&mut out).ok();
    }
    // 44: no such item.
    Ok(status.success().then_some(out).filter(|s| !s.trim().is_empty()))
}

/// `{"claudeAiOauth": {"accessToken", "expiresAt", "subscriptionType", …}}`.
fn parse_login(text: &str) -> Result<Login, Failure> {
    let v: Value = serde_json::from_str(text.trim()).map_err(|_| Failure::Other("The folder's sign-in isn't in a form this app knows".to_owned()))?;
    let oauth = &v["claudeAiOauth"];
    let token = oauth["accessToken"].as_str().filter(|t| !t.is_empty()).ok_or(Failure::NotSignedIn)?.to_owned();
    let expires_at = oauth["expiresAt"].as_i64().or_else(|| oauth["expiresAt"].as_f64().map(|f| f as i64));
    let plan = oauth["subscriptionType"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(title_case);
    Ok(Login { token, expires_at, plan })
}

/// `team` → `Team`, `claude_max` → `Claude max`.
fn title_case(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// The answer's `limits` (`[{kind, group, percent, percent_precise, severity, resets_at, scope}]`),
/// else the older `five_hour` / `seven_day*` windows (`{utilization, resets_at}`).
fn parse(v: &Value) -> Vec<Limit> {
    match v["limits"].as_array() {
        Some(list) if !list.is_empty() => list.iter().filter_map(limit).collect(),
        _ => windows(v),
    }
}

fn limit(e: &Value) -> Option<Limit> {
    let kind = e["kind"].as_str().unwrap_or_default();
    let precise = e["percent_precise"].as_f64();
    let percent = e["percent"].as_f64().or(precise)?;
    let scope = scope(&e["scope"]);
    let kind = match (kind, scope) {
        ("session", None) => Kind::Session,
        ("weekly_all", None) => Kind::Weekly,
        (k, Some(scope)) if k.starts_with("weekly") || e["group"] == "weekly" => Kind::Scoped(scope),
        (k, scope) => {
            let name = title_case(if k.is_empty() { "limit" } else { k });
            Kind::Other(scope.map_or_else(|| name.clone(), |s| format!("{name} · {s}")))
        }
    };
    let severity = match e["severity"].as_str() {
        _ if percent >= 100.0 => Severity::Limited,
        None | Some("normal" | "") => Severity::Normal,
        Some("limited" | "exceeded" | "blocked" | "critical" | "error") => Severity::Limited,
        Some(_) => Severity::Warning,
    };
    Some(Limit { kind, shown: percent.round() as i64, fraction: precise.unwrap_or(percent) / 100.0, resets_at: e["resets_at"].as_str().and_then(parse_iso), severity })
}

/// A scoped limit's name: its model's (`{"model": {"display_name": "Fable"}}`) or surface's.
fn scope(s: &Value) -> Option<String> {
    let name = |v: &Value| v.as_str().or_else(|| v["display_name"].as_str()).or_else(|| v["id"].as_str()).map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    if s.is_null() {
        return None;
    }
    name(&s["model"]).or_else(|| name(&s["surface"])).or_else(|| name(s))
}

fn windows(v: &Value) -> Vec<Limit> {
    let known = [("five_hour", Kind::Session), ("seven_day", Kind::Weekly), ("seven_day_opus", Kind::Scoped("Opus".to_owned())), ("seven_day_sonnet", Kind::Scoped("Sonnet".to_owned()))];
    known
        .into_iter()
        .filter_map(|(field, kind)| {
            let w = &v[field];
            let percent = w["utilization"].as_f64()?;
            let severity = if percent >= 100.0 { Severity::Limited } else { Severity::Normal };
            Some(Limit { kind, shown: percent.round() as i64, fraction: w["utilization_precise"].as_f64().unwrap_or(percent) / 100.0, resets_at: w["resets_at"].as_str().and_then(parse_iso), severity })
        })
        .collect()
}

/// `2026-12-05T14:29:59.688067+00:00` (or `Z`) in epoch ms.
fn parse_iso(t: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let mut rest = t.get(19..)?;
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest {
        "Z" | "z" | "" => 0,
        o => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            let hm = o.get(1..)?;
            let (oh, om) = hm.split_once(':').unwrap_or((hm.get(..2)?, hm.get(2..).unwrap_or("0")));
            sign * (oh.parse::<i64>().ok()? * 60 + om.parse::<i64>().ok()?) * 60
        }
    };
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some((days * 86_400 + h * 3600 + mi * 60 + sec - offset) * 1000)
}
