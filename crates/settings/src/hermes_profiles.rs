#![forbid(unsafe_code)]

//! Pure cores ported from
//! `src/app/api/cli-tools/hermes-settings/hermesProfiles.js`
//! (identity-file set + profile-name regex — the same constants
//! the `hermes-settings` crate delegates for the path helpers);
//! filesystem discovery stays JS.

use serde_json::{Value, json};

/// `IDENTITY_FILES` (`hermesProfiles.js:42`): a directory counts
/// as a profile only when it carries one of these.
pub const IDENTITY_FILES: &[&str] = &[
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];

/// `PROFILE_NAME_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/`
/// (`hermesProfiles.js:41`).
pub fn is_valid_profile_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    name.len() <= 64 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Whether a directory listing carries an identity file
/// (`isProfileHome` predicate, fs side stays JS).
pub fn has_identity_file(entries: &[String]) -> bool {
    entries.iter().any(|e| IDENTITY_FILES.contains(&e.as_str()))
}

/// Error body (`hermes-profiles/route.js:16`).
pub fn error_body() -> Value {
    json!({"error": "Failed to list hermes profiles"})
}

/// GET handler (`hermes-profiles/route.js:9`): defers to
/// `crate::hermes::list_profiles`, whose root defaults to `~/.hermes`.
pub async fn get() -> Result<Value, String> {
    let root = std::env::var("HERMES_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .map(Value::String)
        .unwrap_or(Value::Null);
    let profiles = crate::hermes::list_profiles(root).await?;
    Ok(json!({"profiles": profiles}))
}
