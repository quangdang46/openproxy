//! Replay the rust-anything recorded corpus (`cases.jsonl`, 116 cases
//! generated against the JS original) through the typed API.
//!
//! `hasUnicodePropertyEscape` takes any value → bool. `stripCodexUnsupportedPatterns`
//! takes `(schema, stats)`; the recorded `ok` is the stripped schema —
//! the `stats.removed` mutation is caller-side and invisible to `ok`.
//! `$undefined` stats args map to "no stats" (the JS default `{removed:0}`
//! behaves identically for the recorded outcomes). Any other wire marker
//! is unrepresentable and the case is skipped — the corpus contains only
//! `$undefined`.

use codextoolschema_rs::{has_unicode_property_escape, strip_codex_unsupported_patterns};
use serde_json::Value;

const CASES: &str = include_str!("../cases.jsonl");

/// True when `v` (or a nested value) is a single-key wire-marker object.
fn has_marker(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            o.keys().any(|k| k.starts_with('$')) || o.values().any(has_marker)
        }
        Value::Array(a) => a.iter().any(has_marker),
        _ => false,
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
        let args = case
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (Some(first), Some(expected)) = (args.first(), case.get("ok")) else {
            skipped += 1;
            continue;
        };
        // Recorded corpus has no `error` cases; belt-and-braces skip.
        if case.get("error").is_some() {
            skipped += 1;
            continue;
        }

        let actual = match f {
            "hasUnicodePropertyEscape" => {
                if has_marker(first) {
                    skipped += 1;
                    continue;
                }
                Value::Bool(has_unicode_property_escape(first))
            }
            "stripCodexUnsupportedPatterns" => {
                // stats arg is ignored by the typed API (mutation is
                // caller-side); only $undefined/other markers matter for
                // the schema arg.
                if has_marker(first) {
                    skipped += 1;
                    continue;
                }
                strip_codex_unsupported_patterns(first).schema
            }
            _ => {
                skipped += 1;
                mismatches.push(format!("unknown fn {f:?}"));
                continue;
            }
        };

        if actual == *expected {
            ran += 1;
        } else {
            mismatches.push(format!(
                "{f} args={:?}: expected {}, got {}",
                args, expected, actual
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
    assert!(ran >= 110, "only {ran} recorded cases replayed");
}
