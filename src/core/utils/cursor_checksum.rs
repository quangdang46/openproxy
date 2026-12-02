//! Port of `open-sse/utils/cursorChecksum.js`.
//!
//! Generates the `x-cursor-checksum` header used for Cursor API auth, plus
//! the surrounding header bundle. Implements the "Jyh cipher" from the
//! upstream Cursor IDE: a small XOR + base64 obfuscation over a downscaled
//! timestamp.
//!
//! The hash/session/checksum primitives delegate to the
//! `cursor-checksum` crate — the rust-anything port verified against 444
//! recorded oracle cases — via `cursor_checksum::port::*`. `Date.now()` is
//! supplied explicitly as the `now` argument, matching the JS original's
//! `generateCursorChecksum(machineId, Date.now())` signature.
//!
//! INTENTIONAL_CHANGE: the previous hand-port applied `>> 40`/`>> 32` as
//! 48-bit shifts on a u64, producing two leading zero bytes. JS `>>` first
//! coerces to int32 and masks the shift count to 5 bits, so `t >> 40` is
//! `t >> 8` — the crate reproduces the real JS byte layout (and its
//! negative-timestamp arithmetic-shift edge cases). Checksums generated
//! before this change differ from upstream; after it they match 9router.

use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// SHA-256 over `input + salt`, hex-encoded (64 chars).
/// Delegates to `cursor_checksum::port::generate_hashed_64_hex`.
pub fn generate_hashed64_hex(input: &str, salt: &str) -> String {
    cursor_checksum::port::generate_hashed_64_hex(
        &Value::String(input.to_string()),
        &Value::String(salt.to_string()),
    )
    .ok()
    .and_then(|v| v.as_str().map(String::from))
    .unwrap_or_default()
}

/// UUID v5 of `auth_token` under the DNS namespace.
/// Delegates to `cursor_checksum::port::generate_session_id`.
pub fn generate_session_id(auth_token: &str) -> String {
    cursor_checksum::port::generate_session_id(&Value::String(auth_token.to_string()))
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// Generate the Cursor checksum — `generateCursorChecksum(machineId, now)`.
/// Delegates to `cursor_checksum::port::generate_cursor_checksum`.
pub fn generate_cursor_checksum(machine_id: &str) -> String {
    cursor_checksum::port::generate_cursor_checksum(
        &Value::String(machine_id.to_string()),
        &Value::from(now_ms()),
    )
    .ok()
    .and_then(|v| v.as_str().map(String::from))
    .unwrap_or_default()
}

/// Bundle of headers Cursor API expects on a chat request.
#[derive(Debug, Clone)]
pub struct CursorHeaders {
    pub authorization: String,
    pub session_id: String,
    pub client_key: String,
    pub checksum: String,
    pub machine_id: String,
    pub os: &'static str,
    pub arch: &'static str,
    pub ghost_mode: bool,
}

/// Build the headers Cursor API expects on a chat request. Matches
/// `buildCursorHeaders` in 9router. If `machine_id` is `None` it is
/// derived deterministically from the cleaned token.
pub fn build_cursor_headers(
    access_token: &str,
    machine_id: Option<&str>,
    ghost_mode: bool,
) -> CursorHeaders {
    let clean_token = match access_token.split_once("::") {
        Some((_, after)) => after,
        None => access_token,
    };

    let effective_machine_id = match machine_id {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => generate_hashed64_hex(clean_token, "machineId"),
    };

    let session_id = generate_session_id(clean_token);
    let client_key = generate_hashed64_hex(clean_token, "");
    let checksum = generate_cursor_checksum(&effective_machine_id);

    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        _ => "x64",
    };

    CursorHeaders {
        authorization: format!("Bearer {clean_token}"),
        session_id,
        client_key,
        checksum,
        machine_id: effective_machine_id,
        os,
        arch,
        ghost_mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashed64_is_deterministic() {
        let a = generate_hashed64_hex("token", "salt");
        let b = generate_hashed64_hex("token", "salt");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
        assert_ne!(a, generate_hashed64_hex("token", "different-salt"));
    }

    #[test]
    fn session_id_is_uuid_v5_dns() {
        let id = generate_session_id("my-token");
        assert_eq!(id.len(), 36);
        // v5 → version nibble is 5
        assert_eq!(id.as_bytes()[14], b'5');
    }

    #[test]
    fn checksum_appends_machine_id() {
        let cs = generate_cursor_checksum("MID-XYZ");
        assert!(cs.ends_with("MID-XYZ"));
    }

    #[test]
    fn build_cursor_headers_strips_token_prefix() {
        let h = build_cursor_headers("ID::abc123", None, true);
        assert_eq!(h.authorization, "Bearer abc123");
        assert!(h.machine_id.len() == 64);
    }
}
