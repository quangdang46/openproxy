//! Typed unit tests for the Codex schema guards.

use codextoolschema_rs::{has_unicode_property_escape, strip_codex_unsupported_patterns};
use serde_json::{Value, json};

#[test]
fn escape_detection() {
    // Real property escapes.
    assert!(has_unicode_property_escape(&json!(r"^\p{L}+$")));
    assert!(has_unicode_property_escape(&json!(r"\P{Nd}")));
    assert!(has_unicode_property_escape(&json!("a\\p{L}"))); // single backslash → real escape
    // Escaped backslash before p → NOT an escape.
    assert!(!has_unicode_property_escape(&json!(r"a\\p{L}")));
    // Non-strings → false.
    for v in [
        Value::Null,
        json!(0),
        json!(true),
        json!({"pattern": "x"}),
        json!(["\\p{L}"]),
    ] {
        assert!(!has_unicode_property_escape(&v), "{v}");
    }
}

#[test]
fn strip_drops_offending_patterns() {
    let schema = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "pattern": "^[a-z]+$"},
            "tag": {"type": "string", "pattern": r"^\p{L}+$"},
        },
        "pattern": r"\p{Cc}",
    });
    let out = strip_codex_unsupported_patterns(&schema);
    assert_eq!(out.removed, 2);
    assert_eq!(
        out.schema,
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "pattern": "^[a-z]+$"},
                "tag": {"type": "string"},
            },
        })
    );
}

#[test]
fn strip_passthrough_and_edge_keys() {
    // Nothing to strip → identical value, removed 0.
    let schema = json!({"type": "string", "pattern": "^[a-z]+$"});
    let out = strip_codex_unsupported_patterns(&schema);
    assert_eq!(out.schema, schema);
    assert_eq!(out.removed, 0);

    // A property literally named "pattern" is data, not a keyword.
    let schema = json!({
        "properties": {
            "pattern": {"type": "string", "pattern": "ok"},
        }
    });
    let out = strip_codex_unsupported_patterns(&schema);
    assert_eq!(out.removed, 0);
    assert_eq!(out.schema, schema);

    // Non-string pattern values are kept.
    let schema = json!({"pattern": 5, "nested": [{"pattern": null}]});
    let out = strip_codex_unsupported_patterns(&schema);
    assert_eq!(out.removed, 0);
    assert_eq!(out.schema, schema);

    // Non-object roots pass through.
    for v in [
        Value::Null,
        json!(true),
        json!("x"),
        json!([1, {"pattern": "\\p{L}"}]),
    ] {
        let out = strip_codex_unsupported_patterns(&v);
        if v.is_array() {
            // array element object IS walked.
            assert_eq!(out.removed, 1);
        } else {
            assert_eq!(out.schema, v);
            assert_eq!(out.removed, 0);
        }
    }
}
