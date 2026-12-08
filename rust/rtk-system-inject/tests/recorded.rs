//! Replay the rust-anything recorded corpus (`cases.jsonl`, 212 fuzz
//! cases generated against the JS original `injectSystemPrompt`).
//!
//! Every recorded case is a no-op: `ok` is `{"$undefined":true}`
//! (JS returns `undefined`) and `post:true` marks that the recorder
//! captured post-call args — none of the fuzz bodies contain a
//! dispatch key (`messages`/`input`/`instructions`/`system`/
//! `conversationState`/`request`), so `body` is never mutated.
//!
//! The typed API returns the applied edits instead of `undefined`;
//! for these cases that is always an empty vec and `body` must be
//! unchanged. Non-string `format` args map to `None` (behavior-
//! identical — see lib.rs docs). Wire-marker args skip the case.

use rtkinject_rs::inject_system_prompt;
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

#[test]
fn recorded_cases_replay() {
    let mut total = 0usize;
    let mut replayed = 0usize;
    let mut skipped_marker = 0usize;
    let mut mismatches = 0usize;

    for line in CASES.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line).expect("case line is JSON");
        assert_eq!(case["fn"], "injectSystemPrompt");
        let args = case["args"].as_array().expect("args array");
        assert_eq!(args.len(), 3);

        if contains_marker(&case["args"]) {
            skipped_marker += 1;
            continue;
        }
        // JS never throws for these args (ok is always $undefined).
        assert!(case.get("error").is_none(), "case errored: {case}");
        assert!(
            case["ok"].get("$undefined").is_some(),
            "unexpected ok: {case}"
        );

        replayed += 1;
        let mut body = args[0].clone();
        let format = args[1].as_str();
        let edits = inject_system_prompt(&mut body, format, &args[2]);

        // All recorded cases are no-ops: no edits, body untouched.
        if !edits.is_empty() || body != args[0] {
            mismatches += 1;
            eprintln!(
                "MISMATCH args={:?} edits={:?} body_after={}",
                args, edits, body
            );
        }
    }

    eprintln!(
        "total={total} replayed={replayed} skipped_marker={skipped_marker} \
         mismatches={mismatches}"
    );
    assert_eq!(mismatches, 0, "{mismatches} recorded cases diverged");
    assert_eq!(replayed, total - skipped_marker);
}
