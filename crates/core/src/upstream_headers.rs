#![forbid(unsafe_code)]

//! Upstream response-header filtering — `upstreamResponseHeaders`.
//!
//! Real-Rust port of 9router `open-sse/utils/upstreamHeaders.js`, migrated
//! JS wrapper at `js/9router/open-sse/utils/upstreamHeaders.js`.
//!
//! The JS module keeps only the upstream headers safe to forward to the
//! client: `retry-after`, `x-should-retry`, and `anthropic-ratelimit-*`.
//! Its input dispatch (`typeof headers?.forEach === "function"`, the
//! array-throws edge, `Headers`/`Map`/`Set` unwrapping) is adapter
//! mechanics; the domain operation — shared by both JS paths — is
//! filtering `(name, value)` pairs, which is what
//! [`upstream_response_headers`] ports.
//!
//! Semantics, in order, per pair:
//! 1. `name.toLowerCase()` — JS throws `TypeError` on non-string names;
//!    the typed API takes `AsRef<str>` so that case is unrepresentable
//!    (see divergences).
//! 2. Keep the pair iff the lowered name is `retry-after`,
//!    `x-should-retry`, or starts with `anthropic-ratelimit-`, and is
//!    not `__proto__` (an assignment to `out["__proto__"]` would be a
//!    silent no-op on the JS object accumulator — the key is dropped for
//!    every value shape).
//! 3. Duplicate lowered names collapse last-wins **at the first-seen
//!    position**, exactly like re-assigning a property on the JS `{}`
//!    accumulator.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **String-only names.** JS `name.toLowerCase()` throws a `TypeError`
//!   for non-string names (e.g. `Array#forEach` yields a numeric index,
//!   `Map`/`Set` markers can hold non-string keys). `AsRef<str>` makes
//!   that unrepresentable; callers with untrusted names must stringify
//!   or reject upstream.
//! - **`forEach` dispatch stays JS-side.** Plain objects, arrays,
//!   primitives and the `$map`/`$set` wire markers never reach the typed
//!   matching what the JS wrapper computes for real `Headers` input.
//! - **Unicode case folding.** Rust `str::to_lowercase` and JS
//!   `String.prototype.toLowerCase` both implement Unicode default
//!   case conversion; they can differ on a handful of exotic code
//!   points, irrelevant for HTTP header names (ASCII in practice).
//! - **Result shape.** JS returns a plain object (JSON object); the
//!   typed API returns `Vec<(String, V)>` in first-seen order with
//!   last-wins dedup — lossless for consumers that iterate or convert.
//!
//! ## Transition artifacts
//!
//! keep working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and generic — no `serde_json` in
// retains the scaffold's `unsafe` buffer access, so the crate cannot
// carry `#![forbid(unsafe_code)]` until that feature is deleted.

use std::collections::HashMap;

/// Forwarded header names, verbatim from the JS original.
pub const FORWARDED_HEADER_NAMES: [&str; 2] = ["retry-after", "x-should-retry"];

/// Forwarded header-name prefix (`anthropic-ratelimit-*`).
pub const FORWARDED_HEADER_PREFIX: &str = "anthropic-ratelimit-";

/// Whether a lowercased header name is forwarded to the client.
fn is_forwarded(lowered: &str) -> bool {
    FORWARDED_HEADER_NAMES.contains(&lowered) || lowered.starts_with(FORWARDED_HEADER_PREFIX)
}

/// Filter upstream response header pairs down to the forwardable set.
///
/// Port of the pair-filtering core shared by `upstreamResponseHeaders`
/// and its adapter `upstreamResponseHeadersPairs`
/// (`open-sse/utils/upstreamHeaders.js`). Accepts any iterator of
/// `(name, value)` pairs — `Headers::for_each`-style callbacks,
/// `Vec<(String, String)>`, `&[(&str, &Value)]`, etc. Names are
/// lowercased with Unicode case folding before matching; values are
/// carried through untouched (the JS original never inspects them).
///
/// Returns the kept pairs in first-seen order; a repeated lowered name
/// overwrites the earlier value in place (JS object last-wins).
pub fn upstream_response_headers<P, S, V>(pairs: P) -> Vec<(String, V)>
where
    P: IntoIterator<Item = (S, V)>,
    S: AsRef<str>,
{
    let mut out: Vec<(String, V)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (name, value) in pairs {
        let key = name.as_ref().to_lowercase();
        // `__proto__` assignments are silent no-ops on the JS object
        // accumulator; the JS source drops the key explicitly. (It can
        // never match the forwarded set anyway — kept for parity.)
        if key == "__proto__" || !is_forwarded(&key) {
            continue;
        }
        match index.get(&key) {
            Some(&i) => out[i].1 = value,
            None => {
                index.insert(key.clone(), out.len());
                out.push((key, value));
            }
        }
    }
    out
}

// The Rust port of `open-sse/utils/upstreamHeaders.js`.
//
// Replace each `unimplemented!` with the port of the source function. Return `Err` where
// the source throws or raises: the caller gets an error there too. After changing a
// behavior against what the source recorded.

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
pub fn upstream_response_headers_value(headers: Value) -> Result<Value, String> {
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
pub fn upstream_response_headers_pairs_value(pairs: &Value) -> Result<Value, String> {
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
