//! Unit tests for the typed usage-tracking API (crate-root re-exports
//! of `port::*`). `src/port.rs` also carries inline `#[cfg(test)]`
//! tests; this file covers the public surface end-to-end.

use serde_json::json;
use usagetracking_rs::*;

#[test]
fn normalize_usage_basic() {
    let v = normalize_usage(json!({
        "prompt_tokens": "100", "completion_tokens": 5,
        "total_tokens": null, "cached_tokens": "7", "junk": 1
    }))
    .unwrap();
    assert_eq!(
        v,
        json!({"prompt_tokens": 100, "completion_tokens": 5, "cached_tokens": 7})
    );
}

#[test]
fn has_valid_usage_detects_tokens() {
    assert_eq!(
        has_valid_usage(json!({"prompt_tokens": 3})).unwrap(),
        json!(true)
    );
    assert_eq!(has_valid_usage(json!({})).unwrap(), json!(false));
}

#[test]
fn merge_usage_takes_max() {
    let v = merge_usage(
        json!({"prompt_tokens": 5, "nested": {"a": 1}}),
        json!({"prompt_tokens": 9, "nested": {"b": 2}, "extra": "s"}),
    )
    .unwrap();
    assert_eq!(v["prompt_tokens"], json!(9));
}

#[test]
fn format_usage_openai_adds_total_and_buffer() {
    // addBufferToUsage pads input/prompt + total by BUFFER_TOKENS
    // (2000); output/completion tokens are NOT padded.
    let v = format_usage(json!(10), json!(5), json!("openai")).unwrap();
    assert_eq!(v["prompt_tokens"], json!(2010));
    assert_eq!(v["completion_tokens"], json!(5));
    assert_eq!(v["total_tokens"], json!(2015));
    assert_eq!(v["estimated"], json!(true));
}

#[test]
fn format_usage_claude_uses_snake_case() {
    let v = format_usage(json!(10), json!(5), json!("claude")).unwrap();
    assert_eq!(v["input_tokens"], json!(2010));
    assert_eq!(v["output_tokens"], json!(5));
    assert!(v.get("total_tokens").is_none());
}

#[test]
fn estimate_usage_end_to_end() {
    let v = estimate_usage(json!({"messages": []}), json!("{}"), None).unwrap();
    assert!(v.get("prompt_tokens").is_some() || v.get("input_tokens").is_some());
}

#[test]
fn extract_usage_from_chunk() {
    // chunks without usage fields yield a null-ish result, not a panic
    let v = extract_usage(json!({"choices": []})).unwrap();
    let _ = v;
}

#[test]
fn canonicalize_usage_none_for_non_object() {
    assert_eq!(canonicalize_usage(json!("x")).unwrap(), None);
    assert!(
        canonicalize_usage(json!({"input_tokens": 3}))
            .unwrap()
            .is_some()
    );
}
