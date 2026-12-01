//! Oracle replay for the `qoder-cosy` crate inside openproxy.
//!
//! `tests/fixtures/qoder-cosy-cases.jsonl` is a byte-for-byte copy of
//! `rust/qoder-cosy/cases.jsonl` — the 305 cases recorded by
//! `rust-anything record` against the 9router JS original
//! (`open-sse/shared/qoder/cosy.js`). Each line is
//! `{"fn": <export>, "args": [...], "ok": <value>}` (or `"error"`).
//!
//! This proves the crate — now the sole implementation of Qoder COSY
//! request signing (the hand-port in `src/core/executor/qoder.rs` was
//! deleted) — reproduces the recorded JS behavior when linked as a path
//! dependency. Regenerate the fixture by re-copying `cases.jsonl` after
//! re-recording the crate; do NOT edit it by hand.

use serde_json::Value;

/// The crate's `port::*` fns return JS-style error strings that may carry a
/// leading error-name prefix (`"TypeError: …"`). The N-API adapter
/// (`rust/qoder-cosy/index.cjs` `jsError`) strips that prefix and rethrows a
/// real JS error, so the recorded oracle stores only `err.message`. Mirror
/// that normalization here before comparing.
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

/// Dispatch one recorded case through `qoder_cosy::port::*`.
///
/// Arg shapes (verified against cases.jsonl):
/// - `generateMachineId`: `[entropy?]`
/// - `deriveMachineId`:   `[seed, entropy?]`
/// - `buildCosyHeaders`:  `[body, requestUrl, creds, entropy?]`
fn run_case(case: &Value) -> Result<Value, String> {
    let fn_name = case["fn"].as_str().expect("case.fn must be a string");
    let args = case["args"].as_array().expect("case.args must be an array");
    let arg = |i: usize| args.get(i).cloned();
    match fn_name {
        "generateMachineId" => qoder_cosy::port::generate_machine_id(arg(0)),
        "deriveMachineId" => {
            qoder_cosy::port::derive_machine_id(arg(0).unwrap_or(Value::Null), arg(1))
        }
        "buildCosyHeaders" => qoder_cosy::port::build_cosy_headers(
            arg(0).unwrap_or(Value::Null),
            arg(1).unwrap_or(Value::Null),
            arg(2).unwrap_or(Value::Null),
            arg(3),
        ),
        other => panic!("unknown recorded fn {other:?}"),
    }
}

#[test]
fn qoder_cosy_oracle_cases_all_match() {
    let data = include_str!("fixtures/qoder-cosy-cases.jsonl");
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
            assert_eq!(
                &actual,
                expected,
                "case {} ({}) ok mismatch",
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
    assert_eq!(total, 305, "fixture must contain all 305 recorded cases");
}
