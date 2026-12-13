#![forbid(unsafe_code)]

//! Gemini cookie normalization — `normalizeGeminiCookieInput` /
//! `normalizeGeminiValidationCookie`.
//!
//! Real-Rust port of `open-sse/utils/geminiCookies.js`, migrated off the
//! wrapper at `js/9router/open-sse/utils/geminiCookies.js` (which
//! delegates both exports here).
//!
//! Semantics, mirroring the recorded JS original:
//! - `raw` is `raw.trim()`ed first — JS `trim` whitespace set (incl.
//!   U+FEFF, excl. U+0085). Empty → `""` / `None`.
//! - If the trimmed text parses as a JSON **object** (it must start
//!   with `{`; a parse failure yields no pairs), its `cookies` member
//!   (when truthy and an object) — else the object itself — is walked
//!   with `Object.entries` ordering: canonical array-index keys
//!   ascending, then remaining keys in insertion order. String values
//!   with non-blank trimmed content become `name=value` pairs joined
//!   by `"; "` (value trimmed, name verbatim). A non-empty join wins.
//! - Otherwise text containing `=` is returned verbatim; bare tokens
//!   become `{cookieName}={token}` with `cookieName` defaulting to
//!   `__Secure-1PSID`.
//! - `normalize_gemini_validation_cookie` additionally strips a pasted
//!   `Cookie:` header prefix (ASCII case-insensitive + JS `\s*`), then
//!   requires a `__Secure-1PSID=` pair (case-insensitive) with a
//!   non-blank value — else `None` (JS `null`).
//!
//! API; `tests/unit.rs` covers the domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`&str` input.** JS `raw.trim()` throws `TypeError` for
//!   non-strings (numbers, booleans, `null`/`undefined`, plain objects,
//!   arrays) — 219 of the 275 recorded cases are exactly those throws.
//!   The typed API cannot express them; the harness skips and counts
//!   them. Lone-surrogate strings are likewise unrepresentable in Rust
//!   `String`.
//! - **`cookieName` coercion.** JS interpolates `${cookieName}` — a
//!   non-string truthy value stringifies (`null` → `"null"`); the typed
//!   `Option<&str>` covers string/`undefined` only.
//! - **Wire-marker objects** inside JSON text cannot occur (the text is
//!   parsed by `serde_json`); marker args are skipped in replay.
//! - **`undefined` cookieName** maps to `None` → default name, matching
//!   the JS default parameter.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/geminiCookies.js` keep working during the
//! JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

/// Default cookie name — `__Secure-1PSID`.
pub const DEFAULT_COOKIE_NAME: &str = "__Secure-1PSID";

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator. Unlike
/// Rust's `char::is_whitespace`, JS trims U+FEFF and does NOT trim
/// U+0085.
fn is_js_trim(c: char) -> bool {
    matches!(
        c,
        '\u{0009}' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    ) || c.is_whitespace() && !matches!(c, '\u{0085}')
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim)
}

/// JS truthiness on plain JSON.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Canonical array-index key: `"0".."4294967294"`, no leading zeros.
fn is_array_index(k: &str) -> bool {
    if k.is_empty() || k.len() > 10 {
        return false;
    }
    if k.len() > 1 && k.starts_with('0') {
        return false;
    }
    if !k.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    k.parse::<u64>().is_ok_and(|n| n < 4_294_967_295)
}

/// `Object.entries(v)` ordering for plain JSON: strings yield
/// per-UTF-16-unit indexed entries; arrays yield index entries; objects
/// yield canonical index keys ascending, then the rest in insertion
/// order. Returns `(key, string-value)` pairs — non-string leaf values
/// are filtered by the caller like JS `typeof value === "string"`.
fn object_entries(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), Value::String(String::from_utf16_lossy(&[u]))))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x.clone()))
            .collect(),
        Value::Object(o) => {
            let mut indexed: Vec<(u64, String, Value)> = Vec::new();
            let mut rest: Vec<(String, Value)> = Vec::new();
            for (k, val) in o {
                if is_array_index(k) {
                    indexed.push((k.parse::<u64>().unwrap_or(0), k.clone(), val.clone()));
                } else {
                    rest.push((k.clone(), val.clone()));
                }
            }
            indexed.sort_by_key(|(n, _, _)| *n);
            indexed
                .into_iter()
                .map(|(_, k, v)| (k, v))
                .chain(rest)
                .collect()
        }
        _ => Vec::new(),
    }
}

/// `cookiePairsFromJson` — `Some(joined)` when `raw` starts with `{`
/// (empty string on parse failure / no pairs), `None` otherwise.
fn cookie_pairs_from_json(raw: &str) -> Option<String> {
    if !raw.starts_with('{') {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let Value::Object(root) = &parsed else {
        return Some(String::new());
    };
    // `parsed.cookies && typeof === "object" && !Array.isArray` → use
    // it, else the parsed object itself.
    let cookies = match root.get("cookies") {
        Some(c) if truthy(c) && matches!(c, Value::Object(_)) => c.clone(),
        _ => parsed.clone(),
    };
    let mut pairs = Vec::new();
    for (name, value) in object_entries(&cookies) {
        let s = match &value {
            Value::String(s) => s.clone(),
            _ => continue,
        };
        if js_trim(&s).is_empty() {
            continue;
        }
        pairs.push(format!("{}={}", name, js_trim(&s)));
    }
    Some(pairs.join("; "))
}

/// Shared normalize core — `raw` already a `&str`; `cookie_name` is
/// `None` for JS `undefined` (default parameter).
fn normalize(raw: &str, cookie_name: Option<&str>) -> String {
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(joined) = cookie_pairs_from_json(trimmed)
        && !joined.is_empty()
    {
        return joined;
    }
    if trimmed.contains('=') {
        return trimmed.to_string();
    }
    let name = cookie_name.unwrap_or(DEFAULT_COOKIE_NAME);
    format!("{name}={trimmed}")
}

/// Normalize a pasted Gemini cookie header, bare PSID, or
/// browser-export JSON into `name=value; …` cookie pairs.
///
/// Port of `normalizeGeminiCookieInput`
/// (`open-sse/utils/geminiCookies.js`). Returns `""` for empty input.
pub fn normalize_gemini_cookie_input(raw: &str, cookie_name: Option<&str>) -> String {
    normalize(raw, cookie_name)
}

/// `/^cookie:\s*/i` — ASCII case-insensitive prefix, then JS `\s*`
/// whitespace (the JS trim set).
fn strip_cookie_prefix(s: &str) -> &str {
    const PREFIX: &str = "cookie:";
    if s.get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        s[PREFIX.len()..].trim_start_matches(is_js_trim)
    } else {
        s
    }
}

/// Normalize a pasted Gemini credential for the connection test and
/// require a non-empty `__Secure-1PSID` cookie.
///
/// Port of `normalizeGeminiValidationCookie`
/// (`open-sse/utils/geminiCookies.js`). `None` models JS `null` (no
/// usable PSID found).
pub fn normalize_gemini_validation_cookie(raw: &str) -> Option<String> {
    let trimmed = js_trim(raw);
    let stripped = strip_cookie_prefix(trimmed);
    let cookie = normalize(stripped, None);
    if cookie.is_empty() {
        return None;
    }
    // Find the `__Secure-1PSID=` pair (case-insensitive) with a
    // non-blank value.
    let psid = cookie
        .split(';')
        .map(js_trim)
        .find(|p| p.to_lowercase().starts_with("__secure-1psid="))?;
    let eq = psid.find('=').unwrap_or(0);
    if js_trim(&psid[eq + 1..]).is_empty() {
        return None;
    }
    Some(cookie)
}
