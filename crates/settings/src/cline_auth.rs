#![forbid(unsafe_code)]

//! Cline credential helpers — access-token normalization and the
//! `Authorization` header.
//!
//! Real-Rust port of the two ported exports of 9router
//! `open-sse/shared/clineAuth.js` (`getClineAccessToken`,
//! JS-semantics scaffold. Reference behavior: the JS wrapper at
//! `js/9router/open-sse/shared/clineAuth.js`.
//!
//! Semantics of [`cline_access_token`], in order:
//! 1. Non-string / empty-after-trim input → `""`.
//! 2. Input already prefixed `workos:` (case-insensitive) → returned
//!    **trimmed but otherwise unchanged** (original casing kept).
//! 3. Input matching the WorkOS JWT shape `^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+`
//!    → `"workos:"` + trimmed input.
//! 4. Anything else → the trimmed input.
//!
//! [`cline_authorization_header`] returns `""` for an empty access token,
//! else `"Bearer <access>"`.
//!
//! `buildClineHeaders` (the third JS export) stays not-wired — it reads
//! `package.json`, `process.platform`/`process.version` and merges caller
//! headers; none of that crosses a pure-function boundary.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **String-only API.** JS maps every non-string argument to `""`; the
//!   typed API takes `&str`, so callers pass `""` for absent/non-string
//!   tokens — observably identical because the JS result is `""` either
//!   way.
//! - **Trim.** Rust `str::trim` follows Unicode `White_Space`; JS `trim()`
//!   additionally removes `\uFEFF`. Only affects tokens wrapped in
//!   `\uFEFF`, which cannot be a real credential.
//!
//! ## Transition artifacts
//!
//! keep working during the JS→Rust transition. They contain the
//! JS-semantics engine and are slated for deletion — see the feature
//! comment in `Cargo.toml`.

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use std::sync::LazyLock;

/// WorkOS JWT shape: `eyJ` + base64url payload + `.` + base64url signature
/// head — same pattern as the JS original.
static RE_WORKOS_JWT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap());

/// Normalize a Cline access token.
///
/// Port of `getClineAccessToken` (`open-sse/shared/clineAuth.js`). Empty
/// input (including the `""` stand-in for JS non-string arguments) yields
/// `""`; `workos:`-prefixed and WorkOS-JWT inputs are normalized to the
/// `workos:` scheme; everything else is returned trimmed.
pub fn cline_access_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.to_lowercase().starts_with("workos:") {
        return trimmed.to_string();
    }
    if RE_WORKOS_JWT.is_match(trimmed) {
        return format!("workos:{trimmed}");
    }
    trimmed.to_string()
}

/// Build the `Authorization` header value for a Cline token.
///
/// Port of `getClineAuthorizationHeader` (`open-sse/shared/clineAuth.js`).
/// Returns `""` when the normalized access token is empty, else
/// `"Bearer <access>"`.
pub fn cline_authorization_header(token: &str) -> String {
    let access = cline_access_token(token);
    if access.is_empty() {
        String::new()
    } else {
        format!("Bearer {access}")
    }
}

// The Rust port of `open-sse/shared/clineAuth.js`.

use serde_json::Value;

fn as_js_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => {
            js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u).to_string())
        }
        _ => None,
    }
}

/// Port of `getClineAccessToken` (`open-sse/shared/clineAuth.js:5`).
pub fn get_cline_access_token_value(token: Value) -> Result<Value, String> {
    // JS: typeof token !== "string" → ""
    let Some(s) = as_js_string(&token) else {
        return Ok(Value::String(String::new()));
    };
    let trimmed = s.trim().to_string();
    if trimmed.is_empty() {
        return Ok(Value::String(String::new()));
    }
    if trimmed.to_lowercase().starts_with("workos:") {
        return Ok(Value::String(trimmed));
    }
    if RE_WORKOS_JWT.is_match(&trimmed) {
        return Ok(Value::String(format!("workos:{trimmed}")));
    }
    Ok(Value::String(trimmed))
}

/// Port of `getClineAuthorizationHeader` (`open-sse/shared/clineAuth.js:19`).
pub fn get_cline_authorization_header_value(token: Value) -> Result<Value, String> {
    let access = get_cline_access_token_value(token)?;
    let s = access.as_str().unwrap_or("");
    if s.is_empty() {
        Ok(Value::String(String::new()))
    } else {
        Ok(Value::String(format!("Bearer {s}")))
    }
}
