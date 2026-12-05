//! Replay the rust-anything recorded corpus (`cases.jsonl`, 12 cases
//! generated against the JS original) through the typed API.
//!
//! The JS original coerces its argument via `String(value ?? "")` before
//! slugifying. This harness reproduces that coercion for **plain JSON**
//! values (null→"", bool→"true"/"false", number→JS formatting, string
//! verbatim, array→`,`-join with null→"", object→`"[object Object]"`)
//! and replays `slugify_path` on the result. Wire-marker objects
//! (`$num`, `$utf16`, …) and number shapes where JS/Rust formatting can
//! diverge (exponent notation, `-0`) are skipped and counted.

use commandcodeheaders_rs::slugify_path;
use serde_json::Value;

const CASES: &str = include_str!("../cases.jsonl");

/// Single-key object whose only key starts with `$` — wire marker.
fn is_marker(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$'))
    })
}

/// `String(v ?? "")` for plain JSON values; `None` when the JS
/// coercion is not faithfully reproducible (markers, exotic numbers).
fn js_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some(String::new()),
        Value::Bool(b) => Some(b.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => js_number(n),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for x in items {
                // Array#join renders null/undefined as "".
                if x.is_null() {
                    parts.push(String::new());
                } else {
                    parts.push(js_string(x)?);
                }
            }
            Some(parts.join(","))
        }
        // Plain objects stringify to "[object Object]"; marker objects
        // ($num/$utf16/…) encode non-JSON values — skip.
        Value::Object(_) if is_marker(v) => None,
        Value::Object(_) => Some("[object Object]".to_string()),
    }
}

/// JS `String(number)` for the shapes plain JSON can express. `None`
/// for exponent-notation / signed-zero edges the typed API leaves to the
/// caller anyway.
fn js_number(n: &serde_json::Number) -> Option<String> {
    if let Some(i) = n.as_i64() {
        return Some(i.to_string());
    }
    if let Some(u) = n.as_u64() {
        return Some(u.to_string());
    }
    let f = n.as_f64()?;
    if f == 0.0 {
        return Some("0".to_string()); // JS String(-0) === "0"
    }
    if f == f.trunc() && f.abs() < 1e21 {
        return Some(format!("{f:.0}"));
    }
    if f.abs() >= 1e21 || f.abs() < 1e-6 {
        return None; // JS exponent notation — not reproduced here
    }
    Some(format!("{f}"))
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
        let args = case
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (Some(value), Some(expected)) = (args.first(), case.get("ok")) else {
            skipped += 1;
            continue;
        };
        if f != "slugifyPath" {
            skipped += 1;
            mismatches.push(format!("unknown fn {f:?}"));
            continue;
        }
        let Some(expected) = expected.as_str() else {
            skipped += 1;
            continue;
        };
        let Some(input) = js_string(value) else {
            skipped += 1;
            continue;
        };

        ran += 1;
        let actual = slugify_path(&input);
        if actual != expected {
            mismatches.push(format!(
                "args={args:?}: expected {expected:?}, got {actual:?} (input {input:?})"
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
    assert!(ran >= 10, "only {ran} recorded cases replayed");
}
