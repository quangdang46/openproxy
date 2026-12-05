//! Replay the rust-anything recorded corpus (`cases.jsonl`, 913 cases
//! generated against the JS original) through the typed API.
//!
//! Args are fed to `port::*` verbatim: the `js-bridge` helpers natively
//! understand the wire-marker objects (`$undefined`, `$num`, `$utf16`,
//! …) that `cases.jsonl` uses to encode non-plain-JSON JS values, and
//! `port` emits the same markers in its `Value` output — so marker
//! cases replay without skipping.
//!
//! Special cases:
//! - `estimateUsage`'s third arg is `Option<String>`: absent or the
//!   `{"$undefined":true}` marker → `None`; a JSON string → `Some`;
//!   anything else (recorded non-string JS values) is skipped.
//! - Recorded `error` cases assert the typed API returns `Err`.
//! - `canonicalizeUsage` returns `Result<Option<Value>>`: recorded
//!   `ok: null` ↔ `Ok(None)`, any other `ok` ↔ `Ok(Some(v))`.

use serde_json::Value;
use usagetracking_rs::{
    add_buffer_to_usage, canonicalize_usage, estimate_input_tokens, estimate_output_tokens,
    estimate_usage, extract_usage, filter_usage_for_format, format_usage, has_valid_usage,
    merge_usage, normalize_usage,
};

const CASES: &str = include_str!("../cases.jsonl");

fn is_undef_marker(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true))
    })
}

/// JS-value equality: numbers compare as `f64` (JS has only doubles —
/// `9007199254740992` and `9007199254740992.0` are the same JS number
/// but different `serde_json::Number` representations).
fn js_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x.as_f64() == y.as_f64() || (x.as_f64().is_some_and(|f| f.is_nan())
                && y.as_f64().is_some_and(|f| f.is_nan()))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| js_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| js_eq(v, w)))
        }
        _ => a == b,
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
        let expected = case.get("ok");
        let is_error_case = case.get("error").is_some();

        // `estimateUsage` arg 3 → Option<String>
        let tf_arg = |i: usize| -> Option<Option<String>> {
            match args.get(i) {
                None => Some(None),
                Some(v) if is_undef_marker(v) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                Some(_) => None, // non-string JS value: unrepresentable
            }
        };

        ran += 1;
        let actual: Result<Value, String> = match f {
            "addBufferToUsage" => add_buffer_to_usage(args[0].clone()),
            "filterUsageForFormat" => filter_usage_for_format(args[0].clone(), args[1].clone()),
            "normalizeUsage" => normalize_usage(args[0].clone()),
            "canonicalizeUsage" => canonicalize_usage(args[0].clone())
                .map(|opt| opt.unwrap_or(Value::Null)),
            "hasValidUsage" => has_valid_usage(args[0].clone()),
            "extractUsage" => extract_usage(args[0].clone()),
            "mergeUsage" => merge_usage(args[0].clone(), args[1].clone()),
            "estimateInputTokens" => estimate_input_tokens(args[0].clone()),
            "estimateOutputTokens" => estimate_output_tokens(args[0].clone()),
            "formatUsage" => format_usage(args[0].clone(), args[1].clone(), args[2].clone()),
            "estimateUsage" => match tf_arg(2) {
                Some(tf) => estimate_usage(args[0].clone(), args[1].clone(), tf),
                None => {
                    skipped += 1;
                    ran -= 1;
                    continue;
                }
            },
            other => {
                skipped += 1;
                ran -= 1;
                mismatches.push(format!("unknown fn {other:?}"));
                continue;
            }
        };

        if is_error_case {
            if actual.is_ok() {
                mismatches.push(format!(
                    "args={args:?}: expected error, got ok {:?}",
                    actual.unwrap()
                ));
            }
        } else {
            match actual {
                Ok(v) => {
                    // serde_json `Value` equality treats `{"$num":"NaN"}`
                    // objects literally — which is exactly what `port`
                    // produces, matching the recorded encoding.
                    if !expected.is_some_and(|e| js_eq(e, &v)) {
                        mismatches.push(format!(
                            "args={args:?}: expected {expected:?}, got {v:?}"
                        ));
                    }
                }
                Err(e) => mismatches.push(format!(
                    "args={args:?}: expected ok {expected:?}, got error {e:?}"
                )),
            }
        }
    }

    eprintln!("recorded cases: {total} total, {ran} replayed, {skipped} skipped");
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches[..mismatches.len().min(10)].join("\n")
    );
    assert!(ran >= 800, "only {ran} recorded cases replayed");
}
