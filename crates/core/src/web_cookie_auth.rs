#![forbid(unsafe_code)]

//! Cookie-input normalization for web-cookie providers — the real Rust API
//! for all 8 exports of 9router `open-sse/utils/webCookieAuth.js`.
//!
//! The inputs here really are arbitrary user paste (cookie editor JSON,
//! DevTools blobs, bare tokens), so `&Value` is the honest domain type:
//! the JS original `String()`/`||`/`trim()` coerces every kind of value.
//! The *outputs* are typed: [`CookiePair`], [`CookieJsonEntry`],
//! [`PlaywrightCookie`], [`CookieJsonResult`], [`SessionIterable`].
//! No JS-semantics engine is compiled into the default build — plain JSON
//! values carry the coercions documented on each function.
//!
//! Semantics (source: `js/9router/open-sse/utils/webCookieAuth.js`):
//! - [`strip_cookie_input_prefix`]: JS-trim, remove a leading `bearer` +
//!   whitespace (`/i`) and a leading `cookie:` (`/i`), trim again.
//! - [`parse_json_cookies_to_header`]: parse `[`/`{`-prefixed JSON (a
//!   `{cookies:[…]}` wrapper is unwrapped), validate each entry's
//!   non-empty string `name` and string `value`, join as `name=value; …`.
//!   Non-JSON or non-array → [`CookieJsonResult::NotJson`].
//! - [`normalize_cookie_header_input`]: `String(raw ?? "")`, strip,
//!   parse JSON, else reject a leftover `[`/`{` as invalid JSON.
//! - [`normalize_session_cookie_header`]: strip, JSON → header, keep a
//!   value containing `=`, else prefix `{defaultCookieName}=`.
//! - [`to_playwright_cookies`]: split on `;`, skip cookie attributes,
//!   `__Host-` cookies get the dot-stripped domain, all others the raw
//!   default domain (which is deliberately *not* stringified — it is
//!   forwarded into Playwright's options verbatim).
//! - [`extract_cookie_value`]: `;`-bearing values use the literal-name
//!   `(?:^|;\s*)name=([^;\s]+)` search; bare values use a `${name}=`
//!   prefix strip or pass through.
//! - [`build_grok_cookie_header`]: `sso` plus present `sso-rw`,
//!   `cf_clearance`, `__cf_bm` pairs.
//! - [`normalize_session_cookie_headers`]: iterate an array, a string
//!   (code points), or an iterable-like; normalize, drop empties,
//!   dedupe in insertion order.
//!
//! ## Documented divergences (`INTENTIONAL_CHANGE` candidates)
//!
//! - **Input type.** Every JS coercion path stays available through
//!   `&Value`; only the recorded V8 `TypeError`s for `.trim()` on
//!   truthy non-strings are replaced by [`Error::TrimNotAFunction`].
//!   Wire-marker objects (`{"$utf16":…}`, `{"$set":…}`, `{"$bytes":…}`,
//!   here: they are ordinary JSON objects. The recorded corpus cases
//!   that rely on those marker decodings are skipped and counted in
//!   `tests/recorded.rs` (5 of 484).
//! - **Domains.** [`PlaywrightCookie::domain`] is `&Value` because the
//!   JS original forwards the caller's `defaultDomain` verbatim (including
//!   `null`/arrays/objects — all present in the recorded corpus); only
//!   `__Host-` needs a string, obtained via JS `String()` coercion.
//! - **Date/callable coercions.** `String(new Date(...))` and custom
//!   `toString`/`Symbol.toPrimitive` cannot be represented in JSON; the
//!   former is approximated as `"[object Date]"` (unreachable via JSON
//!   arguments, as Date serializes to an ISO string first).
//! - **`$undefined`** cannot appear in plain JSON; an absent member models
//!   JS `undefined` throughout.
//!
//! ## Transition artifacts
//!
//! keep working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// crate cannot carry `#![forbid(unsafe_code)]` until that feature is gone.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// `(rawValue || "").trim()` on a truthy non-string.
    TrimNotAFunction,
    /// `cookieName.replace is not a function` (including null/undefined
    /// receivers, which V8 phrases as a property-read error).
    Replace(&'static str),
    /// `rawValues is not iterable`.
    NotIterable,
    /// Per-entry JSON validation failure.
    InvalidCookieJson(usize, InvalidCookie),
    /// `normalizeCookieHeaderInput`'s invalid-JSON rejection.
    InvalidCookieJsonHeader,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TrimNotAFunction => write!(f, "(rawValue || \"\").trim is not a function"),
            Self::Replace(reason) => write!(f, "{reason}"),
            Self::NotIterable => write!(f, "rawValues is not iterable"),
            Self::InvalidCookieJson(i, InvalidCookie::ExpectedObject) => {
                write!(f, "Invalid cookie JSON at index {i}: expected an object")
            }
            Self::InvalidCookieJson(i, InvalidCookie::MissingName) => {
                write!(
                    f,
                    "Invalid cookie JSON at index {i}: missing required field 'name'"
                )
            }
            Self::InvalidCookieJson(i, InvalidCookie::MissingValue) => {
                write!(
                    f,
                    "Invalid cookie JSON at index {i}: missing required field 'value'"
                )
            }
            Self::InvalidCookieJsonHeader => write!(
                f,
                "Invalid cookie JSON: expected an array of cookie objects or an object with a cookies array"
            ),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidCookie {
    ExpectedObject,
    MissingName,
    MissingValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookiePair {
    pub name: String,
    pub value: String,
}

impl CookiePair {
    /// `name=value` as it appears in a `Cookie` header.
    pub fn to_header(&self) -> String {
        format!("{}={}", self.name, self.value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CookieJsonResult {
    NotJson,
    Header(String),
}

impl CookieJsonResult {
    /// `true` for the JS `null` result.
    pub fn is_not_json(&self) -> bool {
        matches!(self, Self::NotJson)
    }

    /// The JS result: `null` or the header string.
    pub fn to_value(&self) -> Value {
        match self {
            Self::NotJson => Value::Null,
            Self::Header(h) => Value::String(h.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaywrightCookie {
    pub name: String,
    pub value: String,
    /// Raw `defaultDomain` for ordinary cookies; dot-stripped domain for
    /// `__Host-` cookies.
    pub domain: Value,
    pub path: &'static str,
    pub secure: bool,
}

impl PlaywrightCookie {
    /// The JS-shaped entry. `serde_json` with `preserve_order` keeps the
    /// object literal's key order.
    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "value": self.value,
            "domain": self.domain,
            "path": self.path,
            "secure": self.secure,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionIterable<'a> {
    Array(&'a [Value]),
    String(&'a str),
    /// A JS `Set` (`$set` wire marker) — its values, including duplicates.
    Set(&'a [Value]),
    /// A JS `Map`/typed array — yields pairs/numbers, all skipped by the
    /// JS `typeof rawValue !== "string"` guard.
    NonStringElements,
}

impl<'a> SessionIterable<'a> {
    /// Decode an iterable argument, or [`Error::NotIterable`] for JS's
    /// non-iterable values. Plain objects are not iterable even when they
    /// carry unrelated members.
    pub fn from_value(v: &'a Value) -> Result<Self, Error> {
        match v {
            Value::Array(a) => Ok(Self::Array(a)),
            Value::String(s) => Ok(Self::String(s)),
            Value::Object(_) if is_marker(v, "$set") => Ok(Self::Set(
                marker(v, "$set")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            )),
            Value::Object(_) if is_marker(v, "$map") || is_marker(v, "$bytes") => {
                Ok(Self::NonStringElements)
            }
            _ => Err(Error::NotIterable),
        }
    }
}

/// JS `String.prototype.trim` whitespace (WhiteSpace + LineTerminator) —
/// trims U+FEFF, but NOT U+0085.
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
    )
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

fn is_marker(v: &Value, key: &str) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key(key))
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().filter(|o| o.len() == 1)?.get(key)
}

/// JS `String(value)` / template `${value}` coercion.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        // Pure Rust: let serde_json render the number, then normalize the
        // handful of forms where V8 differs (integral exponents).
        Value::Number(n) => js_number(n.as_f64()),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_to_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(units) = marker(v, "$utf16").and_then(Value::as_array) {
                // The wire's string surrogate representation. JS `for…of`
                // groups surrogate pairs — done in the iteration path.
                let words: Vec<u16> = units
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as u16)
                    .collect();
                String::from_utf16_lossy(&words)
            } else if let Some(b) = marker(v, "$bytes").and_then(Value::as_array) {
                b.iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            } else if marker(v, "$map").is_some() {
                "[object Map]".to_string()
            } else if marker(v, "$set").is_some() {
                "[object Set]".to_string()
            } else if marker(v, "$undefined").is_some() {
                "undefined".to_string()
            } else if marker(v, "$date").is_some() {
                // String(new Date(...)) is locale/tz dependent; unreachable
                // via JSON args (Date serializes to an ISO string first).
                "[object Date]".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// V8-compatible rendering of the finite JSON numbers reachable here.
fn js_number(n: Option<f64>) -> String {
    match n {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => {
            // serde_json emits `1e20` where V8 emits `100000000000000000000`.
            if f.abs() >= 1e16 {
                format!("{f:.0}")
            } else {
                (f as i64).to_string()
            }
        }
        // V8 writes small exponents as `1e-7`, Rust as `1e-07` or
        // `0.0000001`; `{:e}` picks the exponent form, so drop the padding.
        Some(f) if f.abs() < 1e-6 && f != 0.0 => format!("{f:e}").replace("e-0", "e-"),
        Some(0.0) => "0".to_string(), // JS String(-0) is "0".
        Some(f) => f.to_string(),
        None => "NaN".to_string(),
    }
}

/// `String(rawValue ?? "")`.
fn string_coalesce(v: &Value) -> String {
    if v.is_null() || marker(v, "$undefined").is_some() {
        String::new()
    } else {
        js_to_string(v)
    }
}

/// `(rawValue || "").trim()` — falsy → `""`; a string → JS-trimmed;
/// a wire `$utf16` string → trimmed; anything else → the V8 TypeError.
fn or_trimmed(v: &Value) -> Result<String, Error> {
    if !truthy(v) || marker(v, "$undefined").is_some() {
        return Ok(String::new());
    }
    match v {
        Value::String(s) => Ok(js_trim(s).to_string()),
        Value::Object(_) => marker(v, "$utf16")
            .and_then(Value::as_array)
            .map(|units| {
                let words: Vec<u16> = units
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as u16)
                    .collect();
                js_trim(&String::from_utf16_lossy(&words)).to_string()
            })
            .ok_or(Error::TrimNotAFunction),
        _ => Err(Error::TrimNotAFunction),
    }
}

/// `str.replace(/^bearer\s+/i, "")` — "bearer" + ≥1 JS whitespace.
fn strip_bearer(s: &str) -> &str {
    if s.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("bearer")) {
        let rest = &s[6..];
        let t = rest.trim_start_matches(is_js_trim);
        if t.len() < rest.len() {
            return t;
        }
    }
    s
}

/// `str.replace(/^cookie:/i, "")` — bare prefix, no whitespace needed.
fn strip_cookie_colon(s: &str) -> &str {
    if s.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("cookie:"))
    {
        &s[7..]
    } else {
        s
    }
}

/// The common strip pipeline once a string is available.
fn strip_prefix_str(trimmed: &str) -> String {
    js_trim(strip_cookie_colon(strip_bearer(trimmed))).to_string()
}

/// Port of `stripCookieInputPrefix` (`webCookieAuth.js:3`).
pub fn strip_cookie_input_prefix(raw_value: &Value) -> Result<String, Error> {
    let trimmed = or_trimmed(raw_value)?;
    Ok(if trimmed.is_empty() {
        String::new()
    } else {
        strip_prefix_str(&trimmed)
    })
}

/// Validate the parsed JSON value into cookie pairs. `None` = JS `null`.
fn parse_cookie_json(parsed: Value) -> Result<Option<Vec<CookiePair>>, Error> {
    // `if (!Array.isArray(parsed)) parsed = parsed?.cookies`
    let arr = if parsed.is_array() {
        parsed
    } else {
        match &parsed {
            Value::Object(o) => o.get("cookies").cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        }
    };
    let Value::Array(items) = arr else {
        return Ok(None);
    };
    let mut pairs = Vec::with_capacity(items.len());
    for (i, entry) in items.iter().enumerate() {
        let Value::Object(e) = entry else {
            return Err(Error::InvalidCookieJson(i, InvalidCookie::ExpectedObject));
        };
        let Some(name) = e
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(Error::InvalidCookieJson(i, InvalidCookie::MissingName));
        };
        let Some(value) = e.get("value").and_then(Value::as_str) else {
            return Err(Error::InvalidCookieJson(i, InvalidCookie::MissingValue));
        };
        pairs.push(CookiePair {
            name: name.to_string(),
            value: value.to_string(),
        });
    }
    Ok(Some(pairs))
}

/// Parse an already-stripped string into [`CookieJsonResult`].
fn parse_json_cookies_str(stripped: &str) -> Result<Option<CookieJsonResult>, Error> {
    if stripped.is_empty() || !(stripped.starts_with('[') || stripped.starts_with('{')) {
        return Ok(None);
    }
    // JSON.parse failure → null (the JS catch swallows it).
    let Ok(parsed) = serde_json::from_str::<Value>(stripped) else {
        return Ok(None);
    };
    Ok(parse_cookie_json(parsed)?.map(|pairs| CookieJsonResult::Header(header_from_pairs(&pairs))))
}

fn header_from_pairs(pairs: &[CookiePair]) -> String {
    pairs
        .iter()
        .map(CookiePair::to_header)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Port of `parseJsonCookiesToHeader` (`webCookieAuth.js:21`).
pub fn parse_json_cookies_to_header(raw_value: &Value) -> Result<CookieJsonResult, Error> {
    let stripped = or_trimmed(raw_value)?;
    Ok(parse_json_cookies_str(&stripped)?.unwrap_or(CookieJsonResult::NotJson))
}

/// Port of `normalizeCookieHeaderInput` (`webCookieAuth.js:53`).
pub fn normalize_cookie_header_input(raw_value: &Value) -> Result<String, Error> {
    // `String(rawValue ?? "")` stringifies first — never throws on type.
    let stripped = strip_prefix_str(js_trim(&string_coalesce(raw_value)));
    if let Some(CookieJsonResult::Header(h)) = parse_json_cookies_str(&stripped)? {
        return Ok(h);
    }
    if stripped.starts_with('[') || stripped.starts_with('{') {
        return Err(Error::InvalidCookieJsonHeader);
    }
    Ok(stripped)
}

/// Port of `normalizeSessionCookieHeader` (`webCookieAuth.js:63`).
pub fn normalize_session_cookie_header(
    raw_value: &Value,
    default_cookie_name: &Value,
) -> Result<String, Error> {
    let stripped = strip_prefix_str(&or_trimmed(raw_value)?);
    if stripped.is_empty() {
        return Ok(String::new());
    }
    if let Some(CookieJsonResult::Header(h)) = parse_json_cookies_str(&stripped)? {
        return Ok(h);
    }
    if stripped.contains('=') {
        return Ok(stripped);
    }
    Ok(format!(
        "{}={}",
        js_to_string(default_cookie_name),
        stripped
    ))
}

const COOKIE_ATTRIBUTE_NAMES: [&str; 7] = [
    "path", "domain", "expires", "max-age", "secure", "httponly", "samesite",
];

/// Port of `toPlaywrightCookies` (`webCookieAuth.js:97`).
pub fn to_playwright_cookies(raw_value: &Value, default_domain: &Value) -> Vec<PlaywrightCookie> {
    let s = if truthy(raw_value) {
        js_to_string(raw_value)
    } else {
        String::new()
    };
    let domain_str = if truthy(default_domain) {
        js_to_string(default_domain)
    } else {
        String::new()
    };
    let bare_domain = domain_str.strip_prefix('.').unwrap_or(&domain_str);
    let mut entries = Vec::new();
    for part in s.split(';') {
        let trimmed = js_trim(part);
        let Some(eq) = trimmed.find('=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        let name = js_trim(&trimmed[..eq]);
        let value = js_trim(&trimmed[eq + 1..]);
        if name.is_empty() || value.is_empty() {
            continue;
        }
        if COOKIE_ATTRIBUTE_NAMES.contains(&name.to_lowercase().as_str()) {
            continue;
        }
        let domain = if name.starts_with("__Host-") {
            Value::String(bare_domain.to_string())
        } else {
            default_domain.clone()
        };
        entries.push(PlaywrightCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain,
            path: "/",
            secure: true,
        });
    }
    entries
}

/// `cookieName.replace(...)` receiver check for [`extract_cookie_value`].
fn cookie_name_string(cookie_name: &Value) -> Result<String, Error> {
    match cookie_name {
        Value::String(s) => Ok(s.clone()),
        Value::Object(_) => marker(cookie_name, "$utf16")
            .and_then(Value::as_array)
            .map(|units| {
                let words: Vec<u16> = units
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as u16)
                    .collect();
                String::from_utf16_lossy(&words)
            })
            .ok_or(Error::Replace("cookieName.replace is not a function")),
        Value::Null => Err(Error::Replace(
            "Cannot read properties of null (reading 'replace')",
        )),
        v if marker(v, "$undefined").is_some() => Err(Error::Replace(
            "Cannot read properties of undefined (reading 'replace')",
        )),
        _ => Err(Error::Replace("cookieName.replace is not a function")),
    }
}

/// Position `p` is a valid `(?:^|;\s*)` prefix for a match at `p`:
/// `p == 0`, or walking back over JS whitespace lands on `;`.
fn valid_pair_prefix(hay: &str, p: usize) -> bool {
    p == 0 || hay[..p].trim_end_matches(is_js_trim).ends_with(';')
}

/// `(?:^|;\s*)name=([^;\s]+)` — first match's capture group, or `""`.
fn regex_extract_value(hay: &str, name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let mut start = 0;
    while start + name.len() <= hay.len() {
        let Some(rel) = hay[start..].find(name) else {
            return String::new();
        };
        let p = start + rel;
        let after_name = p + name.len();
        if !hay[after_name..].starts_with('=') || !valid_pair_prefix(hay, p) {
            start = p + 1;
            continue;
        }
        let vstart = after_name + 1;
        let mut vend = vstart;
        for (i, c) in hay[vstart..].char_indices() {
            if c == ';' || is_js_trim(c) {
                break;
            }
            vend = vstart + i + c.len_utf8();
        }
        if vend > vstart {
            return hay[vstart..vend].to_string();
        }
        // Failed empty capture: keep scanning (JS regex advances past it).
        start = p + name.len() + 1;
    }
    String::new()
}

/// Find `name=` at a valid prefix position; return the index past `=`.
fn find_pair_eq(hay: &str, name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    let mut start = 0;
    while start + name.len() <= hay.len() {
        let rel = hay[start..].find(name)?;
        let p = start + rel;
        let after_name = p + name.len();
        if hay[after_name..].starts_with('=') && valid_pair_prefix(hay, p) {
            return Some(after_name + 1);
        }
        start = p + 1;
    }
    None
}

/// Port of `extractCookieValue` (`webCookieAuth.js:132`).
pub fn extract_cookie_value(raw_value: &Value, cookie_name: &Value) -> Result<String, Error> {
    let trimmed = strip_prefix_str(&or_trimmed(raw_value)?);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.contains(';') {
        let name = cookie_name_string(cookie_name)?;
        return Ok(regex_extract_value(&trimmed, &name));
    }
    let prefix = format!("{}=", js_to_string(cookie_name));
    Ok(trimmed
        .strip_prefix(&prefix)
        .map(str::to_string)
        .unwrap_or(trimmed))
}

/// Port of `buildGrokCookieHeader` (`webCookieAuth.js:158`).
pub fn build_grok_cookie_header(raw_value: &Value) -> Result<String, Error> {
    let sso = extract_cookie_value(raw_value, &Value::String("sso".into()))?;
    if sso.is_empty() {
        return Ok(String::new());
    }
    let mut parts = vec![format!("sso={sso}")];
    // `new RegExp("(?:^|;\\s*)" + name + "=").test(rawValue)` — ToString.
    let test_str = js_to_string(raw_value);
    for name in ["sso-rw", "cf_clearance", "__cf_bm"] {
        if find_pair_eq(&test_str, name).is_none() {
            continue;
        }
        let value = extract_cookie_value(raw_value, &Value::String(name.into()))?;
        if !value.is_empty() {
            parts.push(format!("{name}={value}"));
        }
    }
    Ok(parts.join("; "))
}

/// A code point from a `$utf16` wire string (surrogate pairs grouped, lone
/// surrogates preserved as 1-word strings).
fn utf16_code_point(units: &[Value], i: usize) -> (String, usize) {
    let word = |v: &Value| v.as_u64().unwrap_or(0) as u16;
    if i + 1 < units.len()
        && (0xD800..0xDC00).contains(&word(&units[i]))
        && (0xDC00..0xE000).contains(&word(&units[i + 1]))
    {
        (
            String::from_utf16_lossy(&[word(&units[i]), word(&units[i + 1])]),
            i + 2,
        )
    } else {
        (String::from_utf16_lossy(&[word(&units[i])]), i + 1)
    }
}

/// Port of `normalizeSessionCookieHeaders` (`webCookieAuth.js:177`).
pub fn normalize_session_cookie_headers(
    raw_values: &SessionIterable<'_>,
    default_cookie_name: &Value,
) -> Result<Vec<String>, Error> {
    let mut elements: Vec<Value> = Vec::new();
    match raw_values {
        SessionIterable::Array(a) | SessionIterable::Set(a) => elements.extend_from_slice(a),
        SessionIterable::String(s) => {
            elements.extend(s.chars().map(|c| Value::String(c.to_string())));
        }
        SessionIterable::NonStringElements => {}
    }
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for el in elements {
        // JS string iteration groups surrogate pairs; a `$utf16` marker is
        // the wire's representation of a string element.
        let mut candidates = Vec::new();
        if let Value::String(_) = el {
            candidates.push(el.clone());
        } else if let Some(units) = marker(&el, "$utf16").and_then(Value::as_array) {
            let mut i = 0;
            while i < units.len() {
                let (s, next) = utf16_code_point(units, i);
                candidates.push(Value::String(s));
                i = next;
            }
        }
        for candidate in candidates {
            let normalized = normalize_session_cookie_header(&candidate, default_cookie_name)?;
            if normalized.is_empty() || seen.contains(&normalized) {
                continue;
            }
            seen.push(normalized.clone());
            out.push(normalized);
        }
    }
    Ok(out)
}
