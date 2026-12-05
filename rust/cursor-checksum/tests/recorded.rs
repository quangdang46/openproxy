//! Replay the rust-anything recorded corpus (`cases.jsonl`) through the
//! typed API.
//!
//! - `buildCursorHeaders` (234 cases) stays JS-side — not part of the
//!   typed API; skipped.
//! - `generateCursorChecksum` cases are all single-arg: `index.cjs`
//!   injects `Date.now()` for the omitted `now`. The cipher only embeds
//!   `floor(now/1e6)` (~16.7-minute granularity), and all 211 recorded
//!   outputs share the `zVBSTCiv` prefix — the corpus was captured in a
//!   single window at timestamp 1796226. Replay passes a `now_ms`
//!   inside that window (verified by inverting the Jyh cipher).
//! - Cases with wire-marker objects in args or expected output are
//!   skipped and counted.

use cursor_checksum_rs::{generate_cursor_checksum, generate_hashed_64_hex, generate_session_id};
use serde_json::Value;

const CASES: &str = include_str!("../cases.jsonl");

/// `now` (epoch ms) inside the recording window: the cipher embeds
/// `floor(now / 1e6) == 1796226`, matching every recorded `zVBSTCiv…`
/// prefix.
const RECORDED_NOW_MS: f64 = 1796226000000.0;

/// True when `v` contains a rust-anything wire-marker object
/// (single-key object whose key starts with `$`).
fn has_marker(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            (o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$')))
                || o.values().any(has_marker)
        }
        Value::Array(a) => a.iter().any(has_marker),
        _ => false,
    }
}

fn strip_err_prefix(e: &str) -> &str {
    for p in ["TypeError: ", "RangeError: ", "URIError: "] {
        if let Some(r) = e.strip_prefix(p) {
            return r;
        }
    }
    e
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
        let fname = case.get("fn").and_then(Value::as_str).unwrap_or("");
        let args: Vec<Value> = case
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if args.iter().any(has_marker) {
            skipped += 1;
            continue;
        }
        let ok = case.get("ok");
        if ok.is_some_and(has_marker) {
            skipped += 1;
            continue;
        }

        let a0 = args.first().cloned().unwrap_or(Value::Null);
        let actual: Result<String, String> = match fname {
            // salt omitted → JS `undefined` → `salt = ""` default.
            "generateHashed64Hex" => {
                generate_hashed_64_hex(&a0, args.get(1).map(|s| s as &Value))
            }
            "generateSessionId" => generate_session_id(&a0),
            // `now` was injected by index.cjs as the stubbed Date.now().
            "generateCursorChecksum" => generate_cursor_checksum(&a0, RECORDED_NOW_MS),
            _ => {
                skipped += 1;
                continue;
            }
        };

        match (actual, case.get("error"), ok) {
            (Err(e), Some(expected), _) => {
                let emsg = expected.as_str().unwrap_or("");
                if strip_err_prefix(&e) == strip_err_prefix(emsg) {
                    ran += 1;
                } else {
                    mismatches.push(format!(
                        "{fname}: error mismatch: expected {emsg}, got {e}"
                    ));
                }
            }
            (Err(e), None, _) => mismatches.push(format!(
                "{fname}: unexpected error {e} (recorded ok={ok:?})"
            )),
            (Ok(actual), Some(_), _) => mismatches.push(format!(
                "{fname}: recorded error but got ok {actual}"
            )),
            (Ok(actual), None, Some(ok)) => {
                let expected = ok.as_str().unwrap_or("");
                if actual == expected {
                    ran += 1;
                } else {
                    mismatches.push(format!(
                        "{fname}: expected {expected}, got {actual}"
                    ));
                }
            }
            (Ok(_), None, None) => skipped += 1,
        }
    }

    eprintln!(
        "recorded cases: {total} total, {ran} replayed, {skipped} skipped (JS-only values)"
    );
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches[..mismatches.len().min(10)].join("\n")
    );
    assert!(ran >= 400, "only {ran} recorded cases replayed");
}
