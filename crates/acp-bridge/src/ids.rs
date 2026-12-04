//! Ids and times as OpenCode makes them.
//!
//! The id format is ported from `crates/opencode-kit/src/client/ids.rs` (OpenCode's
//! `Identifier.ascending` / `Identifier.descending`): a prefix, 12 hex digits of
//! `ms * 0x1000 + counter` (its low 48 bits, inverted for descending ids) and 14 base62
//! characters. The app compares message ids as strings, so ids the bridge makes sort by time
//! with the ones the app makes. This crate doesn't depend on opencode-kit (a sibling at the same
//! layer), so the algorithm is copied, not shared.

use std::hash::{BuildHasher, Hasher};
use std::sync::{Mutex, PoisonError};

const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Wall time in milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    // The bridge is its own native process: there is no `AppEnv` or fixture clock to honour, and
    // OpenCode's server stamps its records with the wall clock too.
    #[allow(clippy::disallowed_methods)]
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A new ascending id (`msg`, `evt`, `per`, `call`, …) for now.
pub fn ascending(prefix: &str) -> String {
    fresh(prefix, now_ms().max(0) as u64, false)
}

/// A new `ses_` id (descending: newer sessions sort first), for a session the app didn't name.
pub fn session() -> String {
    fresh("ses", now_ms().max(0) as u64, true)
}

/// An ascending id stamped `ms` whose counter and suffix come from `seed`: the same message
/// gets the same id each time a replay rebuilds it (the app merges pages by id).
pub fn ascending_seeded(prefix: &str, ms: i64, seed: u64) -> String {
    let counter = seed % 0xfff + 1;
    let value = (ms.max(0) as u64).wrapping_mul(0x1000).wrapping_add(counter) & 0xffff_ffff_ffff;
    let mut out = format!("{prefix}_{value:012x}");
    let mut r = mix(seed);
    for k in 0..14 {
        if k == 7 {
            r = mix(r ^ seed);
        }
        out.push(CHARS[(r % 62) as usize] as char);
        r /= 62;
    }
    out
}

/// The shared suffix of a pair of ids: an `idle` message `msg_X` and the `session.execution.*`
/// event `evt_X` that closes the same run. The app turns an execution event's id into the idle
/// notice's (`evt_` → `msg_`, `crates/opencode-kit/src/model/notice.rs:286-293`), so the page and
/// the stream name one notice.
pub fn pair() -> (String, String) {
    let suffix = fresh("", now_ms().max(0) as u64, false);
    let suffix = suffix.trim_start_matches('_');
    (format!("msg_{suffix}"), format!("evt_{suffix}"))
}

/// A deterministic `ses_` id for an agent session the app didn't create (decision R1): the time
/// is the agent's creation time, the counter and suffix come from a hash of the agent's id, so a
/// session keeps its id across restarts even without the saved map.
pub fn session_for(acp: &str, created_ms: i64) -> String {
    let hash = fnv1a(acp.as_bytes(), 0);
    let counter = hash % 0xfff + 1;
    let value = !((created_ms.max(0) as u64).wrapping_mul(0x1000).wrapping_add(counter)) & 0xffff_ffff_ffff;
    let mut out = format!("ses_{value:012x}");
    let mut r = mix(hash);
    for k in 0..14 {
        if k == 7 {
            r = mix(r ^ hash);
        }
        out.push(CHARS[(r % 62) as usize] as char);
        r /= 62;
    }
    out
}

/// A 40-hex project id for a canonical directory (stable across runs).
pub fn project_id(canonical: &str) -> String {
    let b = canonical.as_bytes();
    format!("{:016x}{:016x}{:08x}", fnv1a(b, 1), fnv1a(b, 2), fnv1a(b, 3) as u32)
}

/// FNV-1a over `bytes`, seeded so one input gives independent words.
pub fn fnv1a(bytes: &[u8], seed: u64) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// splitmix64's finaliser: spreads a hash's bits.
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// `id_at` of `crates/opencode-kit/src/client/ids.rs`, unchanged.
fn fresh(prefix: &str, ms: u64, descending: bool) -> String {
    static LAST: Mutex<(u64, u64)> = Mutex::new((0, 0));
    let counter = {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if last.0 != ms {
            *last = (ms, 0);
        }
        last.1 += 1;
        last.1
    };
    let mut value = ms.wrapping_mul(0x1000).wrapping_add(counter);
    if descending {
        value = !value;
    }
    let value = value & 0xffff_ffff_ffff;
    let mut out = format!("{prefix}_{value:012x}");
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(value);
    let mut r = h.finish();
    for k in 0..14 {
        if k == 7 {
            h.write_u64(r);
            r = h.finish();
        }
        out.push(CHARS[(r % 62) as usize] as char);
        r /= 62;
    }
    out
}

/// The time a UUIDv7 session id was made (omp's ids are UUIDv7: their first 48 bits are the
/// milliseconds since the epoch, RFC 9562 §5.7); `None` for any other id.
pub fn uuid7_ms(id: &str) -> Option<i64> {
    // 8-4-4-4-12 hex digits, version 7, variant 10xx, and a time no later than a day from now.
    let groups: Vec<&str> = id.split('-').collect();
    let shaped = groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12]) && groups.iter().all(|g| g.chars().all(|c| c.is_ascii_hexdigit()));
    if !shaped || !groups[2].starts_with('7') || !groups[3].starts_with(['8', '9', 'a', 'b', 'A', 'B']) {
        return None;
    }
    let ms = i64::from_str_radix(&format!("{}{}", groups[0], groups[1]), 16).ok()?;
    (ms <= now_ms() + 86_400_000).then_some(ms)
}

/// An RFC 3339 time (`2026-12-04T03:03:08+00:00`, `2026-12-04T03:02:55.000Z`, fractions of any
/// length) in milliseconds since the epoch.
pub fn parse_iso_ms(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let s = text.get(from..from + len)?;
        s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse().ok()).flatten()
    };
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let mut i = 19;
    let mut millis = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let frac = text.get(start..i)?;
        let padded: String = frac.chars().chain(std::iter::repeat('0')).take(3).collect();
        millis = padded.parse().ok()?;
    }
    let offset_min = match b.get(i) {
        Some(b'Z' | b'z') | None => 0,
        Some(sign @ (b'+' | b'-')) => {
            let (h, m) = (num(i + 1, 2)?, num(i + 4, 2)?);
            let total = h * 60 + m;
            if *sign == b'+' { total } else { -total }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_min * 60;
    Some(seconds * 1000 + millis)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
