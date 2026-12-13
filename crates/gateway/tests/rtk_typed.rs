//! Typed RTK helpers in `rtk` — autodetect/resolve/all-filters name
//! mapping, `apply_filter` dispatch, and `inject_custom_prompt`.

use openproxy_gateway::rtk::{
    all_filters, apply_filter, auto_detect_filter, inject_custom_prompt, resolve_filter,
};
use serde_json::{Value, json};

#[test]
fn auto_detect_filter_git_log_sample() {
    let text = json!("commit abc1234\nAuthor: x\nDate: y\n\n    msg");
    assert_eq!(
        auto_detect_filter(text).unwrap(),
        Value::String("git-log".to_string())
    );
}

#[test]
fn auto_detect_filter_plain_prose_returns_null() {
    let text = json!("The quick brown fox jumps over the lazy dog.");
    assert_eq!(auto_detect_filter(text).unwrap(), Value::Null);
    // Non-string input also reads as null.
    assert_eq!(auto_detect_filter(json!(42)).unwrap(), Value::Null);
}

#[test]
fn resolve_filter_known_and_unknown() {
    assert_eq!(
        resolve_filter(json!("grep")).unwrap(),
        Value::String("grep".to_string())
    );
    assert_eq!(resolve_filter(json!("nope")).unwrap(), Value::Null);
    assert_eq!(resolve_filter(json!(7)).unwrap(), Value::Null);
}

#[test]
fn all_filters_has_twelve_keys() {
    let Value::Object(map) = all_filters().unwrap() else {
        panic!("all_filters must return an object");
    };
    assert_eq!(map.len(), 12);
    for (k, v) in &map {
        assert_eq!(v, &Value::String(k.clone()));
    }
}

#[test]
fn apply_filter_grep_on_sample_text() {
    let out = apply_filter("grep", "src/a.rs:12:let x = 1;\nsrc/a.rs:20:let y = 2;\n")
        .expect("grep is a known filter");
    assert!(out.contains("2 matches in 1F:"), "unexpected output: {out}");
    assert!(
        out.contains("[file] src/a.rs (2):"),
        "unexpected output: {out}"
    );
    assert_eq!(apply_filter("nope", "x"), None);
}

#[test]
fn inject_custom_prompt_blank_text_leaves_body_unchanged() {
    let mut body = json!({
        "messages": [
            { "role": "system", "content": "sys" },
            { "role": "user", "content": "hi" }
        ]
    });
    let before = body.to_string();

    let applied = inject_custom_prompt(&mut body, &Value::Null, &json!("   ")).unwrap();
    assert!(!applied);
    assert_eq!(body.to_string(), before);

    // Non-string text behaves the same.
    let applied = inject_custom_prompt(&mut body, &Value::Null, &json!(42)).unwrap();
    assert!(!applied);
    assert_eq!(body.to_string(), before);
}

#[test]
fn inject_custom_prompt_nonblank_text_injects_into_chat_body() {
    let mut body = json!({
        "messages": [
            { "role": "user", "content": "hi" }
        ]
    });

    let applied = inject_custom_prompt(&mut body, &Value::Null, &json!("Be terse.")).unwrap();
    assert!(applied);
    assert!(
        body.to_string().contains("Be terse."),
        "body should contain the prompt: {body}"
    );
}
