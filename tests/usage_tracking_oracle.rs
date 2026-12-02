//! Oracle replay for the `usage-tracking` crate inside openproxy.
//!
//! `tests/fixtures/usage-tracking-cases.jsonl` is a byte-for-byte copy of
//! `rust/usage-tracking/cases.jsonl` — the 913 cases recorded by
//! `rust-anything record` against the 9router JS original
//! (`open-sse/utils/usageTracking.js`). Each line is
//! `{"fn": <export>, "args": [...], "ok": <value>}` (or `"error"`). Args and
//! expected values ride the rust-anything wire domain, so marker objects
//! like `{"$num": "NaN"}` or `{"$undefined": true}` appear verbatim and are
//! passed to `usage_tracking::port::*` unchanged.
//!
//! This proves the crate — now the implementation behind
//! `core::translator::response::usage`'s leaf functions — reproduces the
//! recorded JS behavior when linked as a path dependency. Regenerate the
//! fixture by re-copying `cases.jsonl` after re-recording the crate; do NOT
//! edit it by hand.

use serde_json::Value;

/// The crate's `port::*` fns return JS-style error strings that may carry a
/// leading error-name prefix (`"TypeError: …"`). The N-API adapter
/// (`rust/usage-tracking/index.cjs` `jsError`) strips that prefix and
/// rethrows a real JS error, so the recorded oracle stores only
/// `err.message`. Mirror that normalization here before comparing.
fn recorded_error_form(err: String) -> String {
    for prefix in [
        "TypeError: ",
        "RangeError: ",
        "SyntaxError: ",
        "ReferenceError: ",
        "URIError: ",
        "EvalError: ",
    ] {
        if let Some(rest) = err.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    err
}

/// Value equality under JS number semantics. serde_json distinguishes
/// `Number(9007199254740992)` (u64) from `Number(9007199254740992.0)` (f64),
/// but JS has a single number type — `rust/js-bridge`'s `js::number` emits a
/// float where the recorder stored an integer (and vice versa for -0). The
/// oracle compares what JS would see: numbers by f64 value, objects
/// key-wise, arrays element-wise.
fn js_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(x, y)| js_eq(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| js_eq(v, w)))
        }
        _ => a == b,
    }
}

/// `{"$undefined": true}` is how the wire domain spells JS `undefined`;
/// `estimateUsage`'s optional `targetFormat` maps it (and a missing arg) to
/// `None`, exactly like the `index.cjs` binary-wire encoder's `wU8(0)` tag.
fn is_undefined_marker(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true))
    })
}

/// Dispatch one recorded case through `usage_tracking::port::*`.
///
/// Arg shapes (verified against cases.jsonl):
/// - unary fns: `[value]`; `mergeUsage`/`filterUsageForFormat`/`formatUsage`:
///   positional args; `estimateUsage`: `[body, contentLength, targetFormat?]`
///   where `targetFormat` is a string, `undefined`, or absent.
fn run_case(case: &Value) -> Result<Value, String> {
    let fn_name = case["fn"].as_str().expect("case.fn must be a string");
    let args = case["args"].as_array().expect("case.args must be an array");
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
    match fn_name {
        "addBufferToUsage" => usage_tracking::port::add_buffer_to_usage(arg(0)),
        "filterUsageForFormat" => {
            usage_tracking::port::filter_usage_for_format(arg(0), arg(1))
        }
        "normalizeUsage" => usage_tracking::port::normalize_usage(arg(0)),
        // The port returns `Option<Value>`; JS sees `null` for `None`.
        "canonicalizeUsage" => Ok(
            usage_tracking::port::canonicalize_usage(arg(0))?.unwrap_or(Value::Null),
        ),
        "hasValidUsage" => usage_tracking::port::has_valid_usage(arg(0)),
        "extractUsage" => usage_tracking::port::extract_usage(arg(0)),
        "mergeUsage" => usage_tracking::port::merge_usage(arg(0), arg(1)),
        "estimateInputTokens" => usage_tracking::port::estimate_input_tokens(arg(0)),
        "estimateOutputTokens" => usage_tracking::port::estimate_output_tokens(arg(0)),
        "formatUsage" => {
            usage_tracking::port::format_usage(arg(0), arg(1), arg(2))
        }
        "estimateUsage" => {
            let target_format = match args.get(2) {
                None => None,
                Some(v) if is_undefined_marker(v) => None,
                Some(v) => Some(
                    v.as_str()
                        .expect("estimateUsage targetFormat must be a string")
                        .to_string(),
                ),
            };
            usage_tracking::port::estimate_usage(arg(0), arg(1), target_format)
        }
        other => panic!("unknown recorded fn {other:?}"),
    }
}

#[test]
fn usage_tracking_oracle_cases_all_match() {
    let data = include_str!("fixtures/usage-tracking-cases.jsonl");
    let mut total = 0usize;
    for (idx, line) in data.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("case {}: bad JSON: {e}", idx + 1));
        let result = run_case(&case);
        if let Some(expected) = case.get("ok") {
            let actual = result.unwrap_or_else(|e| {
                panic!(
                    "case {} ({}): expected ok, got err {e:?}",
                    idx + 1,
                    case["fn"]
                )
            });
            assert!(
                js_eq(&actual, expected),
                "case {} ({}) ok mismatch\n  actual:   {actual}\n  expected: {expected}",
                idx + 1,
                case["fn"]
            );
        } else if let Some(expected_err) = case.get("error") {
            let err = recorded_error_form(result.unwrap_err());
            assert_eq!(
                &Value::String(err),
                expected_err,
                "case {} ({}) error mismatch",
                idx + 1,
                case["fn"]
            );
        } else {
            panic!("case {} has neither ok nor error", idx + 1);
        }
    }
    assert_eq!(total, 913, "fixture must contain all 913 recorded cases");
}
