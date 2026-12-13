#![forbid(unsafe_code)]

//! Stale-socket error classification — `isStaleSocketError`.
//!
//! Real-Rust port of the pure half of 9router `open-sse/utils/proxyFetch.js`,
//! behavior: `js/9router/open-sse/utils/proxyFetch.js` (which delegates to
//!
//! `isStaleSocketError(error)` inspects `error.name` / `error.code` /
//! `error.cause.code` / `error.message` / `error.cause.message`:
//!
//! 1. Falsy input, `name === "AbortError"`, or a TLS certificate error
//!    code (`SELF_SIGNED_CERT_IN_CHAIN`, …) → `false`.
//! 2. `code` (`cause.code || code`, first *truthy* wins, must be a JS
//!    string to match) in `NON_STALE_SOCKET_ERROR_CODES` → `false`;
//!    in `STALE_SOCKET_ERROR_CODES` → `true`.
//! 3. Otherwise the lowercased `"{message} {cause.message}"` is checked
//!    for `STALE_SOCKET_ERROR_SUBSTRINGS` (`"other side closed"`,
//!    `"socket hang up"`).
//!
//! The constant tables are inlined from `open-sse/config/runtimeConfig.js`
//! (`:87-109`) and `proxyFetch.js` (`:140-149`) — frozen data, not logic.
//!
//! The dispatcher/fetch-patch exports (`getDirectDispatcher`,
//! `proxyAwareFetch`, `patchedFetch`, …) build undici `Agent`s, patch
//! global fetch and do network IO — they stay not-wired (`not-wired` in
//!
//! API boundary: [`SocketError`] mirrors the plain-object snapshot the JS
//! wrapper builds (`{name, message, code, cause}`). Field values are
//! `serde_json::Value` because JS error properties can be any type —
//! `message` in particular is stringified with JS `ToString` semantics
//! inside the template literal.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Non-object inputs always yield `false`.** The typed API takes
//!   `Option<&SocketError>`; `None` covers every JS non-object (falsy →
//!   early `false`; truthy primitives have no readable `name`/`code`/
//!   `message` → `false` anyway). Verified against the corpus.
//! - **`cause` must be an object snapshot.** A non-object `cause` (JS
//!   allows `cause: "boom"`) contributes no `code`/`message` — identical
//!   to `cause: None`, since property reads on primitives yield
//!   `undefined`.
//! - **Wire-marker objects** (`$utf16`, `$num`, `$bigint`, …) are seen as
//!   ordinary objects rather than their JS values; plain `serde_json::Value`
//!   cannot express NaN/Infinity/-0/undefined anyway.
//! - **`name`/`code` must be real JSON strings** to match — non-string
//!   truthy values shadow the fallback (`cause.code || code`) but never
//!   match a set, exactly like JS `Set.has(nonString)`.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/proxyFetch.js` keep working during the
//! JS→Rust transition. Slated for deletion — see `Cargo.toml`.

use serde_json::Value;

// open-sse/config/runtimeConfig.js:87-92
const STALE_SOCKET_ERROR_CODES: [&str; 4] = [
    "UND_ERR_SOCKET",
    "ECONNRESET",
    "EPIPE",
    "UND_ERR_HEADERS_TIMEOUT",
];
// open-sse/config/runtimeConfig.js:94-103
const NON_STALE_SOCKET_ERROR_CODES: [&str; 7] = [
    "ENOTFOUND",
    "EAI_AGAIN",
    "ECONNREFUSED",
    "EHOSTUNREACH",
    "ENETUNREACH",
    "UND_ERR_CONNECT_TIMEOUT",
    "UND_ERR_INVALID_ARG",
];
// open-sse/config/runtimeConfig.js:106-109
const STALE_SOCKET_ERROR_SUBSTRINGS: [&str; 2] = ["other side closed", "socket hang up"];
// open-sse/utils/proxyFetch.js:140-149
const TLS_CERT_ERRORS: [&str; 7] = [
    "SELF_SIGNED_CERT_IN_CHAIN",
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
    "UNABLE_TO_GET_ISSUER_CERT",
    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
    "CERT_HAS_EXPIRED",
    "ERR_TLS_CERT_ALTNAME_INVALID",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SocketError {
    /// `error.name` — only a string `"AbortError"` short-circuits.
    pub name: Option<Value>,
    /// `error.message` — stringified into the substring haystack.
    pub message: Option<Value>,
    /// `error.code` — must be a JS string to hit the code tables.
    pub code: Option<Value>,
    /// `error.cause` snapshot (name/message/code are read; `name` is not
    /// used). `None` covers absent *and* non-object JS causes.
    pub cause: Option<Box<SocketError>>,
}

/// JS truthiness for plain `serde_json::Value` (no `undefined` marker —
/// absent fields are `None` before this is consulted).
fn js_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_none_or(|f| f == 0.0 || f.is_nan()),
        Value::String(s) => s.is_empty(),
        // Objects and arrays are always truthy in JS.
        Value::Array(_) | Value::Object(_) => false,
    }
}

/// `a || b` for optional-chained property reads: first truthy wins.
fn js_or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(v) if !js_falsy(v) => Some(v),
        _ => b,
    }
}

/// The string a `Set`/`includes` member must equal — only real JS strings
/// match (`Set.has(5)` is false even when a `"5"` is in the set).
fn as_js_string(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

/// Template-literal `ToString` for `error?.message || ""` positions.
fn js_message_string(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(v) if js_falsy(v) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(_) => "[object Object]".to_string(),
    }
}

/// `err?.cause?.code || err?.code` (`proxyFetch.js:151-153`).
fn error_code(err: &SocketError) -> Option<String> {
    let cause_code = err.cause.as_deref().and_then(|c| c.code.as_ref());
    let own_code = err.code.as_ref();
    as_js_string(js_or(cause_code, own_code))
}

/// `isTlsCertError` (`proxyFetch.js:151-154`).
fn is_tls_cert_error(err: &SocketError) -> bool {
    error_code(err).is_some_and(|c| TLS_CERT_ERRORS.contains(&c.as_str()))
}

/// Port of `isStaleSocketError` (`open-sse/utils/proxyFetch.js:29`).
///
/// `None` models every JS non-object input (and absent `cause` chains):
/// falsy values early-return `false`, and truthy primitives expose no
/// `name`/`code`/`message` properties, so they also yield `false`.
pub fn is_stale_socket_error(error: Option<&SocketError>) -> bool {
    let Some(err) = error else {
        return false;
    };
    // `if (!error || error.name === "AbortError" || isTlsCertError(error)) return false;`
    if as_js_string(err.name.as_ref()).as_deref() == Some("AbortError") {
        return false;
    }
    if is_tls_cert_error(err) {
        return false;
    }
    // `const code = error?.cause?.code || error?.code || "";`
    let code = error_code(err).unwrap_or_default();
    if NON_STALE_SOCKET_ERROR_CODES.contains(&code.as_str()) {
        return false;
    }
    if STALE_SOCKET_ERROR_CODES.contains(&code.as_str()) {
        return true;
    }
    // `const msg = `${error?.message || ""} ${error?.cause?.message || ""}`.toLowerCase();`
    let own_msg = js_message_string(err.message.as_ref());
    let cause_msg = err
        .cause
        .as_deref()
        .and_then(|c| c.message.as_ref())
        .map(|m| js_message_string(Some(m)))
        .unwrap_or_default();
    let msg = format!("{own_msg} {cause_msg}").to_lowercase();
    STALE_SOCKET_ERROR_SUBSTRINGS
        .iter()
        .any(|sub| msg.contains(sub))
}
