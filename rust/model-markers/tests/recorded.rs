//! Replay the rust-anything recorded corpus (`cases.jsonl`, 12 cases
//! generated against the JS original) through the typed API.
//!
//! The typed API is string-only: the JS original passes non-string
//! arguments through as `{model: <arg>, contextMarker: null}`, which the
//! typed domain cannot express — those cases are skipped and counted.
//! String cases must match `{model, contextMarker}` exactly.

use modelmarkers_rs::{ContextMarker, strip_model_context_marker};
use serde_json::Value;

const CASES: &str = include_str!("../cases.jsonl");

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

        // Only plain JSON strings are representable as `&str`.
        let Some(input) = case
            .get("args")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
        else {
            skipped += 1;
            continue;
        };
        let Some(expected) = case.get("ok") else {
            skipped += 1;
            continue;
        };

        ran += 1;
        let actual = strip_model_context_marker(input);
        let expected_model = expected.get("model").and_then(Value::as_str);
        let expected_marker = expected.get("contextMarker");

        let marker_ok = match expected_marker {
            Some(Value::Null) | None => actual.context_marker.is_none(),
            Some(Value::String(s)) if s == "1m" => {
                actual.context_marker == Some(ContextMarker::Context1m)
            }
            _ => false,
        };
        if expected_model != Some(actual.model.as_str()) || !marker_ok {
            mismatches.push(format!(
                "input={input:?}: expected {expected}, got {actual:?}"
            ));
        }
    }

    eprintln!(
        "recorded cases: {total} total, {ran} replayed, {skipped} skipped (non-string JS passthrough)"
    );
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches[..mismatches.len().min(10)].join("\n")
    );
    // The corpus is mostly non-string fuzz; guard against zero coverage.
    assert!(ran >= 1, "only {ran} recorded cases replayed");
}
