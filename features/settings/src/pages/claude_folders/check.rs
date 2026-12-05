//! Asking `claude` who is signed in to a login folder (`claude auth status`, read-only).
//!
//! FORK-ONLY (see [`super`]): the second-account steps in
//! <https://opencode.ai/docs/claude-agent> ("Use a second Claude account") sign a new folder in with
//! `CLAUDE_CONFIG_DIR="$HOME/.claude-2" claude auth login`; this is how Add account learns that the
//! person did, and whether it is a different account from the default folder's.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::config;

/// `claude auth status` answers in well under a second; a stuck one is killed after this.
const LIMIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(80);

/// Who is signed in to a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub email: Option<String>,
    /// `subscriptionType` (`max`, `pro`, …).
    pub plan: Option<String>,
}

/// What the check found for the folder being added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    NotSignedIn,
    /// Signed in to the same account as the default folder.
    SameAccount(Account),
    SignedIn(Account),
}

/// `claude auth status` for `dir` (`None`: the default folder). `Ok(None)`: not signed in.
fn status(dir: Option<&str>) -> Result<Option<Account>, String> {
    let mut cmd = Command::new("claude");
    cmd.args(["auth", "status", "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(env) = crate::host::login_env() {
        cmd.env_clear().envs(env);
    }
    // The default folder must really be the default, whatever this process was started with.
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    if let Some(dir) = dir {
        // `claude` doesn't expand `~` in the variable.
        cmd.env("CLAUDE_CONFIG_DIR", config::expand(dir));
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "Couldn't find `claude`. Install Claude Code, then check again.".to_owned()
        } else {
            format!("Couldn't run `claude`: {e}")
        }
    })?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < LIMIT => rune::task::sleep(POLL),
            Ok(None) => {
                child.kill().ok();
                child.wait().ok();
                return Err("`claude auth status` didn't answer in time.".to_owned());
            }
            Err(e) => return Err(format!("Couldn't run `claude`: {e}")),
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_string(&mut out).ok();
    }
    parse(&out).ok_or_else(|| "`claude auth status` gave an answer this app doesn't understand.".to_owned())
}

/// `{"loggedIn": true, "email": …, "subscriptionType": …}`; `Some(None)` is a clean "not signed in".
fn parse(out: &str) -> Option<Option<Account>> {
    let v: serde_json::Value = serde_json::from_str(out.trim()).ok()?;
    let text = |key: &str| v[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(v["loggedIn"].as_bool()?.then(|| Account { email: text("email"), plan: text("subscriptionType") }))
}

/// Whether `folder` is signed in, and as someone other than the default folder. Off the UI thread.
pub fn verify(dir: &str) -> Result<Verdict, String> {
    let Some(account) = status(Some(dir))? else { return Ok(Verdict::NotSignedIn) };
    // A default folder that can't be read doesn't stop a folder from being added.
    let default = status(None).ok().flatten();
    let same = match (&account.email, default.as_ref().and_then(|d| d.email.as_ref())) {
        (Some(a), Some(d)) => a.eq_ignore_ascii_case(d),
        _ => false,
    };
    Ok(if same { Verdict::SameAccount(account) } else { Verdict::SignedIn(account) })
}

/// Whether `dir` already holds a Claude sign-in (a credentials file, or an account in its
/// `.claude.json`), so a new account is never proposed on top of it. The macOS keychain isn't
/// looked at: a folder signed in only there still has `.claude.json`.
pub fn has_login(dir: &str) -> bool {
    let path = std::path::PathBuf::from(config::expand(dir));
    if path.join(".credentials.json").is_file() {
        return true;
    }
    std::fs::read_to_string(path.join(".claude.json")).is_ok_and(|text| text.contains("\"oauthAccount\""))
}
