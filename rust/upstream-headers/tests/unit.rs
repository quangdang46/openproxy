//! Typed unit tests for the upstream-header filter.

use upstreamheaders_rs::upstream_response_headers;
use serde_json::{Value, json};

fn run(pairs: &[(&str, Value)]) -> Vec<(String, Value)> {
    upstream_response_headers(pairs.iter().map(|(n, v)| (*n, v.clone())))
}

#[test]
fn forwarded_names_are_kept() {
    let out = run(&[
        ("retry-after", json!("30")),
        ("x-should-retry", json!("true")),
        ("anthropic-ratelimit-requests-limit", json!(100)),
    ]);
    assert_eq!(
        out,
        vec![
            ("retry-after".to_string(), json!("30")),
            ("x-should-retry".to_string(), json!("true")),
            (
                "anthropic-ratelimit-requests-limit".to_string(),
                json!(100)
            ),
        ]
    );
}

#[test]
fn names_are_matched_case_insensitively_and_lowercased() {
    let out = run(&[
        ("Retry-After", json!("5")),
        ("X-Should-Retry", json!("no")),
        ("Anthropic-RateLimit-Tokens-Remaining", json!(7)),
    ]);
    assert_eq!(
        out.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        vec![
            "retry-after",
            "x-should-retry",
            "anthropic-ratelimit-tokens-remaining"
        ]
    );
}

#[test]
fn non_forwarded_names_are_dropped() {
    let out = run(&[
        ("content-type", json!("application/json")),
        ("x-request-id", json!("abc")),
        // Prefix must match from the start — not a substring.
        ("x-anthropic-ratelimit-remaining", json!(1)),
        // Bare prefix with nothing after still counts (starts_with).
        ("anthropic-ratelimit-", json!(2)),
        // "__proto__"-style keys never reach the filter anyway.
        ("__proto__", json!({"polluted": true})),
    ]);
    assert_eq!(
        out,
        vec![("anthropic-ratelimit-".to_string(), json!(2))]
    );
}

#[test]
fn duplicate_names_last_wins_at_first_position() {
    // JS object semantics: re-assigning a property keeps its original
    // slot but takes the new value.
    let out = run(&[
        ("retry-after", json!("1")),
        ("content-type", json!("x")),
        ("RETRY-AFTER", json!("2")),
        ("x-should-retry", json!("y")),
    ]);
    assert_eq!(
        out,
        vec![
            ("retry-after".to_string(), json!("2")),
            ("x-should-retry".to_string(), json!("y")),
        ]
    );
}

#[test]
fn values_pass_through_untouched() {
    // The JS original never inspects values — arbitrary JSON survives.
    let out = run(&[("retry-after", json!({"nested": [1, null, "x"]}))]);
    assert_eq!(out[0].1, json!({"nested": [1, null, "x"]}));
}

#[test]
fn generic_over_string_pairs() {
    // Real callers (e.g. HeaderMap iteration) hand over String pairs.
    let pairs: Vec<(String, String)> = vec![
        ("Retry-After".to_string(), "9".to_string()),
        ("date".to_string(), "today".to_string()),
    ];
    let out = upstream_response_headers(pairs);
    assert_eq!(out, vec![("retry-after".to_string(), "9".to_string())]);
}

#[test]
fn empty_input_yields_empty() {
    let empty: Vec<(&str, Value)> = vec![];
    assert!(upstream_response_headers(empty).is_empty());
}
