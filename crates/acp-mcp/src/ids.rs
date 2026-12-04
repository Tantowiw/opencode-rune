//! Ids as the bridge and OpenCode make them (`crates/acp-bridge/src/ids.rs`, ported from
//! `crates/opencode-kit/src/client/ids.rs`): a prefix, 12 hex digits of `ms * 0x1000 + counter`
//! (inverted for a session, so newer ones sort first) and 14 base62 characters. A delegation names
//! its own session and prompt: a create or prompt sent again with the same id is the same one (the
//! bridge answers it as it did), so a slow `session/new` never makes two sessions.

use std::sync::atomic::{AtomicU64, Ordering};

const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Wall time in milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    // This server is its own process: there is no fixture clock to honour.
    #[allow(clippy::disallowed_methods)]
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn fresh(prefix: &str, descending: bool) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst) % 0xfff + 1;
    let value = (now_ms().max(0) as u64).wrapping_mul(0x1000).wrapping_add(counter) & 0xffff_ffff_ffff;
    let value = if descending { !value & 0xffff_ffff_ffff } else { value };
    let mut random = [0u8; 14];
    // The OS has no randomness to give only when it is broken; the suffix is then the time's.
    if getrandom::getrandom(&mut random).is_err() {
        random = [counter as u8; 14];
    }
    let suffix: String = random.iter().map(|b| char::from(CHARS[usize::from(*b) % 62])).collect();
    format!("{prefix}_{value:012x}{suffix}")
}

/// A new `ses_` id.
pub fn session() -> String {
    fresh("ses", true)
}

/// A new `msg_` id (the prompt's).
pub fn message() -> String {
    fresh("msg", false)
}
