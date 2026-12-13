#![forbid(unsafe_code)]

//! SQLite column helpers — `parseJson`, `stringifyJson`, `stripNullBytes`.
//!
//! Real-Rust port of 9router `src/lib/db/helpers/{jsonCol,nullBytes}.js`,
//! behavior: the JS wrappers at `js/9router/src/lib/db/helpers/` (which
//!
//! These helpers guard JSON/text columns bound into SQLite:
//!
//!   • [`parse_json`] — `JSON.parse` with a fallback for nullish input and
//!     parse failures; non-string values pass through untouched.
//!   • [`stringify_json`] — `JSON.stringify` with JS `Number::toString`
//!     formatting (V8-exact via `js-bridge`), returning the JSON text.
//!   • [`strip_null_bytes`] — removes embedded `\0` bytes from strings
//!     (SQLite binds TEXT NUL-terminated); everything else passes through.
//!
//! The API boundary is plain `serde_json::Value` — every real call site
//! passes values that came from `JSON.parse`/user data, never wire
//! markers.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Wire-marker objects unrepresentable.** The scaffold interprets
//!   `$undefined`/`$num`/`$utf16`/`$bigint`/`$date`/`$map`/`$set`/`$bytes`
//!   markers as JS values; the typed API sees them as ordinary objects.
//!   `$undefined` *fallbacks* are modeled by `Option::None` (the only
//!   marker shape in the corpus, and it replays identically).
//! - **`undefined` vs `null`.** JS `str == null` matches both; plain JSON
//!   has only `null`. JS `undefined` *results* (e.g. `JSON.stringify`
//!   of `undefined`) are unrepresentable — `stringify_json` always
//!   returns `String`.
//! - **f64 overflow literals.** `JSON.parse("1e999")` yields `Infinity`
//!   in JS — unrepresentable in `serde_json::Value`. The typed API treats
//!   it as a parse failure (fallback), where the scaffold emits a `$num`
//!   marker.
//! - **Non-finite numbers / lone surrogates.** Cannot appear inside a
//!   plain `serde_json::Value` (JSON has no NaN/Infinity; Rust `String`s
//!   have no lone surrogates).
//! - **`$utf16` strings.** A JS string with lone surrogates crosses as a
//!   marker object; `parse_json`/`strip_null_bytes` treat it as an
//!   opaque object (passthrough) rather than a string.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/src/lib/db/helpers/` keep working during the JS→Rust
//! transition. They are slated for deletion — see the feature comment in
//! `Cargo.toml`.

// The real API above is `unsafe`-free at the library level. The
// the scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

/// `parseJson(str, fallback = null)` → `Value`.
///
/// Port of `parseJson` (`src/lib/db/helpers/jsonCol.js`):
///
///   • `str` null → `fallback` (or `null` when `None`/absent).
///   • `str` a string → `JSON.parse` semantics: parsed value on success,
///     `fallback` (or `null`) on failure. Numeric literals that overflow
///     f64 (`"1e999"` → JS `Infinity`) are unrepresentable and take the
///     failure path — see crate docs.
///   • any other `str` → returned unchanged (JS `typeof !== "string"`).
///
/// `fallback: Option<&Value>` models the JS optional second parameter;
/// `None` covers both an absent argument and an explicit `undefined`.
pub fn parse_json(str: &Value, fallback: Option<&Value>) -> Value {
    if str.is_null() {
        return fallback.cloned().unwrap_or(Value::Null);
    }
    let Value::String(text) = str else {
        return str.clone();
    };
    match serde_json::from_str::<Value>(text) {
        Ok(v) => v,
        Err(_) => fallback.cloned().unwrap_or(Value::Null),
    }
}

/// `JSON.stringify` over a plain `serde_json::Value`, with V8-exact
/// `Number::toString` formatting (`1e+21`, `0.1`, `-7`, …) via
/// `js_values::js::number_to_string`. Object key order follows insertion
/// order (`preserve_order`), matching JS own-property order for
/// JSON-parsed objects.
fn write_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(s) => {
            // serde_json's string escaping matches JSON.stringify for
            // well-formed (non-lone-surrogate) strings.
            out.push_str(&serde_json::to_string(s).unwrap_or_default());
        }
        Value::Number(n) => {
            // JS numbers are f64; `as_f64` reproduces V8's rounding of
            // integer literals beyond 2^53 (e.g. 9007199254740993 parses
            // to ...992 in JS too).
            out.push_str(&js_values::js::number_to_string(
                n.as_f64().unwrap_or(f64::NAN),
            ));
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, val)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_json(val, out);
            }
            out.push('}');
        }
    }
}

/// `stringifyJson(value)` → JSON `String`.
///
/// Port of `stringifyJson` (`src/lib/db/helpers/jsonCol.js`):
/// `JSON.stringify(value)` where `null` input stringifies to `"null"`.
/// Plain-JSON inputs only — JS `undefined` object properties (dropped by
/// `JSON.stringify`) and `$undefined`/`$num`/`$utf16` markers are
/// unrepresentable (see crate docs).
pub fn stringify_json(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

/// `stripNullBytes(value)` → `Value`.
///
/// Port of `stripNullBytes` (`src/lib/db/helpers/nullBytes.js`): strings
/// have every `\0` removed (SQLite binds TEXT NUL-terminated); every
/// other value passes through unchanged. Only the top-level value is
/// inspected — matching the JS original, which does not recurse.
/// `$utf16`-marked strings are unrepresentable (see crate docs).
pub fn strip_null_bytes(value: &Value) -> Value {
    match value {
        Value::String(s) if s.contains('\0') => Value::String(s.replace('\0', "")),
        _ => value.clone(),
    }
}
