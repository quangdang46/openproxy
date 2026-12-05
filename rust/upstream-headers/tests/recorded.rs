//! Replay the rust-anything recorded corpus (`cases.jsonl`, 25 cases
//! generated against the JS original) through the typed API.
//!
//! The recorded argument is the raw `headers` value. Only the
//! `$map`/`$set` single-key wire markers decode to `(name, value)` pairs
//! the typed API accepts; plain objects, primitives and empty arrays have
//! no `forEach` in JS and yield `{}` — replayed as empty pair lists.
//! Non-empty arrays and malformed markers make the JS original throw
//! (recorded as `"error"`, not `"ok"`) or hit non-string-name
//! `TypeError`s — those cases carry no `ok` and are skipped. All recorded
//! `ok` values are `{}`, which asserts the filter produced nothing.

use serde_json::{Map, Value};
use upstreamheaders_rs::upstream_response_headers;

const CASES: &str = include_str!("../cases.jsonl");

/// Single-key object whose only key is `key` — the wire-marker encoding.
fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// Decode the recorded `headers` argument into `(name, value)` pairs the
/// way the JS `forEach` dispatch would. `None` = not representable in the
/// typed API (JS throws or the name is not a string).
fn decode_pairs(headers: &Value) -> Option<Vec<(String, Value)>> {
    match headers {
        // Array#forEach yields (element, index) — a numeric `name`, so
        // `toLowerCase` throws on the first element. Only the empty array
        // survives (no callbacks → `{}`).
        Value::Array(items) => {
            if items.is_empty() {
                Some(Vec::new())
            } else {
                None
            }
        }
        Value::Object(_) => {
            if let Some(m) = marker(headers, "$map") {
                // Map#forEach: callback (value, key) → name = key.
                let entries = m.as_array()?;
                let mut pairs = Vec::new();
                for p in entries {
                    // The scaffold drops malformed entries before the
                    // name check (filter_map); a surviving non-string
                    // name makes JS `toLowerCase` throw → unrepresentable.
                    let Some(kv) = p.as_array() else { continue };
                    let Some(name_v) = kv.first() else { continue };
                    let name = name_v.as_str()?;
                    let Some(value) = kv.get(1) else { continue };
                    pairs.push((name.to_string(), value.clone()));
                }
                Some(pairs)
            } else if let Some(s) = marker(headers, "$set") {
                // Set#forEach: callback (value, value) → name = value.
                let items = s.as_array()?;
                let mut pairs = Vec::new();
                for v in items {
                    let name = v.as_str()?.to_string(); // non-string → JS TypeError
                    pairs.push((name, v.clone()));
                }
                Some(pairs)
            } else {
                // Plain objects have no `forEach` → `{}`.
                Some(Vec::new())
            }
        }
        // Primitives have no `forEach` → `{}`.
        _ => Some(Vec::new()),
    }
}

#[test]
fn recorded_cases_match() {
    let mut total = 0usize;
    let mut ran = 0usize;
    let mut skipped = 0usize;
    let mut mismatches = Vec::new();

    for line in CASES.lines() {
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line).expect("cases.jsonl is valid JSON");
        let f = case.get("fn").and_then(Value::as_str).unwrap_or("");
        if f != "upstreamResponseHeaders" {
            skipped += 1;
            mismatches.push(format!("unknown fn {f:?}"));
            continue;
        }
        let args = case
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(headers) = args.first() else {
            skipped += 1;
            continue;
        };
        // Only successful (`ok`) recordings are replayable; `error`
        // recordings exercise JS throws the typed API cannot express.
        let Some(expected) = case.get("ok") else {
            skipped += 1;
            continue;
        };
        let Some(pairs) = decode_pairs(headers) else {
            skipped += 1;
            continue;
        };

        ran += 1;
        let out = upstream_response_headers(pairs.iter().map(|(n, v)| (n.as_str(), v)));
        // Fold the pair list back into the JS object shape for comparison
        // (last-wins on duplicates, as the accumulator does).
        let mut obj = Map::new();
        for (k, v) in out {
            obj.insert(k, v.clone());
        }
        let actual = Value::Object(obj);
        if actual != *expected {
            mismatches.push(format!(
                "args={args:?}: expected {expected}, got {actual}"
            ));
        }
    }

    eprintln!("recorded cases: {total} total, {ran} replayed, {skipped} skipped");
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches[..mismatches.len().min(10)].join("\n")
    );
    assert!(ran >= 15, "only {ran} recorded cases replayed");
}
