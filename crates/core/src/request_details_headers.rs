#![forbid(unsafe_code)]

//! The Rust port of `sanitizeHeaders` in `src/lib/db/repos/requestDetailsRepo.js:61`
//! (requestDetailsRepo.js:56-66), reachable in JS only through
//! `export const __test__ = { sanitizeHeaders }` — a test hook, not a named
//! export, so the bridge cannot see it; this crate is hand-scaffolded on the
//! `web-login-config` skeleton.
//!
//! ```js
//! function sanitizeHeaders(headers) {
//!   if (!headers || typeof headers !== "object") return {};
//!   const sensitiveKeys = ["authorization", "x-api-key", "cookie", "token", "api-key"];
//!   const sanitized = { ...headers };
//!   for (const key of Object.keys(sanitized)) {
//!     if (sensitiveKeys.some((s) => key.toLowerCase().includes(s))) delete sanitized[key];
//!   }
//!   return sanitized;
//! }
//! ```
//!
//! Semantics replicated:
//! - Falsy or non-`object` `typeof` → `{}`. Every primitive (string, number,
//!   boolean, bigint, symbol, function, undefined) lands here; only arrays and
//!   objects survive to the spread.
//! - `{ ...headers }` copies own enumerable string-keyed properties. Recorded
//!   marker objects are first interpreted the way the recorder's `dec()`
//!   revives them (`$undefined`, `$num`, `$bigint`, `$utf16`, `$map`, `$set`,
//!   `$date`, `$bytes`, `$buffer`, in that order): Dates/Maps/Sets/RegExps
//!   have no enumerable own props → `{}`; `Uint8Array`/`Buffer` spread to
//!   `{"0": b0, ...}` index props; primitives → `{}`.
//! - `Object.keys` order is JS canonical: array-index keys (`"0"`..`"4294967294"`,
//!   no leading zeros) ascending first, then remaining string keys in
//!   insertion order. The wire already delivers that order, but hand-written
//!   inputs may not — the port re-canonicalizes.
//! - `key.toLowerCase()` is Unicode default lowercasing (Rust `to_lowercase`
//!   matches for the ASCII sensitive needles; `includes` is a plain substring
//!   test on the lowered key).
//!
//! Known marker-collision limit (same as every JSON-wire crate): a genuine
//! plain object shaped exactly like a single-key marker (e.g. `{"$date": "x"}`)
//! is indistinguishable from the marked value and takes the marked path.

use serde_json::{Map, Value, json};

/// `sensitiveKeys` (requestDetailsRepo.js:62), all lowercase ASCII.
const SENSITIVE_KEYS: [&str; 5] = ["authorization", "x-api-key", "cookie", "token", "api-key"];

#[derive(Clone, Copy, PartialEq)]
enum Marked {
    /// `undefined` / number / bigint / string / Date / Map / Set → not a
    /// spreadable plain object (all yield `{}` here).
    Empty,
    /// `Uint8Array` (`$bytes`) or `Buffer` (`$buffer`): spreads to index props.
    ByteArray(&'static str),
}

fn marker_kind(o: &Map<String, Value>) -> Option<Marked> {
    // then `'$num' in v`, `'$bigint' in v`, `'$utf16' in v`, `'$map' in v`,
    // `'$set' in v`, `'$date' in v`, `'$bytes' in v`, `'$buffer' in v`.
    if o.get("$undefined").is_some_and(js_truthy) {
        return Some(Marked::Empty);
    }
    for key in ["$num", "$bigint", "$utf16", "$map", "$set", "$date"] {
        if o.contains_key(key) {
            return Some(Marked::Empty);
        }
    }
    if o.contains_key("$bytes") {
        return Some(Marked::ByteArray("$bytes"));
    }
    if o.contains_key("$buffer") {
        return Some(Marked::ByteArray("$buffer"));
    }
    None
}

/// JS truthiness of a structured value: objects (including marker objects that
/// did not match a known marker) are always truthy; `{"$undefined": true}` and
/// `{"$num": "NaN"|"-0"}` stand for falsy primitives.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$undefined") {
                    return false;
                }
                if let Some(x) = o.get("$num").and_then(Value::as_str) {
                    return !matches!(x, "NaN" | "-0");
                }
            }
            true
        }
    }
}

/// The own enumerable string-keyed properties `{ ...headers }` would copy, or
/// `None` when the JS side returns `{}` before/without spreading (falsy or
/// non-object `typeof`, or an object with no enumerable own props).
fn spread_props(headers: &Value) -> Option<Vec<(String, Value)>> {
    match headers {
        Value::Array(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect(),
        ),
        Value::Object(o) => match marker_kind(o) {
            Some(Marked::Empty) => None,
            Some(Marked::ByteArray(key)) => {
                let bytes = o.get(key).and_then(Value::as_array);
                Some(
                    bytes
                        .map(|b| {
                            b.iter()
                                .enumerate()
                                .map(|(i, v)| (i.to_string(), v.clone()))
                                .collect()
                        })
                        .unwrap_or_default(),
                )
            }
            None => Some(o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        },
        // Primitives: falsy → `!headers`; truthy → `typeof !== "object"`.
        _ => None,
    }
}

/// Whether `k` is a JS array index: canonical `ToUint32` string, `"0"`..`"4294967294"`,
/// no leading zeros. Such keys sort numerically before all other string keys.
fn array_index(k: &str) -> Option<u32> {
    if k.is_empty() || k.len() > 10 || (k.len() > 1 && k.starts_with('0')) {
        return None;
    }
    if !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    // `ToUint32(k) !== 2**32 - 1` and `ToString(ToUint32(k)) === k`.
    (n < u32::MAX as u64).then_some(n as u32)
}

/// `sanitizeHeaders(headers)` — requestDetailsRepo.js:61.
pub fn sanitize_headers(headers: Value) -> Result<Value, String> {
    let Some(props) = spread_props(&headers) else {
        return Ok(json!({}));
    };
    // `{ ...headers }` then delete sensitive keys; `Object.keys` order is
    // canonical (array indices ascending, then insertion order).
    let kept: Vec<(String, Value)> = props
        .into_iter()
        .filter(|(k, _)| {
            let lower = k.to_lowercase();
            !SENSITIVE_KEYS.iter().any(|s| lower.contains(s))
        })
        .collect();
    // Re-canonicalize: stable partition into index keys (sorted numerically)
    // and the rest (received order preserved).
    let mut indexed: Vec<(u32, String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in kept {
        match array_index(&k) {
            Some(i) => indexed.push((i, k, v)),
            None => rest.push((k, v)),
        }
    }
    indexed.sort_by_key(|(i, _, _)| *i);
    let mut out = Map::new();
    for (_, k, v) in indexed {
        out.insert(k, v);
    }
    for (k, v) in rest {
        out.insert(k, v);
    }
    Ok(Value::Object(out))
}
