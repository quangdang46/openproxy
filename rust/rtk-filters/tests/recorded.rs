//! Replay the rust-anything recorded corpus (`cases.jsonl`, 414 cases
//! generated against the JS original) through the typed API.
//!
//! - All filters take `&str` → `String`. Cases whose first argument is
//!   not a JSON string recorded a JS `TypeError` (`input.split is not a
//!   function` etc.) — unrepresentable in the typed API, skipped.
//! - `gitDiff`/`gitLog` take `max_lines: Option<f64>`: absent or the
//!   `{"$undefined":true}` wire marker → `None` (JS default 500/200);
//!   other JSON values go through JS `Number(v)` coercion (`null`→0,
//!   `true`→1, arrays → `Number` of elements, plain objects → `NaN`).
//! - Cases containing wire markers (`$undefined`, `$utf16`, `$num`, …)
//!   in the string args or expected output are skipped — they are
//!   `napi-compat` encodings, not plain JSON.

use filters_rs::{
    build_output, dedup_log, find, git_diff, git_log, git_status, grep, ls, read_numbered,
    search_list, smart_truncate, tree,
};
use serde_json::Value;

const CASES: &str = include_str!("../cases.jsonl");

const MARKER_KEYS: &[&str] = &[
    "$undefined",
    "$num",
    "$bigint",
    "$date",
    "$utf16",
    "$map",
    "$set",
    "$bytes",
    "$buffer",
];

fn is_marker(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.len() == 1
            && o.keys()
                .next()
                .is_some_and(|k| MARKER_KEYS.contains(&k.as_str()))
    })
}

fn contains_marker(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            if is_marker(v) {
                return true;
            }
            o.values().any(contains_marker)
        }
        Value::Array(a) => a.iter().any(contains_marker),
        _ => false,
    }
}

/// JS `Number(v)` for the JSON value domain (no objects with
/// `valueOf`/`Symbol.toPrimitive` exist in plain JSON).
fn js_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_string_to_number(s),
        Value::Array(a) => {
            if a.is_empty() {
                0.0
            } else if a.len() == 1 {
                js_number(&a[0])
            } else {
                f64::NAN
            }
        }
        Value::Object(_) => f64::NAN,
    }
}

/// ECMAScript `Number(string)` for the common JSON-string cases:
/// empty/whitespace → 0, `Infinity`/`+Infinity`/`-Infinity`, decimal,
/// hex `0x`, binary `0b`, octal `0o`. Anything else → `NaN`.
fn js_string_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let lower = t.to_ascii_lowercase();
    if lower == "infinity" || lower == "+infinity" {
        return f64::INFINITY;
    }
    if lower == "-infinity" {
        return f64::NEG_INFINITY;
    }
    if lower == "nan" {
        return f64::NAN;
    }
    // Radix literals (0x/0b/0o) are only recognized WITHOUT a sign in
    // `Number()` — `Number("+0x10")` and `Number("-0x10")` are NaN.
    if !t.starts_with('-') && !t.starts_with('+') {
        if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            return u64::from_str_radix(hex, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN);
        }
        if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
            return u64::from_str_radix(bin, 2)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN);
        }
        if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
            return u64::from_str_radix(oct, 8)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN);
        }
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `max_lines` replay value: absent/`undefined` marker → `None`,
/// anything else → JS `Number()` coercion.
fn max_lines_arg(args: &[Value]) -> Option<f64> {
    match args.get(1) {
        None => None,
        Some(v) => {
            // `{"$undefined":true}` → JS undefined → default param.
            // `{"$num":"NaN"}` / `{"$num":"Infinity"}` are the wire
            // encodings for non-JSON numbers — decode them.
            if let Some(o) = v.as_object() {
                if o.len() == 1 {
                    if o.contains_key("$undefined") {
                        return None;
                    }
                    if let Some(Value::String(s)) = o.get("$num") {
                        return Some(js_string_to_number(s));
                    }
                }
            }
            if is_marker(v) {
                None
            } else {
                Some(js_number(v))
            }
        }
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

        // First arg must be a plain string for the typed API. Non-strings
        // recorded JS TypeErrors (skipped); marker strings are skipped
        // too since `$utf16` etc. are napi-compat encodings.
        let Some(input) = args.first().and_then(Value::as_str) else {
            skipped += 1;
            continue;
        };
        // `$undefined`/`$num` markers on `max_lines` (arg 1) are
        // decodable — see `max_lines_arg`.
        let second_decodable = args.get(1).is_none_or(|v| {
            !contains_marker(v)
                || v.as_object().is_some_and(|o| {
                    o.len() == 1 && (o.contains_key("$undefined") || o.contains_key("$num"))
                })
        });
        if !args.first().is_some_and(|a| !contains_marker(a))
            || !second_decodable
            || args.iter().skip(2).any(contains_marker)
            || expected.is_some_and(contains_marker)
        {
            skipped += 1;
            continue;
        }

        let actual: String = match f {
            "buildOutput" => build_output(input),
            "dedupLog" => dedup_log(input),
            "find" => find(input),
            "gitStatus" => git_status(input),
            "grep" => grep(input),
            "ls" => ls(input),
            "readNumbered" => read_numbered(input),
            "searchList" => search_list(input),
            "smartTruncate" => smart_truncate(input),
            "tree" => tree(input),
            "gitDiff" => git_diff(input, max_lines_arg(&args)),
            "gitLog" => git_log(input, max_lines_arg(&args)),
            other => {
                skipped += 1;
                mismatches.push(format!("unknown fn {other:?}"));
                continue;
            }
        };
        ran += 1;
        if is_error_case {
            mismatches.push(format!("args={args:?}: expected error, got ok {actual:?}"));
        } else {
            let expected_s = expected.and_then(Value::as_str).map(str::to_string);
            if expected_s.as_deref() != Some(actual.as_str()) {
                mismatches.push(format!(
                    "args={args:?}: expected {expected_s:?}, got {actual:?}"
                ));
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
    // The corpus fuzzes argument types: only ~37 cases pass a string
    // first arg (the rest recorded JS TypeErrors, unrepresentable in
    // the typed API). All replayable cases must match.
    assert!(ran >= 30, "only {ran} recorded cases replayed");
}
