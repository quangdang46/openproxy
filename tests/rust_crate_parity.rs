//! Thin parity smoke tests for the rust/* crates wired as path deps
//! (docs/migration/real-crate-migration.md §2.4). Each crate replays its
//! own recorded oracle corpus in `rust/<crate>/tests/recorded.rs`; these
//! tests pin the openproxy-facing call sites so a signature or semantics
//! drift between the wrapper and the crate fails loudly here.

use openproxy::core::translator::request::claude_format::strip_model_context_marker;
use openproxy::core::utils::command_code_identity::slugify_path;
use serde_json::json;

#[test]
fn commandcode_headers_slugify_matches_crate() {
    for input in [
        "/home/u/My Project",
        "src/components/Header.tsx",
        "myProjectDir",
        "HTTPServer2",
        "café",
        "Tom & Jerry",
        "a🦄b",
        "  --Hi__There--  ",
        "/data/projects/openProxy",
        "myHTTPServer",
        "ABCDef",
        "/tmp/straße",
    ] {
        assert_eq!(
            slugify_path(input),
            commandcode_headers::slugify_path(input),
            "slugify_path diverged for {input:?}"
        );
    }
    // Spot-check known outputs (crate unit tests + prior local tests).
    assert_eq!(slugify_path("/home/u/My Project"), "home-u-my-project");
    assert_eq!(slugify_path("."), "");
    assert_eq!(slugify_path("myHTTPServer"), "my-http-server");
}

#[test]
fn model_markers_strip_matches_crate() {
    for model in [
        "claude-opus-5[1m]",
        "claude-opus-5[1M]",
        "claude-sonnet-4",
        "gpt-5 [1m]",
        "model[1m] ",
    ] {
        let (model_out, marker) = strip_model_context_marker(model);
        let r = model_markers::strip_model_context_marker(model);
        assert_eq!(model_out, r.model, "model diverged for {model:?}");
        assert_eq!(
            marker.map(str::to_string),
            r.context_marker.map(|m| m.as_str().to_string()),
            "marker diverged for {model:?}"
        );
    }
    assert_eq!(
        strip_model_context_marker("claude-opus-5[1m]"),
        ("claude-opus-5".to_string(), Some("1m"))
    );
    assert_eq!(
        strip_model_context_marker("claude-sonnet-4"),
        ("claude-sonnet-4".to_string(), None)
    );
}

#[test]
fn codex_tool_schema_strip_matches_crate() {
    // `strip_codex_tool_patterns` in `core::executor::codex` is a private
    // `&mut Value` wrapper over this crate call; its behavior is pinned by
    // the `codex_tool_pattern_tests` unit tests in that module. Here we pin
    // the crate contract the wrapper depends on.
    let schema = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "pattern": "^[^\\p{Cc}]{1,200}$" },
            "literal": { "type": "string", "pattern": "^\\\\p{Cc}$" },
            "nested": { "type": "array", "items": { "pattern": "a\\P{N}b" } }
        }
    });
    let stripped = codex_tool_schema::strip_codex_unsupported_patterns(&schema);
    // `\p{Cc}` and `\P{N}` patterns are dropped; the escaped-backslash
    // `\\p{Cc}` (literal "p") and the clean schema survive.
    assert!(stripped.schema["properties"]["name"]
        .get("pattern")
        .is_none());
    assert!(stripped.schema["properties"]["nested"]["items"]
        .get("pattern")
        .is_none());
    assert_eq!(
        stripped.schema["properties"]["literal"]["pattern"],
        json!("^\\\\p{Cc}$")
    );
    assert_eq!(stripped.removed, 2);
}

#[test]
fn upstream_headers_filter_matches_crate() {
    let pairs: Vec<(&str, &str)> = vec![
        ("retry-after", "17"),
        ("X-Should-Retry", "true"), // mixed case — crate lowercases
        ("anthropic-ratelimit-requests-remaining", "0"),
        ("x-request-id", "req-1"),
        ("content-type", "application/json"),
        ("retry-after", "42"), // duplicate — last wins
    ];
    let got: Vec<(String, String)> = upstream_headers::upstream_response_headers(pairs.clone())
        .into_iter()
        .map(|(k, v)| (k, v.to_string()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("retry-after".to_string(), "42".to_string()),
            ("x-should-retry".to_string(), "true".to_string()),
            (
                "anthropic-ratelimit-requests-remaining".to_string(),
                "0".to_string()
            ),
        ]
    );
}
