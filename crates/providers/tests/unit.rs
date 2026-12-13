//! Representative unit tests adapted from rust/*/tests/unit.rs (one block
//! per former micro-crate): provider-registry, executors-index,
//! executors-codex, cursor-checksum, deepseek-stream-format,
//! claude-signature, codex-tool-schema. Assertions kept; paths and the
//! executors-index delegator signature (Value engine) adapted.

mod registry {
    use openproxy_providers::registry::{
        resolve_provider, select_anthropic_beta, wants_thinking_summaries,
    };
    use serde_json::json;

    #[test]
    fn wants_thinking_summaries_check() {
        assert!(wants_thinking_summaries(
            &json!({"thinking": {"display": "summarized"}})
        ));
        assert!(!wants_thinking_summaries(
            &json!({"thinking": {"display": "full"}})
        ));
        assert!(!wants_thinking_summaries(&json!({"thinking": null})));
        assert!(!wants_thinking_summaries(&json!("x")));
        assert!(!wants_thinking_summaries(&json!(null)));
        assert!(!wants_thinking_summaries(
            &json!({"thinking": {"display": "Summarized"}})
        ));
    }

    #[test]
    fn beta_flags_base_and_heavy() {
        let base = select_anthropic_beta(None, None);
        assert!(base.contains("claude-code-20250219"));
        assert!(base.contains("redact-thinking-2026-02-12"));
        let no_redact =
            select_anthropic_beta(None, Some(&json!({"thinking": {"display": "summarized"}})));
        assert!(!no_redact.contains("redact-thinking"));
        let opus = select_anthropic_beta(Some("claude-opus-4"), None);
        assert!(opus.contains("advanced-tool-use-2025-11-20"));
        assert!(opus.contains("effort-2025-11-24"));
        let sonnet = select_anthropic_beta(Some("claude-sonnet-4"), None);
        assert!(sonnet.contains("effort-2025-11-24"));
        let other = select_anthropic_beta(Some("gpt-5"), None);
        assert!(!other.contains("effort-2025-11-24"));
        let caps = select_anthropic_beta(Some("Claude-opus"), None);
        assert!(!caps.contains("effort-2025-11-24"));
    }

    #[test]
    fn resolve_provider_defaults() {
        let p = resolve_provider(&json!({}));
        assert_eq!(p["format"], json!("openai"));
        assert_eq!(p["executor"], json!("default"));
        assert_eq!(p["forceStream"], json!(false));
        assert_eq!(p["auth"]["header"], json!("Authorization"));
        assert_eq!(p["auth"]["source"], json!(["accessToken", "apiKey"]));
        assert_eq!(p["retry"]["502"]["attempts"], json!(3));
        assert_eq!(p["timeoutMs"], json!(60_000));
    }

    #[test]
    fn resolve_provider_transport_merge() {
        let p = resolve_provider(&json!({
            "transport": {
                "baseUrl": "https://x",
                "format": "claude",
                "headers": {"X-A": "1"},
                "quirks": {"q": true},
                "retry": {"503": {"attempts": 9}}
            }
        }));
        assert_eq!(p["baseUrl"], json!("https://x"));
        assert_eq!(p["format"], json!("claude"));
        assert_eq!(p["headers"], json!({"X-A": "1"}));
        assert_eq!(p["quirks"], json!({"q": true}));
        assert_eq!(p["retry"], json!({"503": {"attempts": 9}}));
        assert_eq!(p["executor"], json!("default"));
        assert_eq!(p["passthroughModels"], json!(false));
    }

    #[test]
    fn resolve_provider_falsy_entry() {
        for entry in [
            json!(null),
            json!(false),
            json!(0),
            json!(""),
            json!({"a": "b"}),
        ] {
            let p = resolve_provider(&entry);
            assert_eq!(p["format"], json!("openai"), "{entry}");
        }
        let p = resolve_provider(&json!({"transport": null}));
        assert_eq!(p["format"], json!("openai"));
        let p = resolve_provider(&json!({"transport": {"format": ""}}));
        assert_eq!(p["format"], json!(""));
    }
}

mod executors_index {
    // Delegator source: merged module is the Value engine, so the typed
    // `&str -> bool` assertions become `Value -> Result<Value>` ones.
    use openproxy_providers::executors_index::{
        OBJECT_PROTOTYPE_PROPS, SPECIALIZED_EXECUTORS, has_specialized_executor,
    };
    use serde_json::json;

    fn has(id: &str) -> bool {
        has_specialized_executor(json!(id))
            .unwrap()
            .as_bool()
            .unwrap()
    }

    #[test]
    fn specialized_ids_are_known() {
        for id in [
            "antigravity",
            "codex",
            "cursor",
            "kiro",
            "chatgpt-web",
            "uc-web",
            "bedrock-xai",
            "brx",
        ] {
            assert!(has(id), "{id} should be specialized");
        }
        for id in ["openai", "anthropic", "nonexistent", "", " qoder", "QODER"] {
            assert!(!has(id), "{id} should not match");
        }
    }

    #[test]
    fn prototype_members_match_like_js_in_operator() {
        for key in OBJECT_PROTOTYPE_PROPS {
            assert!(has(key), "{key} should hit proto");
        }
        assert!(SPECIALIZED_EXECUTORS.len() > 40);
        assert!(OBJECT_PROTOTYPE_PROPS.contains(&"__proto__"));
    }
}

mod executors_codex {
    use openproxy_providers::executors_codex::{
        extract_sse_error_message, find_nested_message, is_codex_responses_lite_model,
    };
    use serde_json::Value;
    use serde_json::json;

    #[test]
    fn lite_model_detection() {
        assert!(!is_codex_responses_lite_model("gpt-5.1-codex-lite"));
        assert!(!is_codex_responses_lite_model("gpt-5"));
        assert!(is_codex_responses_lite_model("gpt-6-sol"));
    }

    #[test]
    fn nested_message_and_sse_error() {
        let value = json!({"message": "nested error"});
        assert_eq!(
            find_nested_message(&value, None).unwrap(),
            Some("nested error".into())
        );
        let sse = "data: {\"error\": {\"message\": \"bad\"}}\n";
        assert_eq!(
            extract_sse_error_message(sse, &Value::Null).unwrap(),
            Some("bad".into())
        );
    }
}

mod cursor_checksum {
    use openproxy_providers::cursor_checksum::{
        generate_cursor_checksum, generate_hashed_64_hex, generate_session_id,
    };
    use serde_json::json;

    #[test]
    fn hashed_64_hex() {
        let out = generate_hashed_64_hex(&json!("on"), Some(&json!("./x/**/*.json"))).unwrap();
        assert_eq!(
            out,
            "cda49289ce273e0bfabb0a233800cb40333dcabea2b0d5d7efe23a347d8d0dd2"
        );
        let out = generate_hashed_64_hex(&json!("abc"), None).unwrap();
        assert_eq!(out.len(), 64);
        let out = generate_hashed_64_hex(&json!(1), Some(&json!("x"))).unwrap();
        assert_eq!(out.len(), 64);
        let err = generate_hashed_64_hex(&json!(1), Some(&json!(2))).unwrap_err();
        assert!(err.contains("must be of type string"), "err={err}");
        assert!(generate_hashed_64_hex(&json!(null), Some(&json!(null))).is_err());
        generate_hashed_64_hex(&json!(true), Some(&json!("x"))).unwrap();
        generate_hashed_64_hex(&json!([1, 2]), Some(&json!("x"))).unwrap();
    }

    #[test]
    fn session_id() {
        let id = generate_session_id(&json!("machine-123")).unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(generate_session_id(&json!("machine-123")).unwrap(), id);
        assert_ne!(id, generate_session_id(&json!("other")).unwrap());
        let id_bytes = generate_session_id(&json!([104, 105])).unwrap();
        assert_eq!(id_bytes.len(), 36);
        let id_obj = generate_session_id(&json!({"length": 17, "0": 65, "16": 66})).unwrap();
        assert_eq!(id_obj.len(), 36);
        assert!(generate_session_id(&json!(42)).is_err());
        assert!(generate_session_id(&json!(true)).is_err());
        assert!(generate_session_id(&json!(null)).is_err());
        assert!(generate_session_id(&json!({"length": -5})).is_err());
        assert!(generate_session_id(&json!({"length": "abc"})).is_err());
    }

    #[test]
    fn cursor_checksum() {
        const NOW: f64 = 1796226000000.0;
        let out = generate_cursor_checksum(&json!("machine-123"), NOW).unwrap();
        assert!(out.starts_with("zVBSTCiv"), "out={out}");
        assert!(out.ends_with("machine-123"), "out={out}");
        let out = generate_cursor_checksum(&json!(42), NOW).unwrap();
        assert!(out.ends_with("42"), "out={out}");
        let out = generate_cursor_checksum(&json!(null), NOW).unwrap();
        assert!(out.ends_with("null"), "out={out}");
        let out = generate_cursor_checksum(&json!([1, 2]), NOW).unwrap();
        assert!(out.ends_with("1,2"), "out={out}");
        let a = generate_cursor_checksum(&json!("m"), f64::NAN).unwrap();
        let b = generate_cursor_checksum(&json!("m"), f64::NAN).unwrap();
        assert_eq!(a, b);
    }
}

mod deepseek_stream_format {
    use openproxy_providers::deepseek_stream_format::{
        append_search_citations, clean_deep_seek_token, format_stream_content, is_search_model,
        is_thinking_model,
    };
    use serde_json::{Value, json};

    #[test]
    fn model_checks() {
        assert!(is_thinking_model("deepseek-reasoner"));
        assert!(is_thinking_model("R1-FAST"));
        assert!(!is_thinking_model("deepseek-chat"));
        assert!(is_search_model("web-search"));
        assert!(is_search_model("fold"));
        assert!(!is_search_model("deepseek-chat"));
    }

    #[test]
    fn clean_token_strips_finished_then_prefix() {
        assert_eq!(clean_deep_seek_token("FINISHEDhello"), "hello");
        assert_eq!(clean_deep_seek_token("aFINISHEDb"), "ab");
        assert_eq!(clean_deep_seek_token("SEARCH results"), "results");
        assert_eq!(clean_deep_seek_token("WEB_SEARCH\tx"), "x");
        assert_eq!(clean_deep_seek_token("searching x"), "ing x");
        assert_eq!(clean_deep_seek_token("plain text"), "plain text");
        assert_eq!(clean_deep_seek_token("search\u{a0}x"), "x");
    }

    #[test]
    fn format_content_citations() {
        assert_eq!(
            format_stream_content("a [citation:12] b", "deepseek-chat"),
            "a [citation:12] b"
        );
        assert_eq!(
            format_stream_content("a [citation:12] b", "search"),
            "a [12] b"
        );
        assert_eq!(
            format_stream_content("a [citation:12] b", "search-silent"),
            "a  b"
        );
        assert_eq!(
            format_stream_content("SEARCH [citation:3]x", "fold"),
            "[3]x"
        );
        assert_eq!(
            format_stream_content("[citation:x] [citation:]", "search"),
            "[citation:x] [citation:]"
        );
    }

    #[test]
    fn append_citations_filters_sorts_and_formats() {
        let results = vec![
            json!({"cite_index": 2, "title": "T2", "url": "u2"}),
            json!({"cite_index": 0, "title": "dropped", "url": "u0"}),
            json!({"cite_index": "10", "title": "T10", "url": "u10"}),
            json!({"title": "no ci", "url": "u3"}),
            json!({"cite_index": 1, "title": "T1"}),
        ];
        let out = append_search_citations(&results, "search").unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "[1]: [T1](undefined)");
        assert_eq!(lines[1], "[2]: [T2](u2)");
        assert_eq!(lines[2], "[10]: [T10](u10)");
    }

    #[test]
    fn append_citations_short_circuits_and_errors() {
        assert_eq!(append_search_citations(&[], "search").unwrap(), "");
        let r = vec![json!({"cite_index": 1})];
        assert_eq!(append_search_citations(&r, "search-silent").unwrap(), "");
        let bad = vec![Value::Null];
        assert_eq!(
            append_search_citations(&bad, "search").unwrap_err(),
            "Cannot read properties of null (reading 'cite_index')"
        );
        let undef = vec![json!({"$undefined": true})];
        assert_eq!(
            append_search_citations(&undef, "search").unwrap_err(),
            "Cannot read properties of undefined (reading 'cite_index')"
        );
    }
}

mod claude_signature {
    use openproxy_providers::claude_signature::{
        MAX_CLAUDE_SIGNATURE_LEN, has_claude_signature_prefix as has_prefix,
        is_valid_claude_signature as is_valid,
    };

    const E_VALID: &str = "EqvN7w==";
    const E_BAD_MARKER: &str = "Eas=";
    const R_VALID: &str = "RXF2Tjd3PT0=";
    const R_BAD_INNER: &str = "RVE9PQ==";

    #[test]
    fn prefix_detection() {
        assert!(has_prefix(E_VALID));
        assert!(has_prefix(R_VALID));
        assert!(has_prefix(E_BAD_MARKER));
        assert!(!has_prefix("QUJD"));
        assert!(!has_prefix(""));
        assert!(!has_prefix("   "));
    }

    #[test]
    fn e_form_validation() {
        assert!(is_valid(E_VALID));
        assert!(!is_valid(E_BAD_MARKER));
        let url_alphabet = E_VALID.replace('+', "-").replace('/', "_");
        assert_eq!(is_valid(&url_alphabet), is_valid(E_VALID));
    }

    #[test]
    fn r_form_validation() {
        assert!(is_valid(R_VALID));
        assert!(!is_valid(R_BAD_INNER));
        assert!(has_prefix("Rrrr"));
        assert!(!is_valid("Rrrr"));
    }

    #[test]
    fn non_ersig_prefixes_are_invalid() {
        for s in ["", "x", "QUJD", "1234", "hello world"] {
            assert!(!is_valid(s), "input {s:?}");
            assert!(!has_prefix(s), "input {s:?}");
        }
    }

    #[test]
    fn cache_prefix_is_stripped() {
        assert!(is_valid(&format!("some-cache-key#{E_VALID}")));
        assert!(is_valid(&format!("  #{R_VALID}  ")));
        assert!(has_prefix(&format!("k#{E_VALID}")));
        assert!(!is_valid(&format!("#{E_BAD_MARKER}")));
        assert!(!is_valid("#"));
        assert!(!has_prefix("#"));
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        assert!(is_valid(&format!("  {E_VALID}\n\t ")));
        assert!(has_prefix(&format!("\t{R_VALID}  ")));
    }

    #[test]
    fn lenient_base64_ignores_garbage() {
        assert!(is_valid("Eq vN 7w=="));
        assert!(is_valid("EqvN7w==AAAA"));
    }

    #[test]
    fn length_cap_is_enforced_for_validation_only() {
        let huge = format!("E{}", "A".repeat(MAX_CLAUDE_SIGNATURE_LEN));
        assert!(has_prefix(&huge));
        assert!(!is_valid(&huge));
    }
}

mod codex_tool_schema {
    use openproxy_providers::codex_tool_schema::{
        has_unicode_property_escape, strip_codex_unsupported_patterns,
    };
    use serde_json::{Value, json};

    #[test]
    fn escape_detection() {
        assert!(has_unicode_property_escape(&json!(r"^\p{L}+$")));
        assert!(has_unicode_property_escape(&json!(r"\P{Nd}")));
        assert!(has_unicode_property_escape(&json!("a\\p{L}")));
        assert!(!has_unicode_property_escape(&json!(r"a\\p{L}")));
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
        let schema = json!({"type": "string", "pattern": "^[a-z]+$"});
        let out = strip_codex_unsupported_patterns(&schema);
        assert_eq!(out.schema, schema);
        assert_eq!(out.removed, 0);

        let schema = json!({
            "properties": {
                "pattern": {"type": "string", "pattern": "ok"},
            }
        });
        let out = strip_codex_unsupported_patterns(&schema);
        assert_eq!(out.removed, 0);
        assert_eq!(out.schema, schema);

        let schema = json!({"pattern": 5, "nested": [{"pattern": null}]});
        let out = strip_codex_unsupported_patterns(&schema);
        assert_eq!(out.removed, 0);
        assert_eq!(out.schema, schema);

        for v in [
            Value::Null,
            json!(true),
            json!("x"),
            json!([1, {"pattern": "\\p{L}"}]),
        ] {
            let out = strip_codex_unsupported_patterns(&v);
            if v.is_array() {
                assert_eq!(out.removed, 1);
            } else {
                assert_eq!(out.schema, v);
                assert_eq!(out.removed, 0);
            }
        }
    }
}

mod catalog_sync {
    use openproxy_providers::catalog_sync::{
        catalog_summary, default_sync_state, get_from, sync_state_for,
    };
    use serde_json::json;

    fn write_catalog(dir: &std::path::Path, text: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join("model-catalog.json");
        std::fs::write(&file, text).unwrap();
        file
    }

    #[test]
    fn get_from_missing_file_reports_null_catalog() {
        let dir =
            std::env::temp_dir().join(format!("openproxy-catalog-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("model-catalog.json");
        let out = get_from(&file);
        assert_eq!(out["catalog"], json!(null));
        assert_eq!(out["running"], json!(false));
        assert_eq!(out["url"], json!("https://models.dev/api.json"));
        assert_eq!(out["intervalMs"], json!(86_400_000));
    }

    #[test]
    fn get_from_restores_state_and_summary() {
        let dir =
            std::env::temp_dir().join(format!("openproxy-catalog-present-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = write_catalog(
            &dir,
            r#"{"v":2,"etag":"\"abc\"","syncedAt":1700000000000,"models":{"a":1,"b":2},"providers":{"p":1}}"#,
        );
        let (state, summary) = sync_state_for(&file);
        assert_eq!(state["etag"], json!("\"abc\""));
        assert_eq!(state["fileVersion"], json!(2));
        assert!(state["lastSync"].as_u64().is_some());
        let summary = summary.unwrap();
        assert_eq!(summary["models"], json!(2));
        assert_eq!(summary["providers"], json!(1));
        assert_eq!(summary["syncedAt"], json!(1700000000000i64));
        let out = get_from(&file);
        assert_eq!(out["catalog"]["models"], json!(2));
        assert_eq!(
            out["catalog"]["bytes"],
            json!(std::fs::metadata(&file).unwrap().len())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_counts_and_defaults() {
        let parsed = json!({"syncedAt": 5, "models": {"a": 1}, "providers": {}});
        assert_eq!(
            catalog_summary(&parsed, 42),
            json!({"syncedAt": 5, "models": 1, "providers": 0, "bytes": 42})
        );
        let path = std::env::temp_dir().join("x.json");
        let state = default_sync_state(&path);
        assert_eq!(state["fileVersion"], json!(null));
        assert_eq!(state["file"], json!(path.to_string_lossy()));
    }
}
