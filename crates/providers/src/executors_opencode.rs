#![forbid(unsafe_code)]

use serde_json::Value;

/// `MAX_SESSION_LENGTH = 256` (`opencode.js:23`).
pub const MAX_SESSION_LENGTH: usize = 256;

/// `hasValidOpencodeVersion(ua)` (`opencode.js:67`):
/// `^opencode/[a-z0-9-]+/(\d+)\.\d+\.\d+/[a-z0-9-]+$` (i) with
/// major ≥ 2.
pub fn has_valid_opencode_version(ua: &Value) -> bool {
    let Some(s) = ua.as_str() else {
        return false;
    };
    let lower = s.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("opencode/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let Some(channel) = parts.next() else {
        return false;
    };
    if channel.is_empty()
        || !channel
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    let Some(version) = parts.next() else {
        return false;
    };
    let Some(suffix) = parts.next() else {
        return false;
    };
    if parts.next().is_some()
        || suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    let mut v = version.split('.');
    let (major, minor, patch) = (v.next(), v.next(), v.next());
    if v.next().is_some() {
        return false;
    }
    let digits =
        |s: Option<&str>| s.is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()));
    if !digits(major) || !digits(minor) || !digits(patch) {
        return false;
    }
    // JS parseInt on a huge digit run can lose precision but the
    // >= 2 verdict only cares about the numeric prefix value.
    major.unwrap().trim_start_matches('0').len() > 1
        || major.unwrap().parse::<i64>().is_ok_and(|n| n >= 2)
}

/// `descendingTimeHex(time, counterValue)` (`opencode.js:95`):
/// `~((time * 0x1000 + counter) & (2^48 - 1))` as 12 hex chars.
pub fn descending_time_hex(time: u64, counter_value: u64) -> String {
    let masked = (time.wrapping_mul(0x1000).wrapping_add(counter_value)) & ((1u64 << 48) - 1);
    format!("{:012x}", !masked & ((1u64 << 48) - 1))
}

/// `OPENCODE_SESSION_RE = /^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$/`
/// (`opencode.js:27`).
pub fn is_opencode_session_id(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("ses_") else {
        return false;
    };
    let bytes = rest.as_bytes();
    if bytes.len() != 26 {
        return false;
    }
    bytes[..12]
        .iter()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && bytes[12..].iter().all(|b| b.is_ascii_alphanumeric())
}

/// `normalizeSession(value)` (`opencode.js:146`): trimmed string
/// of length ≤ 256 (JS UTF-16 units), else `None`.
pub fn normalize_session(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.encode_utf16().count() > MAX_SESSION_LENGTH {
        return None;
    }
    Some(trimmed.to_string())
}
