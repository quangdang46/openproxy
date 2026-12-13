#![forbid(unsafe_code)]

//! OpenAI-compatible error bodies — `buildErrorBody`.
//!
//! Real-Rust port of the pure half of 9router `open-sse/utils/error.js`,
//! behavior: the JS wrapper at `js/9router/open-sse/utils/error.js`
//!
//! `buildErrorBody(statusCode, message)` maps an HTTP status code to the
//! OpenAI error envelope `{"error": {"message", "type", "code"}}` using
//! the `ERROR_TYPES`/`DEFAULT_ERROR_MESSAGES` tables, with JS
//! property-key coercion on `statusCode` (`500`, `"404"`, `404.0`,
//! `[500]` all key the same) and `||` fallback on `message`.
//!
//! The remaining exports (`errorResponse`, `writeStreamError`,
//! `parseUpstreamError`, `createErrorResult`, `unavailableResponse`,
//! `formatProviderError`) stay JS — they build `Response` objects, do
//! async stream I/O, or read `Date.now()`/env (`not-wired` in
//!
//! The API boundary is plain `serde_json::Value` — status codes and
//! messages are already-parsed request data.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Non-finite numbers unrepresentable.** `$num` markers for `NaN`,
//!   `±Infinity`, `-0` cannot appear in a plain `serde_json::Value`.
//!   `NaN`/`-0`/`-Infinity` status codes coincidentally produce the same
//!   `invalid_request_error` envelope either way; `+Infinity` (→
//!   `server_error` in JS via `Number(statusCode) >= 500`) is
//!   unrepresentable — the corpus's 29 `Infinity` cases plus the other
//!   `$num` cases are skipped in `tests/recorded.rs`.
//! - **Wire-marker objects** (`$utf16`, `$bigint`, …) are seen as
//!   ordinary objects (`"[object Object]"` key, `NaN` number) rather than
//!   their JS values — the corpus contains only `$num` markers.
//! - **`message` passthrough.** A truthy `message` is returned verbatim —
//!   it may be any JSON value, not just a string (the corpus records only
//!   string messages, but the API preserves the JS shape).
//! - **Array `statusCode` join.** JS `ToNumber(array)` joins with `,` —
//!   reproduced via the property-key coercion (nested arrays/objects
//!   follow JS `Array#toString`/`Object#toString` rules).
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/error.js` keep working during the JS→Rust
//! transition. They are slated for deletion — see the feature comment in
//! `Cargo.toml`.

// The real API above is `unsafe`-free at the library level. The
// the scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ErrorBody {
    /// `error.message` — the caller's truthy `message` verbatim, or the
    /// `DEFAULT_ERROR_MESSAGES`/`"An error occurred"` fallback.
    pub message: Value,
    /// `error.type` — e.g. `"invalid_request_error"`, `"server_error"`.
    pub error_type: &'static str,
    /// `error.code` — e.g. `"rate_limit_exceeded"`, or `""`.
    pub code: &'static str,
}

impl ErrorBody {
    /// The JS-shaped envelope as a `serde_json::Value`.
    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "error": {
                "message": self.message.clone(),
                "type": self.error_type,
                "code": self.code,
            }
        })
    }
}

/// `ERROR_TYPES` — `(status_key, type, code)` rows, verbatim.
const ERROR_TYPES: &[(&str, &str, &str)] = &[
    ("400", "invalid_request_error", "bad_request"),
    ("401", "authentication_error", "invalid_api_key"),
    ("402", "billing_error", "payment_required"),
    ("403", "permission_error", "insufficient_quota"),
    ("404", "invalid_request_error", "model_not_found"),
    ("406", "invalid_request_error", "model_not_supported"),
    ("429", "rate_limit_error", "rate_limit_exceeded"),
    ("500", "server_error", "internal_server_error"),
    ("502", "server_error", "bad_gateway"),
    ("503", "server_error", "service_unavailable"),
    ("504", "server_error", "gateway_timeout"),
];

/// `DEFAULT_ERROR_MESSAGES` — `(status_key, message)` rows, verbatim.
const DEFAULT_ERROR_MESSAGES: &[(&str, &str)] = &[
    ("400", "Bad request"),
    ("401", "Invalid API key provided"),
    ("402", "Payment required"),
    ("403", "You exceeded your current quota"),
    ("404", "Model not found"),
    ("406", "Model not supported"),
    ("429", "Rate limit exceeded"),
    ("500", "Internal server error"),
    ("502", "Bad gateway - upstream provider error"),
    ("503", "Service temporarily unavailable"),
    ("504", "Gateway timeout"),
];

/// JS truthiness for plain JSON values: `null`/`false`/`0`/`""` falsy;
/// arrays and objects always truthy (even empty).
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JS `ToPropertyKey` → string for plain JSON values (used to key the
/// `ERROR_TYPES`/`DEFAULT_ERROR_MESSAGES` tables).
fn to_key_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    to_key_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `Number(str)` — trim JS whitespace, empty→0, exact-case `Infinity`,
/// `0x`/`0o`/`0b` radix literals (no sign allowed), decimal with optional
/// exponent. Ported verbatim from the scaffold's `js_str_to_number`
/// (pure Rust, no JS-semantics deps).
fn js_str_to_number(s: &str) -> f64 {
    const WS: &[char] = &[
        ' ', '\t', '\n', '\r', '\u{0b}', '\u{0c}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}',
        '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}',
        '\u{2009}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
        '\u{feff}',
    ];
    let t = s.trim_matches(|c| WS.contains(&c));
    if t.is_empty() {
        return 0.0;
    }
    let had_sign = t.starts_with('-') || t.starts_with('+');
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1.0f64, r),
        None => (1.0, t.strip_prefix('+').unwrap_or(t)),
    };
    // Radix literals: any sign is not permitted ("-0x10"/"+0x10" → NaN in JS).
    let is_radix = ["0x", "0X", "0o", "0O", "0b", "0B"]
        .iter()
        .any(|p| rest.starts_with(p));
    if had_sign && is_radix {
        return f64::NAN;
    }
    // JS accepts only the exact casing "Infinity" (after optional sign).
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    let lower = rest.to_ascii_lowercase();
    let (radix, digits) = if let Some(d) = lower.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = lower.strip_prefix("0o") {
        (8, d)
    } else if let Some(d) = lower.strip_prefix("0b") {
        (2, d)
    } else {
        (10, rest)
    };
    if radix != 10 {
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return f64::NAN;
        }
        // u128 covers ≤32 hex digits exactly; longer literals fall back to
        // f64 accumulation (still finite where f64 can represent it).
        if let Ok(v) = u128::from_str_radix(digits, radix) {
            return sign * v as f64;
        }
        let mut acc = 0.0f64;
        for c in digits.chars() {
            acc = acc * radix as f64 + c.to_digit(radix).unwrap() as f64;
        }
        return sign * acc;
    }
    // Decimal: [0-9]* '.'? [0-9]* with optional [eE][+-]?[0-9]+
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        saw_digit = true;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            saw_digit = true;
        }
    }
    if !saw_digit {
        return f64::NAN;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == exp_start {
            return f64::NAN; // exponent marker without digits
        }
        i = j;
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    sign * rest.parse::<f64>().unwrap_or(f64::NAN)
}

/// JS `ToNumber` for plain JSON values. Only used for the
/// `Number(statusCode) >= 500` fallback check on non-table keys.
fn to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_str_to_number(s),
        // ToNumber(array) → ToNumber(ToString(array)) → join(",").
        Value::Array(_) => js_str_to_number(&to_key_string(v)),
        // Plain objects → NaN (JS `[object Object]` → NaN).
        Value::Object(_) => f64::NAN,
    }
}

/// `buildErrorBody(statusCode, message)` → [`ErrorBody`].
///
/// Port of `buildErrorBody` (`open-sse/utils/error.js`): looks up
/// `statusCode` (JS `ToPropertyKey` coercion) in `ERROR_TYPES`; on a miss,
/// `Number(statusCode) >= 500` selects `server_error`/`internal_server_error`
/// and anything else selects `invalid_request_error`/`""`. `message`
/// passes through verbatim when JS-truthy, else the
/// `DEFAULT_ERROR_MESSAGES` entry for the key (or `"An error occurred"`).
///
/// Infallible for plain-JSON inputs — the JS original never throws here.
pub fn build_error_body(status_code: &Value, message: &Value) -> ErrorBody {
    let key = to_key_string(status_code);
    let (error_type, code) = ERROR_TYPES
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, t, c)| (*t, *c))
        .unwrap_or_else(|| {
            if to_number(status_code) >= 500.0 {
                ("server_error", "internal_server_error")
            } else {
                ("invalid_request_error", "")
            }
        });
    let msg = if js_truthy(message) {
        message.clone()
    } else {
        DEFAULT_ERROR_MESSAGES
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, m)| Value::String((*m).to_string()))
            .unwrap_or_else(|| Value::String("An error occurred".to_string()))
    };
    ErrorBody {
        message: msg,
        error_type,
        code,
    }
}
