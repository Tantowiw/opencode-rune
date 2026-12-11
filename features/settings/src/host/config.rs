//! Process-wide build metadata for the settings crate, registered once by the host binary.

use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Process-wide configuration registered once at startup by the host binary.
#[derive(Clone, Copy)]
pub struct SettingsConfig {
    pub build_channel: &'static str,
    pub build_version: &'static str,
    /// The user's login-shell environment (a GUI launch's `PATH` lacks `~/.local/bin`); `None`
    /// where there is none. Called off the UI thread: the first call may probe the login shell.
    /// Fork-only: Settings › Providers runs `claude auth status` with it (`pages/claude_folders`).
    pub login_env: fn() -> Option<BTreeMap<String, String>>,
}

fn no_login_env() -> Option<BTreeMap<String, String>> {
    None
}

const DEFAULT_CONFIG: SettingsConfig = SettingsConfig {
    build_channel: "local",
    build_version: "0.0.0",
    login_env: no_login_env,
};

/// See [`SettingsConfig::login_env`].
pub fn login_env() -> Option<BTreeMap<String, String>> {
    (CONFIG.get().map_or(DEFAULT_CONFIG.login_env, |c| c.login_env))()
}

static CONFIG: OnceLock<SettingsConfig> = OnceLock::new();

/// Registers the host's build channel and version fallback.
/// Call once at startup before reading build metadata.
pub fn configure(config: SettingsConfig) {
    CONFIG.set(config).ok();
}

pub fn build_channel() -> &'static str {
    CONFIG.get().map_or(DEFAULT_CONFIG.build_channel, |c| c.build_channel)
}

pub fn build_version() -> &'static str {
    CONFIG.get().map_or(DEFAULT_CONFIG.build_version, |c| c.build_version)
}
