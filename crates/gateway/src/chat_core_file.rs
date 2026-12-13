//! The Rust port of `open-sse/handlers/chatCore.js`.
//!
//! `stripContinuityFields` and `isTokenExpiringSoon` are portable;
//! `handleChatCore` is not-wired (executor/translator/token-refresh/usageDb IO).
//!
//! `isTokenExpiringSoon` reads `Date.now()` → `pinned::now_ms()`
//! this crate pins via `pinned.json` + `pin-clock.preload.mjs` because the
//!
//! `new Date(x)` semantics are ported in `src/port/time.rs` (V8 `Date.parse`
//! ISO + legacy subsets, host-TZ local times via chrono) — copied verbatim
//! from `rust/account-fallback/src/time.rs`. `ToNumber(string)` lives in
//! `src/port/num.rs` (same provenance).

mod num;
mod pinned;
mod time;

use serde_json::Value;

use self::num::js_str_to_number;
use self::time::{js_date_parse_str, js_date_parse_units, time_clip};

// ---- shared JS-semantics helpers (same conventions as sibling crates) ---------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else if marker(v, "$function").is_some() {
                "function"
            } else {
                "object"
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "function" => true,
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `String(v)` / template `${v}` for the JSON-representable subset.
fn js_to_string(v: &Value) -> String {
    js_to_string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

/// Same, preserving UTF-16 units (lone surrogates stay distinct).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "function" => {
            // Function#toString is source text; every consumer here feeds it
            // to Date.parse/ToNumber which yield NaN for source text anyway,
            // so the exact spelling is unobservable.
            Some("function".encode_utf16().collect())
        }
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; only ever feeds
                // concat-then-parse paths that yield NaN regardless.
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(
                    bytes
                        .iter()
                        .map(|b| {
                            js_values::js::as_number(b)
                                .map(|n| {
                                    if !n.is_finite() {
                                        0u8
                                    } else {
                                        n.trunc().rem_euclid(256.0) as u8
                                    }
                                })
                                .unwrap_or(0)
                                .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                        .encode_utf16()
                        .collect(),
                )
            } else {
                match v {
                    Value::Array(items) => {
                        // Array#toString = join(",") — null/undefined → "".
                        let mut out = String::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            if !is_nullish(x) {
                                out.push_str(&js_to_string(x));
                            }
                        }
                        Some(out.encode_utf16().collect())
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "string" => Some(js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

/// JS `ToNumber(v)` for the `<` comparison's right operand: ToPrimitive with
/// number hint, then ToNumber. BigInt is handled by the caller (relational
/// `<` compares BigInt mathematically instead of throwing).
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                // Date's [Symbol.toPrimitive]("number") → valueOf → epoch ms;
                // parsing the ISO spelling yields the same instant.
                js_date_parse_str(d)
            } else {
                js_str_to_number(&js_to_string(v))
            }
        }
        "number" => js_values::js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => js_str_to_number(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "bigint" => f64::NAN, // caller special-cases
        _ => f64::NAN,
    }
}

/// `new Date(v).getTime()` → epoch ms, NaN when invalid. BigInt throws.
/// (Same semantics as `account-fallback`'s `js_date_get_time`.)
fn js_date_get_time(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "number" => Ok(time_clip(js_values::js::as_number(v).unwrap_or(f64::NAN))),
        "string" => Ok(js_date_parse_units(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "undefined" => Ok(f64::NAN),
        "function" => {
            // ToPrimitive(fn, number) → fn.toString() → Date.parse(source) → NaN.
            Ok(js_date_parse_str(&js_to_string(v)))
        }
        "object" => {
            if v.is_null() {
                return Ok(0.0);
            }
            if let Some(n) = js_values::js::as_number(v) {
                return Ok(time_clip(n));
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(js_date_parse_units(&units));
            }
            if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                return Ok(if d == "Invalid" {
                    f64::NAN
                } else {
                    js_date_parse_str(d)
                });
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Cannot convert a BigInt value to a number".into());
            }
            // Other objects → ToPrimitive → string → parse (≈ always NaN).
            Ok(js_date_parse_str(&js_to_string(v)))
        }
        _ => Ok(f64::NAN),
    }
}

// ---- stripContinuityFields -------------------------------------------------------

/// Port of `stripContinuityFields` (`chatCore.js:53`).
///
/// `if (!body || !Array.isArray(body.messages)) return body;` then deletes
/// `encrypted_content`/`reasoning_encrypted_content` from every object message,
/// in place, and returns `body`.
pub fn strip_continuity_fields_value(mut body: Value) -> Result<Value, String> {
    if !js_truthy(&body) {
        return Ok(body);
    }
    // `body.messages` — only plain objects can carry the property; primitives
    // (string/number/bool) and arrays read `undefined` here in practice
    // (JSON cannot express extra array props), matching `Array.isArray` → false.
    let is_array = matches!(safe_prop(&body, "messages"), Some(Value::Array(_)));
    if !is_array {
        return Ok(body);
    }
    if let Value::Object(o) = &mut body
        && let Some(Value::Array(msgs)) = o.get_mut("messages")
    {
        for msg in msgs.iter_mut() {
            // `msg && typeof msg === "object"` — functions/arrays pass the
            // typeof check in JS but `delete` on a function's props or an
            // array's absent keys is unobservable here; only plain objects
            // can hold the two fields over JSON.
            if js_truthy(msg)
                && js_typeof(msg) == "object"
                && let Value::Object(m) = msg
            {
                m.remove("encrypted_content");
                m.remove("reasoning_encrypted_content");
            }
        }
    }
    Ok(body)
}

// ---- isTokenExpiringSoon ---------------------------------------------------------

/// Port of `isTokenExpiringSoon` (`chatCore.js:541`).
///
/// `if (!expiresAt) return false;` then
/// `new Date(expiresAt).getTime() - Date.now() < bufferMs` with
/// `bufferMs = 5 * 60 * 1000` when the argument is `undefined` (missing or
/// explicit). `Date.now()` reads `pinned::now_ms()`.
pub fn is_token_expiring_soon_value(expires_at: Value, buffer_ms: Value) -> Result<Value, String> {
    if !js_truthy(&expires_at) {
        return Ok(Value::Bool(false));
    }
    let t = js_date_get_time(&expires_at)?;
    let diff = t - pinned::now_ms();

    // `bufferMs = 5 * 60 * 1000` default applies only for `undefined`.
    let buf = if is_undef(&buffer_ms) {
        300_000.0
    } else if js_typeof(&buffer_ms) == "bigint" {
        // Relational `<` never throws on BigInt: mathematical comparison.
        // Approximate the BigInt as f64 (exact below 2^53).
        match marker(&buffer_ms, "$bigint").and_then(|b| b.as_str()) {
            Some(s) => s.parse::<f64>().unwrap_or(f64::NAN),
            None => f64::NAN,
        }
    } else {
        js_to_number(&buffer_ms)
    };

    // `diff < buf`: NaN on either side → false (JS semantics).
    Ok(Value::Bool(diff < buf))
}

// ---- typed wrappers (from former lib.rs) ----
// JS-semantics scaffold. Typed API delegates to the graduated
// transition. `js-bridge` is a plain dependency because `port.rs`
// uses its JS-semantics helpers (`crate::js`).
//
// expectations. Errors carry the JS message verbatim
// (`Err(String)`); comparisons in tests are modulo the
// `TypeError: ` prefix and int/float normalization.

/// `strip_continuity_fields` — delegates to the graduated `port::` implementation.
pub fn strip_continuity_fields(body: &Value) -> Result<Value, String> {
    strip_continuity_fields_value(body.clone())
}

/// `is_token_expiring_soon` — delegates to the graduated `port::` implementation.
pub fn is_token_expiring_soon(expires_at: &Value, buffer_ms: &Value) -> Result<Value, String> {
    is_token_expiring_soon_value(expires_at.clone(), buffer_ms.clone())
}
