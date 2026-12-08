//! The Rust port of `open-sse/utils/upstreamHeaders.js`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

#![forbid(unsafe_code)]

use serde_json::{Map, Value};

const FORWARDED: [&str; 2] = ["retry-after", "x-should-retry"];
const FORWARDED_PREFIX: &str = "anthropic-ratelimit-";

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// `name.toLowerCase()` — the callback's first statement, run for every pair
/// before the filter check. Non-string `name` throws in JS.
fn lower_name(name: &Value) -> Result<String, String> {
    match name {
        Value::String(s) => Ok(s.to_lowercase()),
        _ => Err("TypeError: name.toLowerCase is not a function".into()),
    }
}

/// Shared filter: keeps `retry-after`, `x-should-retry`, and
/// `anthropic-ratelimit-*` (case-insensitive via `toLowerCase`). `__proto__`
/// assignments are silent no-ops in JS (`out["__proto__"] = <string>`), so the
/// key is dropped here for every value shape.
fn collect(pairs: impl IntoIterator<Item = (Value, Value)>) -> Result<Value, String> {
    let mut out = Map::new();
    for (name, value) in pairs {
        let key = lower_name(&name)?;
        if (FORWARDED.contains(&key.as_str()) || key.starts_with(FORWARDED_PREFIX))
            && key != "__proto__"
        {
            out.insert(key, value);
        }
    }
    Ok(Value::Object(out))
}

/// Port of `upstreamResponseHeaders` (`upstreamHeaders.js:4`).
///
/// JS: `if (typeof headers?.forEach !== "function") return {}`. JSON-representable
/// values with a `forEach` method are Array, Map (`$map`), and Set (`$set`);
/// everything else returns `{}`.
pub fn upstream_response_headers(headers: Value) -> Result<Value, String> {
    match &headers {
        Value::Array(items) => {
            if items.is_empty() {
                return Ok(Value::Object(Map::new()));
            }
            // Array#forEach calls back (element, index): `name` is a Number,
            // so `name.toLowerCase` throws on the first element.
            Err("TypeError: name.toLowerCase is not a function".into())
        }
        Value::Object(_) => {
            if let Some(m) = marker(&headers, "$map") {
                // Map#forEach: callback (value, key) → name = key.
                let pairs = m.as_array().map(|a| {
                    a.iter().filter_map(|p| {
                        let kv = p.as_array()?;
                        Some((kv.first()?.clone(), kv.get(1)?.clone()))
                    })
                });
                match pairs {
                    Some(pairs) => collect(pairs.collect::<Vec<_>>()),
                    None => Ok(Value::Object(Map::new())),
                }
            } else if let Some(s) = marker(&headers, "$set") {
                // Set#forEach: callback (value, value) → name = value.
                match s.as_array() {
                    Some(items) => collect(
                        items
                            .iter()
                            .map(|v| (v.clone(), v.clone()))
                            .collect::<Vec<_>>(),
                    ),
                    None => Ok(Value::Object(Map::new())),
                }
            } else {
                Ok(Value::Object(Map::new()))
            }
        }
        _ => Ok(Value::Object(Map::new())),
    }
}

/// Adapter-only entry: `headers` already flattened to `[[name, value], ...]`
/// by the JS side (real `Headers`/forEach objects cannot cross the bridge).
/// Same filter semantics; `name` still goes through `toLowerCase`.
pub fn upstream_response_headers_pairs(pairs: &Value) -> Result<Value, String> {
    let items = pairs.as_array();
    let flat = items.map(|a| {
        a.iter()
            .filter_map(|p| {
                let kv = p.as_array()?;
                Some((kv.first()?.clone(), kv.get(1)?.clone()))
            })
            .collect::<Vec<_>>()
    });
    match flat {
        Some(pairs) => collect(pairs),
        None => Ok(Value::Object(Map::new())),
    }
}
