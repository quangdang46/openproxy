//! Replay the rust-anything recorded corpus (`cases.jsonl`, 461 cases
//! generated against the JS original `autoDetectFilter`) through the
//! typed API.
//!
//! - `text` must be a JS string — `&str` covers it; the ~11 non-string
//!   cases are the JS `text.length`/`text.slice`/`head.split`
//!   TypeErrors and coercion paths, unrepresentable in the typed API
//!   (skipped + counted).
//! - Expected `{"$function":"<name>"}` maps to the camelCase filter
//!   function name (`gitLog`, `gitDiff`, …); expected `null` maps to
//!   `None`. We compare via `RtkFilter::as_str()` kebab name → fn name.
//! - Wire markers anywhere skip the case.

use rtkautodetect_rs::{RtkFilter, auto_detect_filter_name};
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
    "$aliasproto",
    "$function",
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

/// kebab filter name → camelCase JS function name (FILTERS → BY_NAME).
fn fn_name(filter: RtkFilter) -> &'static str {
    match filter {
        RtkFilter::GitLog => "gitLog",
        RtkFilter::GitDiff => "gitDiff",
        RtkFilter::GitStatus => "gitStatus",
        RtkFilter::BuildOutput => "buildOutput",
        RtkFilter::Grep => "grep",
        RtkFilter::Find => "find",
        RtkFilter::Tree => "tree",
        RtkFilter::Ls => "ls",
        RtkFilter::SearchList => "searchList",
        RtkFilter::ReadNumbered => "readNumbered",
        RtkFilter::DedupLog => "dedupLog",
        RtkFilter::SmartTruncate => "smartTruncate",
    }
}

#[test]
fn recorded_cases_replay() {
    let mut total = 0usize;
    let mut replayed = 0usize;
    let mut skipped_nonstring = 0usize;
    let mut skipped_marker = 0usize;
    let mut mismatches = 0usize;

    for line in CASES.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line).expect("case line is JSON");
        assert_eq!(case["fn"], "autoDetectFilter");
        let args = case["args"].as_array().expect("args array");

        let Some(Value::String(text)) = args.first() else {
            skipped_nonstring += 1;
            continue;
        };
        if contains_marker(&case["args"]) {
            skipped_marker += 1;
            continue;
        }
        // Error cases are all non-string args (already skipped); a
        // string arg never throws in JS.
        if case.get("error").is_some() {
            skipped_nonstring += 1;
            continue;
        }

        replayed += 1;
        let actual = auto_detect_filter_name(text);
        let ok = match (&case["ok"], actual) {
            (Value::Null, None) => true,
            (Value::Object(o), Some(f)) => {
                o.len() == 1
                    && o.get("$function")
                        .and_then(Value::as_str)
                        .is_some_and(|name| name == fn_name(f))
            }
            _ => false,
        };
        if !ok {
            mismatches += 1;
            eprintln!(
                "MISMATCH arg={text:?} expected={} got={:?}",
                case["ok"],
                actual.map(|f| fn_name(f))
            );
        }
    }

    eprintln!(
        "total={total} replayed={replayed} skipped_nonstring={skipped_nonstring} \
         skipped_marker={skipped_marker} mismatches={mismatches}"
    );
    assert_eq!(mismatches, 0, "{mismatches} recorded cases diverged");
    assert!(replayed >= 400, "only {replayed} cases replayed");
}
