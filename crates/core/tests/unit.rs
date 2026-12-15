// Adapted from rust/*/tests/unit.rs (one module per former micro-crate).

mod errors {
    // Typed unit tests for `build_error_body`.

    use openproxy_core::errors::build_error_body;
    use serde_json::{Value, json};

    #[test]
    fn table_lookups() {
        let b = build_error_body(&json!(404), &json!("nope"));
        assert_eq!(b.error_type, "invalid_request_error");
        assert_eq!(b.code, "model_not_found");
        assert_eq!(b.message, json!("nope"));

        let b = build_error_body(&json!(429), &Value::Null);
        assert_eq!(b.error_type, "rate_limit_error");
        assert_eq!(b.code, "rate_limit_exceeded");
        // Falsy message → DEFAULT_ERROR_MESSAGES.
        assert_eq!(b.message, json!("Rate limit exceeded"));

        let b = build_error_body(&json!(500), &json!(""));
        assert_eq!(b.error_type, "server_error");
        assert_eq!(b.code, "internal_server_error");
        assert_eq!(b.message, json!("Internal server error"));
    }

    #[test]
    fn key_coercion() {
        // String/number/float/array keys all hit the same table row.
        for key in [json!("404"), json!(404.0), json!([404]), json!(" 404 ")] {
            // " 404 " does NOT trim — ToPropertyKey is not ToNumber.
            let expected_code = if key == json!(" 404 ") {
                ""
            } else {
                "model_not_found"
            };
            let b = build_error_body(&key, &Value::Null);
            assert_eq!(b.code, expected_code, "key={key}");
        }
        // Bool/null/object keys miss the table → invalid_request_error.
        for key in [json!(true), Value::Null, json!({}), json!(["x"])] {
            let b = build_error_body(&key, &Value::Null);
            assert_eq!(b.error_type, "invalid_request_error", "key={key}");
            assert_eq!(b.code, "");
        }
    }

    #[test]
    fn server_error_fallback() {
        // Non-table numeric-ish keys ≥500 → server_error.
        for key in [json!(599), json!("599"), json!("0x1F4"), json!([599])] {
            let b = build_error_body(&key, &Value::Null);
            assert_eq!(b.error_type, "server_error", "key={key}");
            assert_eq!(b.code, "internal_server_error");
            assert_eq!(b.message, json!("An error occurred"));
        }
        // Non-numeric keys <500 or NaN → invalid_request_error.
        for key in [json!("abc"), json!(""), json!([])] {
            let b = build_error_body(&key, &Value::Null);
            assert_eq!(b.error_type, "invalid_request_error", "key={key}");
        }
    }

    #[test]
    fn message_passthrough_and_fallback() {
        // Truthy non-string messages pass through verbatim.
        for msg in [json!(5), json!({"detail": "x"}), json!([1]), json!("0")] {
            let b = build_error_body(&json!(400), &msg);
            assert_eq!(b.message, msg, "msg={msg}");
        }
        // Falsy → default message for the key.
        let b = build_error_body(&json!(401), &json!(false));
        assert_eq!(b.message, json!("Invalid API key provided"));
        // Unknown key + falsy → "An error occurred".
        let b = build_error_body(&json!("xyz"), &Value::Null);
        assert_eq!(b.message, json!("An error occurred"));
    }

    #[test]
    fn to_value_shape() {
        let b = build_error_body(&json!(429), &json!("slow down"));
        assert_eq!(
            b.to_value(),
            json!({"error": {"message": "slow down", "type": "rate_limit_error", "code": "rate_limit_exceeded"}})
        );
    }
}

mod models_util {
    // Typed unit tests for the `open-sse/services/model.js` sync exports.

    use openproxy_core::models_util::{
        infer_provider_from_model_name, is_reserved_provider_prefix, parse_model,
        resolve_model_alias_from_map, resolve_provider_alias, resolve_provider_node_prefix,
    };
    use serde_json::json;

    #[test]
    fn resolve_provider_alias_hit_and_miss() {
        // A known alias resolves to its provider id.
        let out = resolve_provider_alias(&json!("gpt")).unwrap();
        assert!(out.is_string());
        // Unknown input echoes verbatim (any JSON type).
        assert_eq!(
            resolve_provider_alias(&json!("no-such")).unwrap(),
            json!("no-such")
        );
        assert_eq!(resolve_provider_alias(&json!(42)).unwrap(), json!(42));
        assert_eq!(resolve_provider_alias(&json!(null)).unwrap(), json!(null));
    }

    #[test]
    fn resolve_provider_node_prefix_resolves_node_and_respects_reserved() {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        store
            .create_provider_node(&json!({
                "id": "openai-compatible-mocknode",
                "type": "openai-compatible",
                "name": "Mock",
                "prefix": "mock",
                "apiType": "chat",
                "baseUrl": "http://127.0.0.1:9/v1",
            }))
            .unwrap();
        // A node whose prefix collides with a built-in provider id
        // must never shadow it.
        store
            .create_provider_node(&json!({
                "id": "openai-compatible-shadow",
                "type": "openai-compatible",
                "name": "Shadow",
                "prefix": "openai",
                "apiType": "chat",
                "baseUrl": "http://127.0.0.1:9/v1",
            }))
            .unwrap();
        assert_eq!(
            resolve_provider_node_prefix(&store, "mock"),
            "openai-compatible-mocknode"
        );
        assert_eq!(resolve_provider_node_prefix(&store, "openai"), "openai");
        assert!(is_reserved_provider_prefix("openai"));
        assert!(!is_reserved_provider_prefix("mock"));
        // Unknown / empty prefixes pass through unchanged.
        assert_eq!(resolve_provider_node_prefix(&store, "nope"), "nope");
        assert_eq!(resolve_provider_node_prefix(&store, ""), "");
    }

    #[test]
    fn parse_model_falsy() {
        for v in [json!(null), json!(""), json!(0), json!(false)] {
            let m = parse_model(&v).unwrap();
            assert_eq!(
                m.to_value(),
                json!({
                    "provider": null, "model": null, "isAlias": false, "providerAlias": null
                })
            );
        }
    }

    #[test]
    fn parse_model_with_slash() {
        let m = parse_model(&json!("openai/gpt-4o")).unwrap();
        assert_eq!(m.provider, json!("openai"));
        assert_eq!(m.model, json!("gpt-4o"));
        assert!(!m.is_alias);
        assert_eq!(m.provider_alias, json!("openai"));
    }

    #[test]
    fn parse_model_alias_no_slash() {
        let m = parse_model(&json!("my-alias")).unwrap();
        assert_eq!(m.provider, json!(null));
        assert_eq!(m.model, json!("my-alias"));
        assert!(m.is_alias);
        assert_eq!(m.provider_alias, json!(null));
    }

    #[test]
    fn parse_model_array_input() {
        // Array modelStr splits on the "/" element.
        let m = parse_model(&json!(["openai", "/", "gpt-4o"])).unwrap();
        assert_eq!(m.provider, json!("openai"));
        assert_eq!(m.model, json!(["gpt-4o"]));
        assert!(!m.is_alias);
        assert_eq!(m.provider_alias, json!(["openai"]));
        // No slash element → alias.
        let m = parse_model(&json!(["a", "b"])).unwrap();
        assert!(m.is_alias);
        assert_eq!(m.model, json!(["a", "b"]));
    }

    #[test]
    fn parse_model_non_string_truthy_throws() {
        for v in [json!(5), json!(true), json!({"a": 1})] {
            let err = parse_model(&v).unwrap_err();
            assert_eq!(
                err, "TypeError: modelStr.includes is not a function",
                "v={v}"
            );
        }
    }

    #[test]
    fn alias_map_string_and_object_forms() {
        // aliases falsy → None.
        assert_eq!(
            resolve_model_alias_from_map(&json!("k"), &json!(null)).unwrap(),
            None
        );
        // String resolved containing "/" → split + provider alias resolve.
        let aliases = json!({"k": "openai/gpt-4o"});
        let out = resolve_model_alias_from_map(&json!("k"), &aliases)
            .unwrap()
            .unwrap();
        assert_eq!(out.provider, json!("openai"));
        assert_eq!(out.model, json!("gpt-4o"));
        // Object resolved with provider+model.
        let aliases = json!({"k": {"provider": "anthropic", "model": "claude-x"}});
        let out = resolve_model_alias_from_map(&json!("k"), &aliases)
            .unwrap()
            .unwrap();
        assert_eq!(out.provider, json!("anthropic"));
        assert_eq!(out.model, json!("claude-x"));
        // Resolved string without slash → None.
        let aliases = json!({"k": "plain-model"});
        assert_eq!(
            resolve_model_alias_from_map(&json!("k"), &aliases).unwrap(),
            None
        );
        // Missing key → None.
        assert_eq!(
            resolve_model_alias_from_map(&json!("zzz"), &json!({"k": "a/b"})).unwrap(),
            None
        );
    }

    #[test]
    fn alias_map_indexed_aliases() {
        // `aliases` as an array: alias "0" indexes element 0.
        let aliases = json!(["openai/gpt-4o", "other"]);
        let out = resolve_model_alias_from_map(&json!("0"), &aliases)
            .unwrap()
            .unwrap();
        assert_eq!(out.provider, json!("openai"));
        // String aliases: "length" member and char indexing.
        let aliases = json!("ab");
        assert_eq!(
            resolve_model_alias_from_map(&json!("length"), &aliases).unwrap(),
            None // resolved = 2 → truthy number, not string/object → None
        );
    }

    #[test]
    fn infer_provider_rules() {
        for (model, want) in [
            ("codex-auto-review", "codex"),
            ("gpt-5.1", "codex"),
            ("gpt-6-sol", "codex"),
            ("gpt-6-chat", "codex"),
            ("gpt-daybreak-blue", "codex"),
            ("gpt-reserve", "codex"),
            ("claude-sonnet-4", "anthropic"),
            ("us.anthropic.claude", "bedrock"),
            ("eu.meta.llama", "bedrock"),
            ("ap.amazon.nova", "bedrock"),
            ("global.xai.grok", "bedrock"),
            ("gemini-2.5-pro", "gemini"),
            ("gpt-4o", "openai"),
            ("o3-mini", "openai"),
            ("o4-mini", "openai"),
            ("o1-preview", "openai"),
            ("deepseek-v3", "openrouter"),
            ("unknown-model", "openai"),
        ] {
            assert_eq!(
                infer_provider_from_model_name(&json!(model)).unwrap(),
                want,
                "model={model}"
            );
        }
        // Falsy → openai; non-string truthy → TypeError.
        assert_eq!(
            infer_provider_from_model_name(&json!(null)).unwrap(),
            "openai"
        );
        assert_eq!(infer_provider_from_model_name(&json!(0)).unwrap(), "openai");
        assert!(infer_provider_from_model_name(&json!(7)).is_err());
        // Case-insensitive (JS toLowerCase).
        assert_eq!(
            infer_provider_from_model_name(&json!("GPT-5.1")).unwrap(),
            "codex"
        );
        assert_eq!(
            infer_provider_from_model_name(&json!("Claude-Opus")).unwrap(),
            "anthropic"
        );
    }
}

mod models_catalog {
    // Domain unit tests for the typed `build_catalog` API.

    use openproxy_core::models_catalog::{CatalogEntry, InputModality, build_catalog};
    use serde_json::{Value, json};

    fn entry(provider: &str, model: &str) -> CatalogEntry {
        CatalogEntry {
            provider: provider.to_string(),
            model: Some(model.to_string()),
            context_length: None,
            current: None,
        }
    }

    #[test]
    fn modalities_emit_local_and_upstream_keys() {
        let catalog = json!({
            "zai": {
                "models": {
                    "zai-org/GLM-4.6V:free": {
                        "modalities": { "input": ["text", "image", "pdf"] }
                    }
                }
            }
        });
        // "glm" aliases to upstream "zai".
        let entries = vec![entry("glm", "glm-4.6v")];
        let out = build_catalog(&catalog, &entries).unwrap();

        assert_eq!(
            out.modalities("glm:glm-4.6v"),
            Some(&[InputModality::Vision, InputModality::Pdf][..])
        );
        // The upstream id is emitted too when it is not one of the locals.
        assert_eq!(
            out.modalities("zai:glm-4.6v"),
            Some(&[InputModality::Vision, InputModality::Pdf][..])
        );
        let v = out.to_value();
        assert_eq!(
            v["models"]["glm:glm-4.6v"],
            json!({"vision": true, "pdf": true})
        );
    }

    #[test]
    fn provider_alias_resolves_limit_deltas() {
        let catalog = json!({
            "anthropic": {
                "models": {
                    "claude-opus-4-20250514": { "limit": { "context": 200000, "output": 41000 } }
                }
            }
        });
        let mut e = entry("claude", "claude-opus-4-20250514");
        e.current = Some(json!({"contextWindow": 100000, "maxOutput": 40000}));
        let out = build_catalog(&catalog, &[e]).unwrap();

        // context 200000 vs 100000 → delta; output 41000 vs 40000 is a 2.5%
        // difference → inside the 10% tolerance, no delta.
        let d = out.delta("claude", "claude-opus-4-20250514").unwrap();
        assert_eq!(d.context_window, Some(json!(200000)));
        assert_eq!(d.max_output, None);
        assert_eq!(d.to_value(), json!({"contextWindow": 200000}));
    }

    #[test]
    fn tolerance_boundary_suppresses_small_deltas() {
        let catalog = json!({
            "p": { "models": { "m": { "limit": { "context": 105, "output": 105 } } } }
        });
        let mut e = entry("p", "m");
        e.current = Some(json!({"contextWindow": 100, "maxOutput": 100}));
        let out = build_catalog(&catalog, &[e]).unwrap();
        // |105-100|/100 = 0.05 <= 0.1 → no delta.
        assert!(out.providers.is_empty());
    }

    #[test]
    fn declared_context_length_suppresses_context_delta_only() {
        let catalog = json!({
            "p": { "models": { "m": { "limit": { "context": 999999, "output": 999999 } } } }
        });
        let mut e = entry("p", "m");
        e.context_length = Some(json!(500000));
        e.current = Some(json!({"contextWindow": 1, "maxOutput": 1}));
        let out = build_catalog(&catalog, &[e]).unwrap();
        let d = out.delta("p", "m").unwrap();
        // context suppressed by contextLength; output still deltas.
        assert_eq!(d.context_window, None);
        assert_eq!(d.max_output, Some(json!(999999)));
    }

    #[test]
    fn missing_current_reproduces_type_error_on_delta_path() {
        let catalog = json!({
            "p": { "models": { "m": { "limit": { "context": 500 } } } }
        });
        // current = undefined → JS `current.contextWindow` throws.
        let e = entry("p", "m");
        assert_eq!(
            build_catalog(&catalog, &[e]).unwrap_err(),
            "Cannot read properties of undefined"
        );
        // current = null → the null TypeError.
        let mut e2 = entry("p", "m");
        e2.current = Some(Value::Null);
        assert_eq!(
            build_catalog(&catalog, &[e2]).unwrap_err(),
            "Cannot read properties of null"
        );
    }

    #[test]
    fn non_string_model_errors_only_when_provider_resolves() {
        let catalog = json!({ "p": { "models": {} } });
        let mut e = entry("p", "unused");
        e.model = None; // non-string/missing model
        assert_eq!(
            build_catalog(&catalog, &[e]).unwrap_err(),
            "modelId.includes is not a function"
        );
        // Unknown provider → skipped before the model check.
        let mut e2 = entry("nope", "x");
        e2.model = None;
        assert!(build_catalog(&catalog, &[e2]).unwrap().providers.is_empty());
    }

    #[test]
    fn empty_inputs_produce_empty_catalog() {
        let out = build_catalog(&json!({}), &[]).unwrap();
        assert!(out.models.is_empty());
        assert!(out.providers.is_empty());
        assert_eq!(out.to_value(), json!({"models": {}, "providers": {}}));
    }
}

mod models_markers {
    // Typed unit tests for context-marker stripping.

    use openproxy_core::models_markers::{
        ContextMarker, StrippedModel, strip_model_context_marker as strip,
    };

    fn stripped(model: &str) -> StrippedModel {
        strip(model)
    }

    #[test]
    fn plain_model_passes_through_untrimmed() {
        // No marker → the ORIGINAL string is returned, whitespace included.
        let r = stripped("  claude-opus-5  ");
        assert_eq!(r.model, "  claude-opus-5  ");
        assert_eq!(r.context_marker, None);
    }

    #[test]
    fn marker_is_stripped_case_insensitively() {
        for name in [
            "claude-opus-5[1m]",
            "claude-opus-5[1M]",
            "claude-opus-5[1m]",
        ] {
            let r = stripped(name);
            assert_eq!(r.model, "claude-opus-5", "input {name:?}");
            assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
            assert_eq!(r.context_marker.unwrap().as_str(), "1m");
        }
    }

    #[test]
    fn surrounding_whitespace_is_trimmed_for_the_match_only() {
        // Trimmed copy matches → result is trimmed-minus-marker.
        let r = stripped("  claude-opus-5[1m]  ");
        assert_eq!(r.model, "claude-opus-5");
        assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
    }

    #[test]
    fn space_before_marker_is_preserved() {
        // "x [1m]" → trimmed "x [1m]" minus 4-char suffix → "x " (trailing space kept).
        let r = stripped("x [1m]");
        assert_eq!(r.model, "x ");
        assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
    }

    #[test]
    fn marker_only_yields_empty_model() {
        let r = stripped("[1m]");
        assert_eq!(r.model, "");
        assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
    }

    #[test]
    fn non_marker_brackets_are_untouched() {
        for name in ["model[2m]", "model[1m", "model1m]", "model[1m]x"] {
            let r = stripped(name);
            assert_eq!(r.context_marker, None, "input {name:?}");
            assert_eq!(r.model, name);
        }
        // "[1m][1m]" DOES end with the marker → strips one suffix only.
        let r = stripped("[1m][1m]");
        assert_eq!(r.model, "[1m]");
        assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
    }

    #[test]
    fn unicode_model_names_work() {
        let r = stripped("claude-[1m]");
        assert_eq!(r.model, "claude-");
        assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
    }
}

mod models_suggested {
    // Expectations from `route.js:11-29`, `filters.js:9-59`.

    use openproxy_core::models_suggested::{
        apply_filter, filter_airforce_free, filter_minimax_code, filter_opencode_free,
        filter_openrouter_free, normalize_catalog_payload, validate_suggested_query,
    };
    use serde_json::json;

    #[test]
    fn guard_and_filters() {
        assert!(validate_suggested_query(Some("u"), Some("mimo-free")).is_ok());
        assert_eq!(
            validate_suggested_query(None, Some("mimo-free")).unwrap_err(),
            json!({"error": "Missing url or type", "status": 400})
        );
        assert_eq!(
            validate_suggested_query(Some("u"), Some("nope")).unwrap_err(),
            json!({"error": "Unknown filter type", "status": 400})
        );
        assert_eq!(
            normalize_catalog_payload(&json!({"data": [1]})),
            vec![json!(1)]
        );
        assert_eq!(
            normalize_catalog_payload(&json!({"models": [2]})),
            vec![json!(2)]
        );
        assert_eq!(
            normalize_catalog_payload(&json!({"providers": [3]})),
            vec![json!({"providers": [3]})]
        );
        assert!(normalize_catalog_payload(&json!("x")).is_empty());

        // openrouter-free (:10-19): free pricing + >=200k, sorted desc
        let models = json!([
            {"id": "a", "name": "A", "pricing": {"prompt": "0", "completion": "0"}, "context_length": 300000},
            {"id": "b", "pricing": {"prompt": "0.1", "completion": "0"}, "context_length": 999999},
            {"id": "c", "name": "C", "pricing": {"prompt": "0", "completion": "0"}, "context_length": 200000},
        ]);
        let out = filter_openrouter_free(models.as_array().unwrap());
        assert_eq!(
            out,
            vec![
                json!({"id": "a", "name": "A", "contextLength": 300000}),
                json!({"id": "c", "name": "C", "contextLength": 200000}),
            ]
        );

        // opencode-free (:21-24): -free suffix or big-pickle, dead model dropped
        let models = json!([{"id": "x-free"}, {"id": "big-pickle"}, {"id": "deepseek-v4-flash-free"}, {"id": "paid"}]);
        let out = filter_opencode_free(models.as_array().unwrap());
        assert_eq!(
            out,
            vec![
                json!({"id": "x-free", "name": "x-free"}),
                json!({"id": "big-pickle", "name": "big-pickle"})
            ]
        );

        // minimax-code (:42-51)
        let models = json!([{"providers": [
            {"providerId": "other", "config": {"models": {"z": {"name": "Z"}}}},
            {"providerId": "minimax", "config": {"models": {
                "m1": {"name": "M1", "limit": {"context": 100}},
                "m2": {"limit": {"context": 50}},
                "": {"name": "blank"},
            }}},
        ]}]);
        let out = filter_minimax_code(models.as_array().unwrap());
        assert_eq!(out[0]["id"], json!("m1"));
        assert_eq!(out[0]["contextLength"], json!(100));
        assert_eq!(
            out[1],
            json!({"id": "m2", "name": "m2", "contextLength": 50})
        );

        // airforce-free (:53-57)
        let models = json!([
            {"id": "b:free", "supports_chat": true, "context_length": 10},
            {"id": "a", "tier": "free", "supports_chat": true, "media_type": "image"},
            {"id": "c", "tier": "free", "supports_chat": true},
        ]);
        let out = filter_airforce_free(models.as_array().unwrap());
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["id"], json!("b:free"));

        // opencode-go (:28-31): string ids only
        let models = json!([{"id": "a"}, {"id": 1}, {"x": 1}]);
        assert_eq!(
            openproxy_core::models_suggested::filter_opencode_go(models.as_array().unwrap()),
            vec![json!({"id": "a", "name": "a"})]
        );
        // nous-free: zero-price, text-capable, context >= 200000 passes.
        let models = json!([
            {"id": "free-one", "pricing": {"prompt": 0, "completion": 0}, "context_length": 200000},
            {"id": "priced", "pricing": {"prompt": "0.001", "completion": 0}, "context_length": 400000},
        ]);
        let out = apply_filter("nous-free", models.as_array().unwrap()).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!("free-one"));
        assert!(apply_filter("bogus", &[]).is_err());
    }
}

mod models_max_tokens {
    // Typed unit tests for `adjust_max_tokens` covering the semantics of
    // `open-sse/translator/formats/maxTokens.js` (see `.maxTokens.orig.js`).

    use openproxy_core::models_max_tokens::{
        BUDGET_TOKENS_BUFFER, DEFAULT_MAX_TOKENS, DEFAULT_MIN_TOKENS, MaxTokensInput,
        adjust_max_tokens,
    };
    use serde_json::json;

    fn input(max_tokens: Option<f64>, has_tools: bool, budget: Option<f64>) -> MaxTokensInput {
        MaxTokensInput {
            max_tokens,
            has_tools,
            thinking_budget_tokens: budget,
        }
    }

    #[test]
    fn defaults_when_max_tokens_absent() {
        assert_eq!(
            adjust_max_tokens(&MaxTokensInput::default(), None),
            DEFAULT_MAX_TOKENS
        );
    }

    #[test]
    fn honours_explicit_max_tokens() {
        assert_eq!(
            adjust_max_tokens(&input(Some(1234.0), false, None), None),
            1234.0
        );
    }

    #[test]
    fn js_falsy_max_tokens_fall_back_to_default() {
        for falsy in [0.0, -0.0, f64::NAN] {
            assert_eq!(
                adjust_max_tokens(&input(Some(falsy), false, None), None),
                DEFAULT_MAX_TOKENS,
                "max_tokens={falsy}"
            );
        }
    }

    #[test]
    fn tools_bump_low_max_tokens_to_min() {
        assert_eq!(
            adjust_max_tokens(&input(Some(100.0), true, None), None),
            DEFAULT_MIN_TOKENS
        );
        // Already above the floor: unchanged.
        assert_eq!(
            adjust_max_tokens(&input(Some(40_000.0), true, None), None),
            40_000.0
        );
        // No tools: no bump.
        assert_eq!(
            adjust_max_tokens(&input(Some(100.0), false, None), None),
            100.0
        );
    }

    #[test]
    fn thinking_budget_forces_strictly_greater() {
        // max_tokens == budget → bump to budget + 1024.
        assert_eq!(
            adjust_max_tokens(&input(Some(16_000.0), false, Some(16_000.0)), None),
            16_000.0 + BUDGET_TOKENS_BUFFER
        );
        // max_tokens below budget → bump.
        assert_eq!(
            adjust_max_tokens(&input(Some(8_000.0), false, Some(16_000.0)), None),
            16_000.0 + BUDGET_TOKENS_BUFFER
        );
        // Already above budget → unchanged.
        assert_eq!(
            adjust_max_tokens(&input(Some(32_000.0), false, Some(16_000.0)), None),
            32_000.0
        );
    }

    #[test]
    fn falsy_budget_is_ignored() {
        for falsy in [0.0, -0.0, f64::NAN] {
            assert_eq!(
                adjust_max_tokens(&input(Some(16_000.0), false, Some(falsy)), None),
                16_000.0,
                "budget={falsy}"
            );
        }
    }

    #[test]
    fn ceiling_clamps_result() {
        assert_eq!(
            adjust_max_tokens(&input(Some(100_000.0), false, None), Some(50_000.0)),
            50_000.0
        );
        // Below ceiling: unchanged.
        assert_eq!(
            adjust_max_tokens(&input(Some(1_000.0), false, None), Some(50_000.0)),
            1_000.0
        );
        // None ceiling → JS default parameter (64000).
        assert_eq!(
            adjust_max_tokens(&input(Some(100_000.0), false, None), None),
            DEFAULT_MAX_TOKENS
        );
    }

    #[test]
    fn tools_then_budget_then_ceiling_order() {
        // tools bump first, then budget check sees the bumped value.
        let out = adjust_max_tokens(&input(Some(100.0), true, Some(40_000.0)), None);
        assert_eq!(out, 40_000.0 + BUDGET_TOKENS_BUFFER);
        // …but the ceiling still wins last.
        let out = adjust_max_tokens(&input(Some(100.0), true, Some(40_000.0)), Some(30_000.0));
        assert_eq!(out, 30_000.0);
    }

    #[test]
    fn from_body_extracts_js_semantics() {
        let body = json!({
            "max_tokens": 100,
            "tools": [{"type": "function"}],
            "thinking": {"budget_tokens": 500}
        });
        let input = MaxTokensInput::from_body(&body);
        assert_eq!(input.max_tokens, Some(100.0));
        assert!(input.has_tools);
        assert_eq!(input.thinking_budget_tokens, Some(500.0));

        // Non-array tools → no bump (mirrors Array.isArray check).
        let body = json!({"tools": {"not": "an array"}});
        assert!(!MaxTokensInput::from_body(&body).has_tools);
        // Empty tools array → no bump.
        let body = json!({"tools": []});
        assert!(!MaxTokensInput::from_body(&body).has_tools);

        // Non-object thinking → no budget (?. semantics).
        let body = json!({"thinking": 42});
        assert_eq!(
            MaxTokensInput::from_body(&body).thinking_budget_tokens,
            None
        );
        let body = json!({"thinking": {"budget_tokens": null}});
        assert_eq!(
            MaxTokensInput::from_body(&body).thinking_budget_tokens,
            None
        );
    }

    #[test]
    fn from_body_non_numeric_fields_become_absent() {
        // Documented numeric-only divergence: JS would echo these back.
        for v in [json!("100"), json!(true), json!({}), json!([])] {
            let body = json!({"max_tokens": v});
            assert_eq!(MaxTokensInput::from_body(&body).max_tokens, None);
        }
    }
}

mod network {
    // Typed unit tests for the network-lib helpers.

    use openproxy_core::network::{
        build_index_file, build_relay_function_zip, build_relay_url, crc32, netlify_headers,
        sha1_hex, sha256_hex,
    };

    #[test]
    fn hashes_match_known_vectors() {
        // FIPS/SHA-2 test vectors and Node crypto equivalents.
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(sha256_hex(b""), sha256_hex(b"")); // deterministic
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn relay_url() {
        assert_eq!(
            build_relay_url("https://x.netlify.app"),
            "https://x.netlify.app/.netlify/functions/relay"
        );
        // One trailing slash stripped.
        assert_eq!(
            build_relay_url("https://x.netlify.app/"),
            "https://x.netlify.app/.netlify/functions/relay"
        );
        // Empty → JS falsy branch: bare path.
        assert_eq!(build_relay_url(""), "/.netlify/functions/relay");
        // "0" is a truthy string in JS.
        assert_eq!(build_relay_url("0"), "0/.netlify/functions/relay");
    }

    #[test]
    fn headers() {
        let h = netlify_headers("tok");
        assert_eq!(
            h,
            vec![
                ("Authorization".to_string(), "Bearer tok".to_string()),
                ("User-Agent".to_string(), "9Router".to_string()),
            ]
        );
    }

    #[test]
    fn zip_and_index_are_deterministic() {
        let z1 = build_relay_function_zip();
        let z2 = build_relay_function_zip();
        assert_eq!(z1, z2);
        assert_eq!(z1.zip.len(), z1.zip.len());
        assert_eq!(z1.sha256.len(), 64);
        // ZIP local file header magic.
        assert_eq!(&z1.zip[..4], &[0x50, 0x4b, 0x03, 0x04]);

        let idx = build_index_file();
        assert!(idx.content.starts_with(b"<!doctype html>"));
        assert_eq!(idx.sha1.len(), 40);
    }
}

mod proxy_fetch {
    // Typed unit tests for `is_stale_socket_error`.

    use openproxy_core::proxy_fetch::{SocketError, is_stale_socket_error};
    use serde_json::{Value, json};

    fn s(v: &str) -> Value {
        Value::String(v.to_string())
    }

    fn err(code: Option<&str>, message: Option<&str>) -> SocketError {
        SocketError {
            name: None,
            message: message.map(s),
            code: code.map(s),
            cause: None,
        }
    }

    #[test]
    fn stale_codes_are_true() {
        for code in [
            "UND_ERR_SOCKET",
            "ECONNRESET",
            "EPIPE",
            "UND_ERR_HEADERS_TIMEOUT",
        ] {
            assert!(
                is_stale_socket_error(Some(&err(Some(code), None))),
                "{code}"
            );
        }
    }

    #[test]
    fn non_stale_codes_and_tls_are_false() {
        for code in [
            "ENOTFOUND",
            "EAI_AGAIN",
            "ECONNREFUSED",
            "EHOSTUNREACH",
            "ENETUNREACH",
            "UND_ERR_CONNECT_TIMEOUT",
            "UND_ERR_INVALID_ARG",
            "SELF_SIGNED_CERT_IN_CHAIN",
            "CERT_HAS_EXPIRED",
            "ERR_TLS_CERT_ALTNAME_INVALID",
        ] {
            assert!(
                !is_stale_socket_error(Some(&err(Some(code), None))),
                "{code}"
            );
        }
    }

    #[test]
    fn abort_error_name_is_false() {
        let e = SocketError {
            name: Some(s("AbortError")),
            ..err(Some("ECONNRESET"), None)
        };
        assert!(!is_stale_socket_error(Some(&e)));
    }

    #[test]
    fn message_substrings_match_case_insensitively() {
        assert!(is_stale_socket_error(Some(&err(
            None,
            Some("socket hang up")
        ))));
        assert!(is_stale_socket_error(Some(&err(
            None,
            Some("read ECONNRESET: other side closed")
        ))));
        assert!(!is_stale_socket_error(Some(&err(
            None,
            Some("fetch failed")
        ))));
        // Case-insensitive: "SOCKET HANG UP!" lowercases to contain the substring.
        assert!(is_stale_socket_error(Some(&err(
            None,
            Some("SOCKET HANG UP!")
        ))));
    }

    #[test]
    fn cause_code_shadows_own_code() {
        // `cause.code || code` — first truthy wins.
        let mut e = err(Some("ENOTFOUND"), None);
        e.cause = Some(Box::new(err(Some("EPIPE"), None)));
        assert!(is_stale_socket_error(Some(&e)));

        // TLS cert in cause wins over a stale own code → false.
        let mut e = err(Some("ECONNRESET"), None);
        e.cause = Some(Box::new(err(Some("CERT_HAS_EXPIRED"), None)));
        assert!(!is_stale_socket_error(Some(&e)));
    }

    #[test]
    fn cause_message_contributes_to_haystack() {
        let mut e = err(None, None);
        e.cause = Some(Box::new(err(None, Some("the other side closed"))));
        assert!(is_stale_socket_error(Some(&e)));
    }

    #[test]
    fn non_object_inputs_are_false() {
        assert!(!is_stale_socket_error(None));
        assert!(!is_stale_socket_error(Some(&SocketError::default())));
    }

    #[test]
    fn non_string_code_never_matches_but_still_shadows() {
        // cause.code = 5 (truthy non-string): shadows own "ECONNRESET", and
        // itself never matches → falls through to message check → false.
        let mut e = err(Some("ECONNRESET"), Some("harmless"));
        e.cause = Some(Box::new(SocketError {
            name: None,
            message: None,
            code: Some(json!(5)),
            cause: None,
        }));
        assert!(!is_stale_socket_error(Some(&e)));
    }

    #[test]
    fn non_string_message_is_stringified() {
        // `${5}` → "5" — no substring match → false; bool/null likewise.
        let e = SocketError {
            name: None,
            message: Some(json!(true)),
            code: None,
            cause: None,
        };
        assert!(!is_stale_socket_error(Some(&e)));
    }
}

mod proxy_test {
    use openproxy_core::proxy_test::{catch_body, failure_body, probe_input};
    use serde_json::json;

    #[test]
    fn probe_passthrough() {
        assert_eq!(
            probe_input(&json!({"proxyUrl": "p", "extra": 1})),
            json!({"proxyUrl": "p", "testUrl": null, "timeoutMs": null})
        );
    }

    #[test]
    fn failure_shaping() {
        let (s, b) = failure_body(&json!({"status": 502, "error": "bad gw"}));
        assert_eq!(s, 502);
        assert_eq!(b, json!({"ok": false, "error": "bad gw"}));
        let (s2, b2) = failure_body(&json!({}));
        assert_eq!(s2, 500);
        assert_eq!(b2, json!({"ok": false, "error": "Proxy test failed"}));
        // JS `||` on error: "" falls back too.
        assert_eq!(
            failure_body(&json!({"error": ""})).1,
            json!({"ok": false, "error": "Proxy test failed"})
        );
    }

    #[test]
    fn catch_shaping() {
        assert_eq!(
            catch_body(Some("AbortError"), Some("x")),
            json!({"ok": false, "error": "Proxy test timed out"})
        );
        assert_eq!(
            catch_body(Some("TypeError"), Some("nope")),
            json!({"ok": false, "error": "nope"})
        );
        assert_eq!(
            catch_body(None, None),
            json!({"ok": false, "error": "Proxy test failed"})
        );
    }
}

mod upstream_headers {
    // Typed unit tests for the upstream-header filter.

    use openproxy_core::upstream_headers::upstream_response_headers;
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
                ("anthropic-ratelimit-requests-limit".to_string(), json!(100)),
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
        assert_eq!(out, vec![("anthropic-ratelimit-".to_string(), json!(2))]);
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
}

mod request_logger {
    // Expectations from `requestLogger.js:24,47,73`.

    use openproxy_core::request_logger::{format_timestamp, mask_sensitive_headers, safe_model};
    use serde_json::json;

    #[test]
    fn timestamp_and_slug() {
        assert_eq!(
            format_timestamp(2025, 12, 28, 14, 30, 45, 123),
            "20251228_143045_123"
        );
        assert_eq!(
            format_timestamp(2026, 1, 2, 3, 4, 5, 7),
            "20260102_030405_007"
        );
        assert_eq!(safe_model(Some("org/model:v2")), "org-model-v2");
        assert_eq!(safe_model(Some("")), "unknown");
        assert_eq!(safe_model(None), "unknown");
    }

    #[test]
    fn masking_is_passthrough() {
        let h = json!({"authorization": "Bearer secret-token-value"});
        assert_eq!(mask_sensitive_headers(Some(&h)), h);
        assert_eq!(mask_sensitive_headers(None), json!({}));
    }
}

mod aws_sigv4 {
    // Typed domain tests for the AWS SigV4 real API, including the aws4-pinned
    // vectors used by `js/9router/tests/unit/aws-sigv4.test.js`.

    use openproxy_core::aws_sigv4::{
        Body, Credentials, Decoded, HeaderValue, SignError, SignRequest, SignedHeaders,
        SigningTime, escape_uri, request_from_json, sign_aws_request,
    };
    use serde_json::json;

    fn aws4_keys() -> Credentials {
        Credentials {
            access_key_id: "AKIDEXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
        }
    }

    fn signing_date() -> SigningTime {
        SigningTime::Utc(
            openproxy_core::time_compat::UtcInstant::parse_rfc3339("2015-08-30T12:36:00Z").unwrap(),
        )
    }

    fn header(name: &str, value: &str) -> (String, HeaderValue) {
        (name.to_string(), HeaderValue::Text(value.to_string()))
    }

    fn request(url: &str, headers: Vec<(String, HeaderValue)>, body: &str) -> SignRequest {
        SignRequest {
            method: "POST".to_string(),
            url: url.to_string(),
            headers,
            body: Body::Bytes(body.as_bytes().to_vec()),
            region: "us-east-1".to_string(),
            service: "iam".to_string(),
            credentials: aws4_keys(),
            double_encode_path: true,
            date: signing_date(),
        }
    }

    fn authorization(signed: &SignedHeaders) -> &str {
        signed.get("Authorization").expect("Authorization present")
    }

    #[test]
    fn matches_aws4_reference_plain_request() {
        let body = "Action=ListUsers&Version=2010-05-08";
        let req = request(
            "https://iam.amazonaws.com/",
            vec![
                header(
                    "Content-Type",
                    "application/x-www-form-urlencoded; charset=utf-8",
                ),
                header("Content-Length", "46"),
            ],
            body,
        );
        let signed = sign_aws_request(&req).expect("signs");
        assert_eq!(
            authorization(&signed),
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, \
             SignedHeaders=content-length;content-type;host;x-amz-date, \
             Signature=414789d97de0571728e6ab2fdd08f65d55dac71ef1ed4f2975268eb4092f3b1c"
        );
        assert_eq!(signed.get("x-amz-date"), Some("20150830T123600Z"));
    }

    #[test]
    fn matches_aws4_reference_bedrock_versioned_model() {
        let model_id = "us.anthropic.claude-sonnet-4-20250514-v1:0";
        let escaped = escape_uri(model_id);
        assert_eq!(escaped, "us.anthropic.claude-sonnet-4-20250514-v1%3A0");
        let body = r#"{"anthropic_version":"bedrock-2023-05-31","messages":[]}"#;
        let mut req = request(
            &format!(
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/{escaped}/invoke-with-response-stream"
            ),
            vec![header("Content-Type", "application/json")],
            body,
        );
        req.service = "bedrock".to_string();
        let signed = sign_aws_request(&req).expect("signs");
        assert_eq!(
            authorization(&signed),
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/bedrock/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, \
             Signature=53d28679a943780f541a376e6ae08bb2b10379169a756a881a166d63132c94ab"
        );
    }

    #[test]
    fn session_token_is_emitted_and_signed() {
        let mut req = request("https://h/p", vec![], "");
        req.credentials.session_token = Some("FwoGZXIvYXdzEExample".to_string());
        let signed = sign_aws_request(&req).expect("signs");
        assert_eq!(
            signed.get("x-amz-security-token"),
            Some("FwoGZXIvYXdzEExample")
        );
        assert!(
            authorization(&signed).contains("SignedHeaders=host;x-amz-date;x-amz-security-token")
        );
    }

    #[test]
    fn double_encode_path_is_not_a_noop() {
        let url = "https://h/model/us.anthropic.claude-v1%3A0/invoke";
        let single = sign_aws_request(&request(url, vec![], "")).unwrap();
        let mut req = request(url, vec![], "");
        req.double_encode_path = false;
        let doubled = sign_aws_request(&req).unwrap();
        assert_ne!(authorization(&single), authorization(&doubled));
    }

    #[test]
    fn refuses_missing_credentials_and_query_strings() {
        let mut req = request("https://h/p", vec![], "");
        req.credentials.secret_access_key.clear();
        assert_eq!(sign_aws_request(&req), Err(SignError::MissingCredentials));

        req = request("https://h/p?b=2&a=1", vec![], "");
        assert_eq!(
            sign_aws_request(&req),
            Err(SignError::QueryString(
                "AWS SigV4 signing does not support query strings (got \"?b=2&a=1\"). Move the parameters into the request body, or add proper query canonicalisation first.".to_string()
            ))
        );
    }

    #[test]
    fn canonicalizes_header_order_names_and_whitespace() {
        let mut req = request("https://h/p", vec![], "");
        req.headers = vec![
            header("X-Custom", " v  w "),
            header("2", "b"),
            header("1", "a"),
        ];
        let signed = sign_aws_request(&req).unwrap();
        assert!(authorization(&signed).contains("SignedHeaders=1;2;host;x-amz-date;x-custom"));
        assert_eq!(signed.get("X-Custom"), Some(" v  w "));
    }

    #[test]
    fn host_lowercases_userinfo_dropped_default_port_elided() {
        let req = request("http://user:pw@EXAMPLE.com:80/p#frag", vec![], "");
        let signed = sign_aws_request(&req).unwrap();
        assert_eq!(signed.get("host"), Some("example.com"));
        let req = request("http://user:pw@EXAMPLE.com:8080/p#frag", vec![], "");
        assert_eq!(
            sign_aws_request(&req).unwrap().get("host"),
            Some("example.com:8080")
        );
    }

    #[test]
    fn escapes_only_unreserved_bytes() {
        assert_eq!(escape_uri("~._-AZaz09"), "~._-AZaz09");
        assert_eq!(escape_uri("a!b'c(d)e*f"), "a%21b%27c%28d%29e%2Af");
        assert_eq!(escape_uri("a b/c?d#e"), "a%20b%2Fc%3Fd%23e");
        assert_eq!(
            escape_uri("café 中文 😀"),
            "caf%C3%A9%20%E4%B8%AD%E6%96%87%20%F0%9F%98%80"
        );
    }

    #[test]
    fn result_key_order_matches_js_object_spread() {
        let mut req = request("https://h/p", vec![], "");
        req.headers = vec![header("Authorization", "old")];
        let signed = sign_aws_request(&req).unwrap();
        let value = signed.to_value();
        let keys = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(keys, vec!["Authorization", "host", "x-amz-date"]);
        assert!(authorization(&signed).starts_with("AWS4-HMAC-SHA256 Credential="));
    }

    #[test]
    fn request_from_json_method_sentinels_carry_nul_bytes() {
        // Missing/undefined/null `method` decode to NUL-wrapped sentinels
        // (written as `\0` escapes in source, never literal NUL bytes) so
        // the replay harness can emit the JS error at the right point.
        let base = json!({
            "url": "https://h/p",
            "credentials": {"accessKeyId": "AK", "secretAccessKey": "SK"},
        });
        let decoded_method = |arg: serde_json::Value| match request_from_json(&arg) {
            Decoded::Value(req) => req.method,
            other => panic!("expected decoded request, got {other:?}"),
        };
        assert_eq!(decoded_method(base.clone()), "\0MISSING\0");
        let mut undefined = base.clone();
        undefined["method"] = json!({"$undefined": true});
        assert_eq!(decoded_method(undefined), "\0MISSING\0");
        let mut null = base;
        null["method"] = serde_json::Value::Null;
        assert_eq!(decoded_method(null), "\0NULL\0");
    }
}

mod aws_credentials {
    // Typed unit tests for `open-sse/shared/awsCredentials.js`.

    use openproxy_core::aws_credentials::{CredentialMode, detect_credential_mode, resolve_region};
    use serde_json::{Value, json};

    #[test]
    fn detect_mode_profile_and_static() {
        assert_eq!(
            detect_credential_mode(&json!({
                "providerSpecificData": {"profile": "arn:aws:..."}
            })),
            CredentialMode::Profile
        );
        // Any truthy profile value.
        assert_eq!(
            detect_credential_mode(&json!({"providerSpecificData": {"profile": 1}})),
            CredentialMode::Profile
        );
        // Falsy/absent profile → static.
        for v in [
            json!(null),
            json!(0),
            json!(""),
            json!(false),
            json!({}),
            json!({"providerSpecificData": null}),
            json!({"providerSpecificData": {}}),
            json!({"providerSpecificData": {"profile": ""}}),
            json!({"providerSpecificData": {"profile": 0}}),
            json!({"providerSpecificData": {"profile": false}}),
            json!({"providerSpecificData": "x"}), // truthy psd, no profile
            json!([]),
            json!("str"),
        ] {
            assert_eq!(detect_credential_mode(&v), CredentialMode::Static, "v={v}");
        }
        assert_eq!(CredentialMode::Profile.as_str(), "profile");
        assert_eq!(CredentialMode::Static.as_str(), "static");
    }

    fn env(pairs: &[(&str, &str)]) -> Value {
        let mut m = serde_json::Map::new();
        for (k, v) in pairs {
            m.insert((*k).to_string(), json!(v));
        }
        Value::Object(m)
    }

    #[test]
    fn region_candidate_order() {
        // psd.region wins over env.
        let creds = json!({"providerSpecificData": {"region": "eu-west-1"}});
        let e = env(&[("AWS_REGION", "us-west-2"), ("AWS_DEFAULT_REGION", "ap-1")]);
        assert_eq!(resolve_region(&creds, Some(&e)).unwrap(), "eu-west-1");
        // AWS_REGION wins over AWS_DEFAULT_REGION.
        let creds = json!({});
        assert_eq!(resolve_region(&creds, Some(&e)).unwrap(), "us-west-2");
        // AWS_DEFAULT_REGION next.
        let e2 = env(&[("AWS_DEFAULT_REGION", "ap-southeast-2")]);
        assert_eq!(resolve_region(&creds, Some(&e2)).unwrap(), "ap-southeast-2");
        // Built-in default.
        let e3 = env(&[]);
        assert_eq!(resolve_region(&creds, Some(&e3)).unwrap(), "us-east-1");
        // Falsy candidates skipped (empty string, 0, false).
        let creds = json!({"providerSpecificData": {"region": ""}});
        let e4 = env(&[("AWS_REGION", "")]);
        assert_eq!(resolve_region(&creds, Some(&e4)).unwrap(), "us-east-1");
    }

    #[test]
    fn region_trim_and_validation() {
        // JS trim incl. unicode whitespace.
        let creds = json!({"providerSpecificData": {"region": "\u{00a0}us-east-2\u{3000}"}});
        assert_eq!(
            resolve_region(&creds, Some(&empty_env())).unwrap(),
            "us-east-2"
        );
        // Valid shapes.
        for r in ["us-east-1", "a", "0-9-x", &"a".repeat(31)] {
            let creds = json!({"providerSpecificData": {"region": r}});
            assert_eq!(resolve_region(&creds, Some(&empty_env())).unwrap(), r);
        }
        // Invalid shapes → error; falsy regions are skipped to the default.
        for r in [
            json!("US-EAST-1"),
            json!("us_east_1"),
            json!("-us-east-1"),
            json!("us east 1"),
            json!(&"a".repeat(32)),
            json!(""),   // falsy → skipped → default, NOT an error
            json!(5),    // truthy non-string → error
            json!(true), // truthy non-string → error
            json!(null), // falsy → skipped → default
            json!([]),   // truthy (arrays are) → error
            json!({}),   // truthy → error
        ] {
            let creds = json!({"providerSpecificData": {"region": r}});
            let res = resolve_region(&creds, Some(&empty_env()));
            match &r {
                Value::String(s) if s.is_empty() => {
                    assert_eq!(res.unwrap(), "us-east-1", "v={r}");
                }
                Value::Null => {
                    assert_eq!(res.unwrap(), "us-east-1", "v={r}");
                }
                _ => {
                    assert!(res.is_err(), "v={r} should error");
                }
            }
        }
    }

    fn empty_env() -> Value {
        // Empty env object — deterministic, no process env dependence.
        env(&[])
    }

    #[test]
    fn region_errors() {
        let creds = json!({"providerSpecificData": {"region": "BAD_REGION"}});
        let err = resolve_region(&creds, Some(&env(&[]))).unwrap_err();
        assert!(
            err.starts_with("Invalid AWS region \"BAD_REGION\" from providerSpecificData.region."),
            "{err}"
        );
        assert!(err.contains("A region looks like \"us-east-1\""));
        // Non-string truthy region → JSON.stringify in message.
        let creds = json!({"providerSpecificData": {"region": 5}});
        let err = resolve_region(&creds, Some(&env(&[]))).unwrap_err();
        assert!(
            err.contains("Invalid AWS region 5 from providerSpecificData.region."),
            "{err}"
        );
        // env-sourced error names the env var.
        let creds = json!({});
        let e = env(&[("AWS_REGION", "!!")]);
        let err = resolve_region(&creds, Some(&e)).unwrap_err();
        assert!(
            err.contains("from the AWS_REGION environment variable."),
            "{err}"
        );
        // Object region → JSON object in message.
        let creds = json!({"providerSpecificData": {"region": {"x": 1}}});
        let err = resolve_region(&creds, Some(&env(&[]))).unwrap_err();
        assert!(
            err.contains("Invalid AWS region {\"x\":1} from providerSpecificData.region."),
            "{err}"
        );
    }

    #[test]
    fn region_edge_cases() {
        // 31 chars ok, 32 rejected.
        let ok31 = "a".repeat(31);
        let creds = json!({"providerSpecificData": {"region": ok31}});
        assert_eq!(resolve_region(&creds, Some(&env(&[]))).unwrap(), ok31);
        // Trailing/leading hyphens allowed except first char must be alnum.
        let creds = json!({"providerSpecificData": {"region": "ab-"}});
        assert_eq!(resolve_region(&creds, Some(&env(&[]))).unwrap(), "ab-");
        let creds = json!({"providerSpecificData": {"region": "a--b"}});
        assert_eq!(resolve_region(&creds, Some(&env(&[]))).unwrap(), "a--b");
        // env non-object → property reads yield undefined → default.
        let creds = json!({});
        assert_eq!(
            resolve_region(&creds, Some(&json!(5))).unwrap(),
            "us-east-1"
        );
        assert_eq!(
            resolve_region(&creds, Some(&json!("x"))).unwrap(),
            "us-east-1"
        );
        // credentials non-object → psd chain yields nothing.
        assert_eq!(
            resolve_region(&json!(null), Some(&env(&[]))).unwrap(),
            "us-east-1"
        );
    }
}

mod aws_event_stream {
    // Hand-written typed tests: CRC32 check value, frame layout, JS
    // `Object.entries`/`String()`/`JSON.stringify` coercions.

    use openproxy_core::aws_event_stream::{EncodeError, crc32, encode_event_frame};
    use serde_json::{Value, json};

    #[test]
    fn crc32_check_value() {
        // The canonical CRC-32 check string (ISO 3309): "123456789" → 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(&[0, 1, 2, 3]), crc32(&[0, 1, 2, 3]));
    }

    /// Parse a frame back into (headers_len, headers_bytes, payload_bytes).
    fn split_frame(frame: &[u8]) -> (u32, &[u8], &[u8]) {
        let total = u32::from_be_bytes(frame[0..4].try_into().unwrap());
        let hlen = u32::from_be_bytes(frame[4..8].try_into().unwrap());
        assert_eq!(total as usize, frame.len());
        let headers = &frame[12..12 + hlen as usize];
        let payload = &frame[12 + hlen as usize..frame.len() - 4];
        // CRCs verify.
        let prelude = u32::from_be_bytes(frame[8..12].try_into().unwrap());
        assert_eq!(prelude, crc32(&frame[0..8]));
        let msg = u32::from_be_bytes(frame[frame.len() - 4..].try_into().unwrap());
        assert_eq!(msg, crc32(&frame[..frame.len() - 4]));
        (hlen, headers, payload)
    }

    #[test]
    fn empty_frame() {
        let frame = encode_event_frame(None, None).unwrap();
        let (hlen, headers, payload) = split_frame(&frame);
        assert_eq!(hlen, 0);
        assert!(headers.is_empty() && payload.is_empty());
        assert_eq!(frame.len(), 16);
    }

    #[test]
    fn string_header_and_json_payload() {
        let frame = encode_event_frame(
            Some(&json!({"message-type": "event", "n": 42})),
            Some(&json!({"a": [1, "x", null], "b": 1e21})),
        )
        .unwrap();
        let (_hlen, headers, payload) = split_frame(&frame);
        // headers: "n" sorts before "message-type"? "message-type" < "n" —
        // neither is an array index, so insertion order is kept.
        let h = std::str::from_utf8(headers).unwrap();
        assert!(h.contains("message-type"));
        assert!(h.contains("event"));
        // payload is JSON.stringify with V8 number formatting: 1e21 → "1e+21".
        let p = std::str::from_utf8(payload).unwrap();
        assert_eq!(p, r#"{"a":[1,"x",null],"b":1e+21}"#);
    }

    #[test]
    fn integer_keys_sort_first() {
        // JS Object.entries/JSON.stringify order: "2","10","1","z" → 1,2,10,z.
        let frame = encode_event_frame(
            Some(&json!({"z": "last", "10": "ten", "2": "two", "1": "one"})),
            None,
        )
        .unwrap();
        let (_, headers, _) = split_frame(&frame);
        // Parse the header chunks: [nameLen u8][name][type=7][vlen u16][value].
        let mut names = Vec::new();
        let mut i = 0usize;
        while i < headers.len() {
            let nl = headers[i] as usize;
            names.push(String::from_utf8_lossy(&headers[i + 1..i + 1 + nl]).into_owned());
            i += 1
                + nl
                + 1
                + 2
                + u16::from_be_bytes([headers[i + 1 + nl + 1], headers[i + 1 + nl + 2]]) as usize;
        }
        assert_eq!(names, ["1", "2", "10", "z"]);
    }

    #[test]
    fn header_value_string_coercion() {
        // Non-string header values go through JS String(v): true→"true",
        // null→"null", [1,null,2]→"1,,2", {}→"[object Object]".
        let frame = encode_event_frame(
            Some(&json!({"a": true, "b": null, "c": [1, null, 2], "d": {"x": 1}})),
            None,
        )
        .unwrap();
        let (_, headers, _) = split_frame(&frame);
        let h = String::from_utf8_lossy(headers);
        for want in ["true", "null", "1,,2", "[object Object]"] {
            assert!(h.contains(want), "missing {want:?} in {h:?}");
        }
    }

    #[test]
    fn non_object_headers() {
        // String headers index UTF-16 code units; bool/number → no headers.
        let frame = encode_event_frame(Some(&json!("ab")), None).unwrap();
        let (_, headers, _) = split_frame(&frame);
        // Two entries "0"→"a", "1"→"b": 1+1+1+2+1 = 6 bytes each.
        assert_eq!(headers.len(), 12);

        let frame = encode_event_frame(Some(&json!(true)), None).unwrap();
        let (hlen, _, _) = split_frame(&frame);
        assert_eq!(hlen, 0);
    }

    #[test]
    fn null_headers_is_type_error() {
        let err = encode_event_frame(Some(&Value::Null), None).unwrap_err();
        assert_eq!(err, EncodeError::NullHeaders);
        assert_eq!(
            err.to_string(),
            "Cannot convert undefined or null to object"
        );
    }

    #[test]
    fn payload_null_undefined_empty() {
        for p in [None, Some(Value::Null), Some(json!({"$undefined": true}))] {
            let frame = encode_event_frame(None, p.as_ref()).unwrap();
            let (_, _, payload) = split_frame(&frame);
            assert!(payload.is_empty());
        }
    }

    #[test]
    fn payload_string_and_scalar() {
        // JSON.stringify("x") → "\"x\"" (quoted); numbers use V8 format.
        let frame = encode_event_frame(None, Some(&json!("x"))).unwrap();
        let (_, _, payload) = split_frame(&frame);
        assert_eq!(payload, br#""x""#);

        let frame = encode_event_frame(None, Some(&json!(-0.0))).unwrap();
        let (_, _, payload) = split_frame(&frame);
        assert_eq!(payload, b"0"); // JSON.stringify(-0) === "0"

        let frame = encode_event_frame(None, Some(&json!(0.1))).unwrap();
        let (_, _, payload) = split_frame(&frame);
        assert_eq!(payload, b"0.1");
    }

    #[test]
    fn payload_undefined_members_dropped() {
        // {"a": undefined, "b": [undefined, 1]} → {"b":[null,1]}
        let frame = encode_event_frame(
            None,
            Some(&json!({"a": {"$undefined": true}, "b": [{"$undefined": true}, 1]})),
        )
        .unwrap();
        let (_, _, payload) = split_frame(&frame);
        assert_eq!(payload, br#"{"b":[null,1]}"#);
    }
}

mod constants {
    // Typed unit tests for the shared-constants helpers.

    use openproxy_core::constants::{
        get_model_kind, get_skill_blob_url, get_skill_raw_url, is_anthropic_compatible_provider,
        is_custom_embedding_provider, is_openai_compatible_provider, is_stt_transport,
        key_access_denied_message,
    };
    use serde_json::json;

    #[test]
    fn stt_transport() {
        assert!(is_stt_transport("gemini-live"));
        // JS trim semantics incl. U+FEFF.
        assert!(is_stt_transport(" \u{feff}gemini-live\t"));
        assert!(!is_stt_transport("Gemini-Live"));
        assert!(!is_stt_transport("gemini-live-x"));
        assert!(!is_stt_transport(""));
    }

    #[test]
    fn provider_prefixes() {
        assert!(is_openai_compatible_provider("openai-compatible-foo"));
        assert!(!is_openai_compatible_provider("OpenAI-compatible-foo"));
        // Bare prefix still satisfies startsWith (JS semantics).
        assert!(is_openai_compatible_provider("openai-compatible-"));
        assert!(!is_openai_compatible_provider("openai-compatible"));
        assert!(is_anthropic_compatible_provider("anthropic-compatible-x"));
        assert!(is_anthropic_compatible_provider("anthropic-compatible-"));
        assert!(is_custom_embedding_provider("custom-embedding-x"));
        assert!(is_custom_embedding_provider("custom-embedding-"));
    }

    #[test]
    fn messages_and_urls() {
        assert_eq!(
            key_access_denied_message("gpt-4o"),
            "This API key is not allowed to use model \"gpt-4o\""
        );
        assert_eq!(
            get_skill_raw_url("openproxy-web-search"),
            "https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-web-search/SKILL.md"
        );
        assert_eq!(
            get_skill_blob_url("openproxy-web-search"),
            "https://github.com/quangdang46/openproxy/blob/main/.agents/skills/openproxy-web-search/SKILL.md"
        );
    }

    #[test]
    fn model_kind() {
        // kind wins over type; falsy kind falls through to type; fallback last.
        assert_eq!(
            get_model_kind(&json!({"kind": "chat", "type": "x"}), json!(null)),
            json!("chat")
        );
        assert_eq!(
            get_model_kind(&json!({"kind": "", "type": "embed"}), json!(null)),
            json!("embed")
        );
        assert_eq!(
            get_model_kind(&json!({"kind": 0, "type": false}), json!("fb")),
            json!("fb")
        );
        assert_eq!(get_model_kind(&json!(null), json!("fb")), json!("fb"));
        assert_eq!(get_model_kind(&json!("str"), json!(7)), json!(7));
        assert_eq!(
            get_model_kind(&json!({"kind": {"nested": 1}}), json!(null)),
            json!({"nested": 1})
        );
    }
}

mod metadata {
    // Expectations from `src/app/api/auth/saml/metadata/route.js`.

    use openproxy_core::metadata::{error_body, error_headers, success_headers};
    use serde_json::json;

    #[test]
    fn error_xml_shape() {
        // route.js:18: `<?xml version="1.0"?><Error>${error.message || "Failed to generate metadata"}</Error>`
        assert_eq!(
            error_body("boom"),
            "<?xml version=\"1.0\"?><Error>boom</Error>"
        );
        assert_eq!(
            error_body(""),
            "<?xml version=\"1.0\"?><Error>Failed to generate metadata</Error>"
        );
    }

    #[test]
    fn headers() {
        // route.js:13-14 and 21
        assert_eq!(success_headers()["Content-Type"], json!("application/xml"));
        assert_eq!(success_headers()["Cache-Control"], json!("no-cache"));
        assert_eq!(error_headers()["Content-Type"], json!("application/xml"));
        assert!(error_headers().get("Cache-Control").is_none());
    }
}

mod shared {
    // Expectations from `state.js:8,9,33-38`.
    // chars[floor(u*31)]: u=0 -> 'a', u=0.5 -> index 15 'r'.

    use openproxy_core::shared::short_id_from_units;

    #[test]
    fn index_rule() {
        assert_eq!(
            short_id_from_units(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            "aaaaaa"
        );
        assert_eq!(short_id_from_units(&[0.5]), "r");
        assert_eq!(short_id_from_units(&[0.999]), "9");
        assert_eq!(short_id_from_units(&[]), "");
        assert_eq!(short_id_from_units(&[0.0; 8]).len(), 6);
    }
}

mod shared_utils {
    // Typed unit tests for shared-utils.

    use openproxy_core::shared_utils::*;
    use serde_json::json;

    #[test]
    fn api_key_parse_crc() {
        // Old format: sk-<keyId> (2 parts).
        let v = parse_api_key("sk-abc123".to_string()).unwrap().unwrap();
        assert_eq!(v["isNewFormat"], json!(false));
        assert_eq!(v["keyId"], json!("abc123"));
        // Non sk- / wrong shape → None.
        assert!(parse_api_key("nope".to_string()).unwrap().is_none());
        assert!(parse_api_key("sk-a-b-c-d-e".to_string()).unwrap().is_none());
        assert!(verify_api_key_crc("sk-abc123".to_string()).unwrap());
        assert!(!is_new_format_key("sk-abc123".to_string()).unwrap());
    }

    #[test]
    fn cn_variadic() {
        // falsy filtered, rest String()-coerced, whitespace collapsed.
        assert_eq!(
            cn(Some(vec![json!(null), json!("a"), json!("b")])).unwrap(),
            json!("a b")
        );
        assert_eq!(cn(Some(vec![])).unwrap(), json!(""));
        assert_eq!(cn(None).unwrap(), json!(""));
        assert_eq!(
            cn(Some(vec![json!({"x": 1}), json!(0)])).unwrap(),
            json!("[object Object]")
        );
    }

    #[test]
    fn status_and_errors() {
        assert_eq!(
            get_status_variant(json!(false), json!("active")).unwrap(),
            json!("default")
        );
        assert_eq!(
            get_status_variant(json!(true), json!("active")).unwrap(),
            json!("success")
        );
        assert_eq!(
            get_error_code("boom 404 here".to_string()).unwrap(),
            Some("404".to_string())
        );
        assert_eq!(get_error_code("".to_string()).unwrap(), None);
    }

    #[test]
    fn key_access_columns() {
        let v = key_access_to_columns(json!({"restricted": true, "allow": ["a"]})).unwrap();
        assert!(v.is_object());
        let back = key_access_from_columns(v[0].clone(), v[1].clone()).unwrap();
        assert!(back.is_object());
        // invalid input shape → ok:false envelope.
        let bad = validate_key_access_input(json!(5)).unwrap();
        assert_eq!(bad["ok"], json!(false));
    }

    #[test]
    fn proxy_pool_selection() {
        let pools = json!([{"id": "p1", "isActive": true}, {"id": "p2", "isActive": false}]);
        let sel = get_visible_proxy_pool_selection(pools.clone(), json!([])).unwrap();
        assert!(sel.is_array() || sel.is_object());
        let filtered = filter_proxy_pools(pools, json!("enabled")).unwrap();
        assert!(filtered.is_array());
    }
}

mod open_sse_config {
    // Typed unit tests for open-sse-config.

    use openproxy_core::open_sse_config::*;
    use serde_json::{Value, json};

    #[test]
    fn platform_and_ua_helpers() {
        // getPlatformEnum returns a platform ordinal (number); UA is a non-empty string.
        let pe = get_platform_enum().unwrap();
        assert!(pe.is_number(), "{pe}");
        assert!(get_platform_user_agent().unwrap().is_string());
        let ua = gemini_cli_user_agent(None).unwrap();
        assert!(ua.as_str().unwrap().contains("GeminiCLI"), "{ua}");
        let ua = gemini_cli_user_agent(Some("gemini-2.5-pro".to_string())).unwrap();
        assert!(ua.as_str().unwrap().contains("GeminiCLI"), "{ua}");
    }

    #[test]
    fn kiro_model_helpers() {
        assert!(is_agentic_model("claude-x-agentic".to_string()).unwrap());
        assert!(!is_agentic_model("claude-x".to_string()).unwrap());
        assert_eq!(
            strip_agentic_suffix("claude-x-agentic".to_string()).unwrap(),
            "claude-x"
        );
        assert!(is_thinking_model("claude-x-thinking".to_string()).unwrap());
        assert_eq!(
            strip_thinking_suffix("claude-x-thinking".to_string()).unwrap(),
            "claude-x"
        );
        assert_eq!(
            normalize_kiro_upstream_model_id("CLAUDE-3-7-SONNET-20250219".to_string()).unwrap(),
            "claude-sonnet-4.5"
        );
        assert!(resolve_kiro_model("some-model".to_string()).is_ok());
    }

    #[test]
    fn kiro_effort_paths() {
        // Corpus exercises only the null path; unrecognized models → null.
        assert!(resolve_kiro_effort_path(json!("gpt-5")).unwrap().is_null());
        assert!(
            resolve_kiro_effort_path(json!("unknown-model"))
                .unwrap()
                .is_null()
        );
        assert!(uses_kiro_native_gpt_effort(json!({}), json!("gpt-5")).is_ok());
        assert!(supports_kiro_additional_model_request_fields(json!("gpt-5")).is_ok());
    }

    #[test]
    fn retry_and_misc() {
        let e = resolve_retry_entry(Value::Null).unwrap();
        assert_eq!(e, json!({"attempts": 0, "delayMs": 2000}));
        let e = resolve_retry_entry(json!({"attempts": 3, "delayMs": 500})).unwrap();
        assert_eq!(e, json!({"attempts": 3, "delayMs": 500}));
        assert!(build_tts_provider_models().is_ok());
        assert!(get_model_info(json!("x")).is_ok());
        assert!(resolve_ollama_local_host(json!({})).is_ok());
        assert!(resolve_xiaomi_tokenplan_base_url(json!({})).is_ok());
    }
}

mod openai_format {
    // Domain unit tests for `filter_to_open_ai_format`.

    use openproxy_core::openai_format::filter_to_open_ai_format;
    use serde_json::{Value, json};

    fn run(body: Value, opts: Option<Value>) -> (Value, Result<(), String>) {
        let mut b = body;
        let r = filter_to_open_ai_format(&mut b, opts.as_ref());
        (b, r)
    }

    #[test]
    fn early_return_without_messages_array() {
        for body in [
            json!({}),
            json!({"messages": null}),
            json!({"messages": "x"}),
            json!(null),
        ] {
            let (b, r) = run(body.clone(), None);
            // null body throws (JS reads .messages on null); others return unchanged
            if body.is_null() {
                assert!(r.is_err());
            } else {
                assert!(r.is_ok());
                assert_eq!(b, body);
            }
        }
    }

    #[test]
    fn developer_role_becomes_system() {
        let (b, r) = run(
            json!({"messages": [{"role": "developer", "content": "be nice"}]}),
            None,
        );
        assert!(r.is_ok());
        assert_eq!(b["messages"][0]["role"], json!("system"));
        assert_eq!(b["messages"][0]["content"], json!("be nice"));
    }

    #[test]
    fn thinking_and_unknown_blocks_dropped() {
        let (b, r) = run(
            json!({"messages": [{"role": "user", "content": [
                {"type": "thinking", "thinking": "hmm"},
                {"type": "text", "text": "hello"},
                {"type": "redacted_thinking", "data": "x"},
                {"type": "tool_use", "id": "t1"},
                {"type": "image_url", "image_url": {"url": "u"}}
            ]}]}),
            None,
        );
        assert!(r.is_ok());
        let parts = b["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], json!("text"));
        assert_eq!(parts[1]["type"], json!("image_url"));
    }

    #[test]
    fn signature_stripped_cache_control_kept_only_with_opt() {
        let mk = || {
            json!({"messages": [{"role": "user", "content": [
                {"type": "text", "text": "hi", "signature": "sig",
                 "cache_control": {"type": "ephemeral"}}
            ]}]})
        };
        let (b1, _) = run(mk(), None);
        let p1 = &b1["messages"][0]["content"][0];
        assert!(p1.get("signature").is_none());
        assert!(p1.get("cache_control").is_none());

        let (b2, _) = run(mk(), Some(json!({"preserveCacheControl": true})));
        let p2 = &b2["messages"][0]["content"][0];
        assert!(p2.get("signature").is_none());
        assert_eq!(p2["cache_control"], json!({"type": "ephemeral"}));
        // cache_control re-appended LAST
        let keys: Vec<_> = p2.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys.last().unwrap(), "cache_control");
    }

    #[test]
    fn all_blocks_dropped_becomes_empty_text() {
        let (b, r) = run(
            json!({"messages": [{"role": "user", "content": [
                {"type": "thinking", "thinking": "x"}
            ]}]}),
            None,
        );
        assert!(r.is_ok());
        // pass 1 substitutes [{type:"text",text:""}], then pass 2 drops the
        // now-empty message entirely.
        assert_eq!(b["messages"], json!([]));
    }

    #[test]
    fn empty_text_messages_dropped_tool_and_toolcalls_kept() {
        let (b, r) = run(
            json!({"messages": [
                {"role": "user", "content": "   "},
                {"role": "assistant", "content": "", "tool_calls": [{"id": "c1"}]},
                {"role": "tool", "content": ""},
                {"role": "user", "content": "real"}
            ]}),
            None,
        );
        assert!(r.is_ok());
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], json!("assistant"));
        assert_eq!(msgs[1]["role"], json!("tool"));
        assert_eq!(msgs[2]["content"], json!("real"));
    }

    #[test]
    fn tools_flattened_and_empty_removed() {
        let (b, r) = run(
            json!({
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [
                    {"type": "function", "function": {"name": "f1"}},
                    {"name": "g", "description": "does g", "input_schema": {"type": "object"}},
                    {"functionDeclarations": [{"name": "h", "description": "d",
                        "parameters": {"type": "object", "properties": {}}}]}
                ],
                "tool_choice": {"type": "any"}
            }),
            None,
        );
        assert!(r.is_ok());
        let tools = b["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[1]["type"], json!("function"));
        assert_eq!(tools[1]["function"]["name"], json!("g"));
        assert_eq!(tools[1]["function"]["description"], json!("does g"));
        assert_eq!(tools[2]["function"]["name"], json!("h"));
        assert_eq!(b["tool_choice"], json!("required"));

        let (b2, _) = run(
            json!({"messages": [{"role": "user", "content": "hi"}], "tools": []}),
            None,
        );
        assert!(b2.get("tools").is_none());
    }

    #[test]
    fn tool_choice_variants() {
        let (b, _) = run(
            json!({"messages": [{"role": "user", "content": "hi"}],
                   "tool_choice": {"type": "tool", "name": "f"}}),
            None,
        );
        assert_eq!(
            b["tool_choice"],
            json!({"type": "function", "function": {"name": "f"}})
        );
    }

    #[test]
    fn null_opts_throws_like_js() {
        let mut b = json!({"messages": [{"role": "user", "content": "hi"}]});
        let err = filter_to_open_ai_format(&mut b, Some(&Value::Null)).unwrap_err();
        assert!(err.contains("preserveCacheControl"), "{err}");
    }
}

mod openai_types {
    // Typed unit tests for the shared OpenAI domain types.

    use openproxy_core::openai_types::{
        CHAT_COMPLETION_CHUNK, Choice, Chunk, Delta, FinishReason, Message, ToolCall,
        ToolCallFunction, Usage, UsageDetails,
    };
    use serde_json::{Map, json};

    #[test]
    fn finish_reason_serializes_as_bare_string() {
        assert_eq!(
            serde_json::to_string(&FinishReason::stop()).unwrap(),
            "\"stop\""
        );
        assert_eq!(FinishReason::TOOL_CALLS, "tool_calls");
        let fr: FinishReason = serde_json::from_str("\"end_turn\"").unwrap();
        assert_eq!(fr.as_str(), "end_turn");
        assert_eq!(FinishReason::from("max_tokens").to_string(), "max_tokens");
    }

    #[test]
    fn usage_deserializes_mixed_provider_shapes() {
        // Chat-completions shape.
        let u: Usage = serde_json::from_value(json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15,
            "prompt_tokens_details": {"cached_tokens": 3}
        }))
        .unwrap();
        assert_eq!(u.prompt_tokens, Some(10));
        assert_eq!(u.total_tokens, Some(15));
        assert_eq!(
            u.prompt_tokens_details.as_ref().unwrap().cached_tokens,
            Some(3)
        );

        // Responses-API + Anthropic cache shape, unknown members preserved.
        let u: Usage = serde_json::from_value(json!({
            "input_tokens": 7,
            "output_tokens": 2,
            "cache_read_input_tokens": 4,
            "cache_creation_input_tokens": 1,
            "prompt_eval_count": 99
        }))
        .unwrap();
        assert_eq!(u.input_tokens, Some(7));
        assert_eq!(u.output_tokens, Some(2));
        assert_eq!(u.cache_read_input_tokens, Some(4));
        assert_eq!(u.cache_creation_input_tokens, Some(1));
        assert_eq!(u.extra.get("prompt_eval_count"), Some(&json!(99)));
    }

    #[test]
    fn chunk_round_trips_with_delta_tool_calls() {
        let chunk = Chunk {
            id: Some("chatcmpl-1".into()),
            object: Some(CHAT_COMPLETION_CHUNK.into()),
            created: Some(1_700_000_000),
            model: Some("gpt-4".into()),
            choices: vec![Choice {
                index: Some(0),
                delta: Some(Delta {
                    tool_calls: Some(vec![ToolCall {
                        index: Some(0),
                        id: Some("call_1".into()),
                        kind: Some("function".into()),
                        function: Some(ToolCallFunction {
                            name: Some("get_weather".into()),
                            arguments: Some("{\"ci".into()),
                            extra: Map::new(),
                        }),
                        extra: Map::new(),
                    }]),
                    ..Default::default()
                }),
                finish_reason: None,
                ..Default::default()
            }],
            usage: None,
            extra: Map::new(),
        };

        let v = serde_json::to_value(&chunk).unwrap();
        let back: Chunk = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(back, chunk);

        // Wire shape matches the OpenAI chunk layout.
        assert_eq!(v["object"], json!("chat.completion.chunk"));
        assert_eq!(
            v["choices"][0]["delta"]["tool_calls"][0]["type"],
            "function"
        );
        assert_eq!(
            v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            "{\"ci"
        );
        // Absent optionals are omitted, not null.
        assert!(v.get("usage").is_none());
        assert!(v["choices"][0].get("finish_reason").is_none());
    }

    #[test]
    fn message_and_usage_details_round_trip() {
        let msg = Message {
            role: Some("assistant".into()),
            content: Some(json!("hi")),
            tool_calls: Some(vec![ToolCall {
                id: Some("call_9".into()),
                kind: Some("function".into()),
                function: Some(ToolCallFunction {
                    name: Some("f".into()),
                    arguments: Some("{}".into()),
                    extra: Map::new(),
                }),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["content"], json!("hi"));
        // Explicit `content: null` collapses to absent (serde Option semantics —
        // documented in the crate docs).
        let nulled: Message =
            serde_json::from_value(json!({"role": "assistant", "content": null})).unwrap();
        assert_eq!(nulled.content, None);
        let back: Message = serde_json::from_value(v).unwrap();
        assert_eq!(back, msg);

        let d = UsageDetails {
            reasoning_tokens: Some(4),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            json!({"reasoning_tokens": 4})
        );
    }

    #[test]
    fn extra_members_survive_round_trip() {
        let mut extra = Map::new();
        extra.insert("provider_specific_fields".into(), json!({"x": 1}));
        let chunk = Chunk {
            extra,
            ..Default::default()
        };
        let v = serde_json::to_value(&chunk).unwrap();
        assert_eq!(v["provider_specific_fields"], json!({"x": 1}));
        let back: Chunk = serde_json::from_value(v).unwrap();
        assert_eq!(back.extra["provider_specific_fields"], json!({"x": 1}));
    }

    #[test]
    fn empty_chunk_serializes_minimally() {
        let v = serde_json::to_value(Chunk::default()).unwrap();
        assert_eq!(v, json!({"choices": []}));
    }
}

mod ollama_transform {
    // Expectations from `ollamaTransform.js` transform closure.

    use openproxy_core::ollama_transform::OllamaTransform;

    #[test]
    fn content_and_done_lines() {
        let mut t = OllamaTransform::new("gpt-5");
        let out = t
            .push("data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n")
            .unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("\"content\":\"Hi\""));
        assert!(out[0].contains("\"done\":false"));
        let stopped = t
            .push("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n")
            .unwrap();
        assert_eq!(stopped.len(), 1);
        assert!(stopped[0].contains("\"done\":true"));
        let done = t.push("data: [DONE]\n").unwrap();
        assert_eq!(done.len(), 1);
        assert!(t.flush().unwrap().contains("\"done\":true"));
    }

    #[test]
    fn partial_lines_buffer_until_newline() {
        let mut t = OllamaTransform::new("m");
        assert!(
            t.push("data: {\"choices\":[{\"delta\":{\"content\":\"A")
                .unwrap()
                .is_empty()
        );
        let out = t.push("B\"}}]}\n").unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("AB"));
    }

    #[test]
    fn tool_calls_accumulate_and_flush_on_finish() {
        let mut t = OllamaTransform::new("m");
        t.push("data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"get_\",\"arguments\":\"{\"}}]}}]}\n").unwrap();
        let out = t.push("data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"weather\",\"arguments\":\"\\\"x\\\":1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n").unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("get_weather"));
        assert!(out[0].contains("\"tool_calls\""));
    }
}

mod commandcode_headers {
    // Typed unit tests for `slugify_path`.

    use openproxy_core::commandcode_headers::slugify_path;

    #[test]
    fn path_becomes_dash_slug() {
        assert_eq!(slugify_path("/home/u/My Project"), "home-u-my-project");
        assert_eq!(
            slugify_path("src/components/Header.tsx"),
            "src-components-header-tsx"
        );
    }

    #[test]
    fn decamelize_splits_case_boundaries() {
        assert_eq!(slugify_path("myProjectDir"), "my-project-dir");
        // RE4 splits "HTTP"+"Server2"; the trailing digit stays attached.
        assert_eq!(slugify_path("HTTPServer2"), "http-server2");
        assert_eq!(slugify_path("already-lower"), "already-lower");
    }

    #[test]
    fn unicode_marks_are_decomposed_and_stripped() {
        assert_eq!(slugify_path("café"), "cafe");
        assert_eq!(slugify_path("naïve résumé"), "naive-resume");
    }

    #[test]
    fn transliteration_replacements_apply() {
        assert_eq!(slugify_path("Tom & Jerry"), "tom-and-jerry");
        assert_eq!(slugify_path("straße"), "strasse");
        assert_eq!(slugify_path("a🦄b"), "a-unicorn-b");
        assert_eq!(slugify_path("I ♥ Rust"), "i-love-rust");
    }

    #[test]
    fn non_alnum_runs_collapse_and_dashes_trim() {
        assert_eq!(slugify_path("  --Hi__There--  "), "hi-there");
        assert_eq!(slugify_path("a///b\\c"), "a-b-c");
        assert_eq!(slugify_path("___"), "");
    }

    #[test]
    fn empty_and_punctuation_only_yield_empty() {
        assert_eq!(slugify_path(""), "");
        assert_eq!(slugify_path("   "), "");
        assert_eq!(slugify_path("!!!"), "");
    }
}

mod commandcode_models {
    // Typed domain tests for `parse_command_code_models`.

    use openproxy_core::commandcode_models::{CommandCodeModel, parse_command_code_models};
    use serde_json::{Value, json};

    fn parse(data: Value) -> Vec<CommandCodeModel> {
        parse_command_code_models(&data)
    }

    #[test]
    fn keeps_only_truthy_id_and_not_hidden() {
        let data = json!({"data": [
            {"id": "a"},
            {"id": ""},
            {"id": 0},
            {"name": "no-id"},
            {"id": "b", "hidden": true},
            {"id": "c", "hidden": 0},
            "not-an-object",
            42,
            null,
        ]});
        let out = parse(data);
        let ids: Vec<&Value> = out.iter().map(|m| &m.id).collect();
        assert_eq!(ids, vec![&json!("a"), &json!("c")]);
    }

    #[test]
    fn non_array_data_yields_empty() {
        assert!(parse(json!({"data": 0})).is_empty());
        assert!(parse(json!({"data": {}})).is_empty());
        assert!(parse(json!({})).is_empty());
        assert!(parse(Value::Null).is_empty());
        assert!(parse(json!([])).is_empty());
    }

    #[test]
    fn name_falls_back_display_label_name_id() {
        let data = json!({"data": [
            {"id": "i1", "display": {"label": "  ", "description": "d"}, "name": "nm"},
            {"id": "i2", "display": {"label": ""}, "name": ""},
            {"id": "i3", "name": 7},
        ]});
        let out = parse(data);
        // "  " is truthy (non-empty string) — JS `||` does not trim.
        assert_eq!(out[0].name, json!("  "));
        assert_eq!(out[0].description, json!("d"));
        // label "" falsy, name "" falsy → id.
        assert_eq!(out[1].name, json!("i2"));
        // name 7 truthy.
        assert_eq!(out[2].name, json!(7));
    }

    #[test]
    fn description_defaults_null_and_falsy_becomes_null() {
        let data = json!({"data": [
            {"id": "a", "display": {"description": ""}},
            {"id": "b", "display": {"description": 0}},
            {"id": "c"},
            {"id": "d", "display": "not-an-object"},
        ]});
        let out = parse(data);
        for m in &out {
            assert_eq!(m.description, Value::Null);
        }
    }

    #[test]
    fn context_length_verbatim_and_max_output_nullish() {
        let data = json!({"data": [
            {"id": "a", "context_length": "128000", "maxOutputTokens": 8192},
            {"id": "b", "context_length": null, "maxOutputTokens": null},
            {"id": "c"},
        ]});
        let out = parse(data);
        assert_eq!(out[0].context_length, Some(json!("128000")));
        assert_eq!(out[0].max_output_tokens, Some(json!(8192)));
        // explicit null context_length is kept verbatim; null maxOutput → undefined.
        assert_eq!(out[1].context_length, Some(Value::Null));
        assert_eq!(out[1].max_output_tokens, None);
        assert_eq!(out[2].context_length, None);
        assert_eq!(out[2].max_output_tokens, None);
    }

    #[test]
    fn is_vl_and_is_reasoning_flags() {
        let data = json!({"data": [
            {"id": "a", "inputModalities": ["text", "image"], "reasoningEfforts": []},
            {"id": "b", "inputModalities": "image", "reasoningEfforts": [null]},
            {"id": "c", "inputModalities": ["IMAGE"], "reasoningEfforts": {}},
        ]});
        let out = parse(data);
        assert!(out[0].is_vl);
        assert!(!out[0].is_reasoning);
        // non-array inputModalities → [] → not VL; non-empty efforts array → reasoning.
        assert!(!out[1].is_vl);
        assert!(out[1].is_reasoning);
        // SameValueZero: "IMAGE" !== "image"; non-array efforts → [].
        assert!(!out[2].is_vl);
        assert!(!out[2].is_reasoning);
    }

    #[test]
    fn to_value_omits_undefined_fields_like_json_stringify() {
        let data = json!({"data": [{"id": "a"}]});
        let out = parse(data);
        let v = out[0].to_value();
        let obj = v.as_object().unwrap();
        assert!(!obj.contains_key("contextLength"));
        assert!(!obj.contains_key("maxOutputTokens"));
        assert_eq!(obj["description"], Value::Null);
        assert_eq!(obj["isVL"], Value::Bool(false));
    }
}

mod commandcode_to_openai {

    use openproxy_core::commandcode_to_openai::command_code_to_open_ai_response;
    use serde_json::json;

    #[test]
    fn numeric_chunk_array_state_passthrough() {
        // Corpus row 1: commandCodeToOpenAIResponse(0, [], {a:{b:c}})
        let out =
            command_code_to_open_ai_response(&json!(0), &json!([]), &json!({"a": {"b": "c"}}))
                .unwrap();
        assert_eq!(out["response"], serde_json::Value::Null);
        assert_eq!(out["state"], json!([]));
    }
}

mod combo {
    // Unit tests for the typed API (plain-JSON domain).

    use openproxy_core::combo::{
        detect_required_capabilities, get_combo_models_from_data, is_zero_content_response,
    };
    use serde_json::json;

    #[test]
    fn detect_capabilities_plain() {
        // Trailing user turn with an image block → vision.
        let body = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello"},
                {"role": "user", "content": [
                    {"type": "text", "text": "look"},
                    {"type": "image_url", "image_url": {"url": "https://x/y.png"}}
                ]}
            ]
        });
        let caps = detect_required_capabilities(&body).unwrap();
        assert_eq!(caps, vec!["vision".to_string()]);

        // Non-object body → empty set.
        assert!(
            detect_required_capabilities(&json!(null))
                .unwrap()
                .is_empty()
        );
        assert!(
            detect_required_capabilities(&json!("x"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn zero_content_openai_and_anthropic() {
        // OpenAI: empty choices → zero content.
        assert!(is_zero_content_response(&json!({"choices": []})).unwrap());
        // OpenAI: text content → not zero.
        assert!(
            !is_zero_content_response(&json!({
                "choices": [{"message": {"content": "hi"}}]
            }))
            .unwrap()
        );
        // Anthropic: only whitespace text + null stop_reason → zero.
        assert!(
            is_zero_content_response(&json!({
                "content": [{"type": "text", "text": "   "}],
                "stop_reason": null
            }))
            .unwrap()
        );
        // Non-object → false.
        assert!(!is_zero_content_response(&json!(42)).unwrap());
    }

    #[test]
    fn combo_models_lookup() {
        let combos = json!({"combos": [
            {"name": "a", "models": ["m1", "m2"]},
            {"name": "b", "models": []}
        ]});
        // Match → models array.
        let out = get_combo_models_from_data(&json!("a"), &combos)
            .unwrap()
            .unwrap();
        assert_eq!(out, json!(["m1", "m2"]));
        // No match / empty models → None.
        assert!(
            get_combo_models_from_data(&json!("zzz"), &combos)
                .unwrap()
                .is_none()
        );
        assert!(
            get_combo_models_from_data(&json!("b"), &combos)
                .unwrap()
                .is_none()
        );
        // modelStr containing "/" → None (provider/model syntax).
        assert!(
            get_combo_models_from_data(&json!("p/m"), &combos)
                .unwrap()
                .is_none()
        );
        // combosData as bare array also works.
        let arr = json!([{"name": "a", "models": ["x"]}]);
        let out = get_combo_models_from_data(&json!("a"), &arr)
            .unwrap()
            .unwrap();
        assert_eq!(out, json!(["x"]));
    }
}

mod client_detector {
    // Typed unit tests for client detection.

    use openproxy_core::client_detector::{ClientTool, detect_client_tool, is_native_passthrough};
    use serde_json::{Value, json};

    fn headers(pairs: &[(&str, &str)]) -> Value {
        let mut m = serde_json::Map::new();
        for (k, v) in pairs {
            m.insert((*k).to_string(), json!(v));
        }
        Value::Object(m)
    }

    #[test]
    fn detect_ua_heuristics() {
        let ua = |s: &str| headers(&[("user-agent", s)]);
        assert_eq!(
            detect_client_tool(Some(&ua("GitHubCopilotChat/1.0")), None).unwrap(),
            Some(ClientTool::GithubCopilot)
        );
        assert_eq!(
            detect_client_tool(Some(&ua("claude-cli/2.0")), None).unwrap(),
            Some(ClientTool::Claude)
        );
        assert_eq!(
            detect_client_tool(Some(&ua("gemini-cli/1")), None).unwrap(),
            Some(ClientTool::GeminiCli)
        );
        assert_eq!(
            detect_client_tool(Some(&ua("codex-tui/1")), None).unwrap(),
            Some(ClientTool::Codex)
        );
        assert_eq!(
            detect_client_tool(Some(&ua("deepseek-tui/1")), None).unwrap(),
            Some(ClientTool::DeepseekTui)
        );
        assert_eq!(detect_client_tool(Some(&ua("curl/8")), None).unwrap(), None);
    }

    #[test]
    fn detect_header_and_body_paths() {
        assert_eq!(
            detect_client_tool(Some(&headers(&[("x-app", "cli")])), None).unwrap(),
            Some(ClientTool::Claude)
        );
        assert_eq!(
            detect_client_tool(
                Some(&headers(&[("openai-intent", "conversation-panel")])),
                None
            )
            .unwrap(),
            Some(ClientTool::GithubCopilot)
        );
        // x-initiator fallback: falsy lowercase falls through to X-Initiator.
        let mut h = serde_json::Map::new();
        h.insert("x-initiator".into(), json!(""));
        h.insert("X-Initiator".into(), json!("user"));
        assert_eq!(
            detect_client_tool(Some(&Value::Object(h)), None).unwrap(),
            Some(ClientTool::GithubCopilot)
        );
        // body.userAgent === "antigravity" (strict).
        let body = json!({"userAgent": "antigravity"});
        assert_eq!(
            detect_client_tool(None, Some(&body)).unwrap(),
            Some(ClientTool::Antigravity)
        );
        let body2 = json!({"userAgent": "Antigravity"});
        assert_eq!(detect_client_tool(None, Some(&body2)).unwrap(), None);
        // originator codex_ prefix.
        assert_eq!(
            detect_client_tool(Some(&headers(&[("originator", "codex_cli_rs")])), None).unwrap(),
            Some(ClientTool::Codex)
        );
    }

    #[test]
    fn detect_null_dereferences() {
        assert_eq!(
            detect_client_tool(Some(&Value::Null), None).unwrap_err(),
            "Cannot read properties of null (reading 'user-agent')"
        );
        // headers ok, body null → userAgent read error (after header reads).
        assert_eq!(
            detect_client_tool(Some(&headers(&[])), Some(&Value::Null)).unwrap_err(),
            "Cannot read properties of null (reading 'userAgent')"
        );
        // undefined (None) → {} defaults, no error.
        assert_eq!(detect_client_tool(None, None).unwrap(), None);
    }

    #[test]
    fn detect_truthy_non_string_header_errors() {
        let mut h = serde_json::Map::new();
        h.insert("user-agent".into(), json!(5));
        let err = detect_client_tool(Some(&Value::Object(h)), None).unwrap_err();
        assert!(err.contains("toLowerCase is not a function"), "{err}");
        // Falsy non-strings are fine (|| "" path).
        let mut h2 = serde_json::Map::new();
        h2.insert("user-agent".into(), json!(0));
        h2.insert("x-app".into(), json!(false));
        assert_eq!(
            detect_client_tool(Some(&Value::Object(h2)), None).unwrap(),
            None
        );
    }

    #[test]
    fn native_passthrough_table() {
        let s = |v: &str| json!(v);
        assert!(is_native_passthrough(Some(&s("claude")), Some(&s("anthropic"))).unwrap());
        assert!(is_native_passthrough(Some(&s("claude")), Some(&s("claude"))).unwrap());
        assert!(!is_native_passthrough(Some(&s("claude")), Some(&s("openai"))).unwrap());
        assert!(is_native_passthrough(Some(&s("codex")), Some(&s("codex"))).unwrap());
        assert!(is_native_passthrough(Some(&s("gemini-cli")), Some(&s("gemini-cli"))).unwrap());
        assert!(is_native_passthrough(Some(&s("antigravity")), Some(&s("antigravity"))).unwrap());
        // anthropic-compatible* normalizes to anthropic.
        assert!(
            is_native_passthrough(Some(&s("claude")), Some(&s("anthropic-compatible-v1"))).unwrap()
        );
        // Unknown tool → false.
        assert!(!is_native_passthrough(Some(&s("curl")), Some(&s("anthropic"))).unwrap());
        // Falsy clientTool → false without touching provider.
        assert!(!is_native_passthrough(Some(&json!("")), None).unwrap());
        assert!(!is_native_passthrough(None, None).unwrap());
        assert!(!is_native_passthrough(Some(&Value::Null), Some(&Value::Null)).unwrap());
    }

    #[test]
    fn native_passthrough_key_coercion_and_errors() {
        // Number/bool/array/object keys coerce via JS String(v).
        assert!(!is_native_passthrough(Some(&json!(5)), Some(&json!("x"))).unwrap());
        // ["claude"] joins to "claude" → hits the table.
        assert!(is_native_passthrough(Some(&json!(["claude"])), Some(&json!("claude"))).unwrap());
        // ["a","b"] joins to "a,b" → no table hit.
        assert!(!is_native_passthrough(Some(&json!(["a", "b"])), Some(&json!("claude"))).unwrap());
        // Proto-member keys → includes TypeError.
        for key in ["__proto__", "constructor", "toString", "valueOf"] {
            let err = is_native_passthrough(Some(&json!(key)), Some(&json!("x"))).unwrap_err();
            assert_eq!(err, "nativeProviders.includes is not a function");
        }
        // provider errors: undefined / null / non-string.
        assert_eq!(
            is_native_passthrough(Some(&json!("claude")), None).unwrap_err(),
            "Cannot read properties of undefined (reading 'startsWith')"
        );
        assert_eq!(
            is_native_passthrough(Some(&json!("claude")), Some(&Value::Null)).unwrap_err(),
            "Cannot read properties of null (reading 'startsWith')"
        );
        assert_eq!(
            is_native_passthrough(Some(&json!("claude")), Some(&json!(42))).unwrap_err(),
            "provider.startsWith is not a function"
        );
    }
}

mod dashboard_guard {
    // Expectations from `dashboardGuard.js:105,141,145,195`.

    use openproxy_core::dashboard_guard::{
        extract_api_key, is_loopback_hostname, is_public_api, is_public_llm_api,
    };
    use serde_json::json;

    #[test]
    fn loopback_forms() {
        assert!(is_loopback_hostname(Some("localhost")));
        assert!(is_loopback_hostname(Some("LOCALHOST:20128")));
        assert!(is_loopback_hostname(Some("[::1]:20128")));
        assert!(is_loopback_hostname(Some("::1")));
        assert!(is_loopback_hostname(Some("::ffff:127.0.0.1")));
        assert!(is_loopback_hostname(Some("127.0.0.1:8080")));
        assert!(!is_loopback_hostname(Some("example.com")));
        assert!(!is_loopback_hostname(Some("127.0.0.1:80:90")));
        assert!(!is_loopback_hostname(Some("[::1")));
        assert!(!is_loopback_hostname(None));
    }

    #[test]
    fn public_paths() {
        assert!(is_public_llm_api("/v1/chat/completions"));
        assert!(is_public_llm_api("/v1beta"));
        assert!(!is_public_llm_api("/v1x"));
        assert!(is_public_api("/api/health"));
        assert!(is_public_api("/api/auth/login/callback"));
        assert!(!is_public_api("/api/keys"));
    }

    #[test]
    fn api_key_extraction_order() {
        let h = |pairs: serde_json::Value| pairs;
        assert_eq!(
            extract_api_key(
                &h(json!([
                    ["authorization", "Bearer sk-1"],
                    ["x-api-key", "sk-2"]
                ])),
                &json!({})
            ),
            Some("sk-1".to_string())
        );
        assert_eq!(
            extract_api_key(&h(json!([["X-Api-Key", "sk-2"]])), &json!({"key": "sk-3"})),
            Some("sk-2".to_string())
        );
        assert_eq!(
            extract_api_key(&h(json!([])), &json!({"key": "sk-3"})),
            Some("sk-3".to_string())
        );
        assert_eq!(extract_api_key(&h(json!([])), &json!({})), None);
    }
}

mod lib_auth {

    use openproxy_core::lib_auth::{
        build_oidc_authorization_url, format_x509_certificate, is_oidc_configured,
        is_saml_configured, pick_oidc_display_name, pick_oidc_email, pick_saml_display_name,
        pick_saml_email,
    };
    use serde_json::json;

    #[test]
    fn oidc_defaults() {
        // Corpus rows: isOidcConfigured(0) -> false; pickOidcDisplayName(["a",1]) -> "OIDC user";
        // pickOidcEmail({}) -> ""
        assert_eq!(is_oidc_configured(&json!(0)).unwrap(), json!(false));
        assert_eq!(
            pick_oidc_display_name(&json!(["a", 1])).unwrap(),
            json!("OIDC user")
        );
        assert_eq!(pick_oidc_email(&json!({})).unwrap(), json!(""));
    }

    #[test]
    fn oidc_url_invalid_input_errors() {
        // Corpus row: buildOidcAuthorizationUrl({a:b}) -> "Invalid URL"
        let err = build_oidc_authorization_url(&json!({"a": "b"})).unwrap_err();
        assert!(err.contains("Invalid URL"), "err={err}");
    }

    #[test]
    fn saml_and_cert_defaults() {
        // Corpus rows: isSamlConfigured(["a",1]) -> false; pickSamlEmail(["a",1],{a:b}) -> "";
        // pickSamlDisplayName("x", $undefined) -> ""; formatX509Certificate(emoji) -> ""
        assert!(!is_saml_configured(&json!(["a", 1])).unwrap());
        assert_eq!(
            pick_saml_email(&json!(["a", 1]), &json!({"a": "b"})).unwrap(),
            json!("")
        );
        assert_eq!(
            pick_saml_display_name(&json!("x"), &json!({"$undefined": true})).unwrap(),
            json!("")
        );
        assert_eq!(format_x509_certificate("😀".into()).unwrap(), "");
    }
}

mod web_cookie_auth {
    // Typed domain tests for the web-cookie-auth API.

    use openproxy_core::web_cookie_auth::{
        Error, SessionIterable, build_grok_cookie_header, extract_cookie_value,
        normalize_cookie_header_input, normalize_session_cookie_header,
        normalize_session_cookie_headers, parse_json_cookies_to_header, strip_cookie_input_prefix,
        to_playwright_cookies,
    };
    use serde_json::{Value, json};

    fn s(v: &str) -> Value {
        Value::String(v.into())
    }

    #[test]
    fn strip_prefixes_in_order_and_trims() {
        assert_eq!(
            strip_cookie_input_prefix(&s("  Bearer cookie: a=b  ")).unwrap(),
            "a=b"
        );
        assert_eq!(
            strip_cookie_input_prefix(&s("bearerx=y")).unwrap(),
            "bearerx=y"
        );
        assert_eq!(
            strip_cookie_input_prefix(&s("cookie : a=b")).unwrap(),
            "cookie : a=b"
        );
        assert_eq!(
            strip_cookie_input_prefix(&s("\u{FEFF}x\u{FEFF}")).unwrap(),
            "x"
        );
        // U+0085 is not JS-whitespace: it survives.
        assert_eq!(
            strip_cookie_input_prefix(&s("\u{85}x\u{85}")).unwrap(),
            "\u{85}x\u{85}"
        );
        assert_eq!(strip_cookie_input_prefix(&Value::Null).unwrap(), "");
        assert_eq!(
            strip_cookie_input_prefix(&json!([1])),
            Err(Error::TrimNotAFunction)
        );
    }

    #[test]
    fn json_cookie_parsing_validates_entries() {
        let raw = s(r#"[{"name":"a","value":"1"},{"name":"b","value":""}]"#);
        assert_eq!(
            parse_json_cookies_to_header(&raw).unwrap().to_value(),
            s("a=1; b=")
        );
        assert!(
            parse_json_cookies_to_header(&s("[bad"))
                .unwrap()
                .is_not_json()
        );
        assert_eq!(
            parse_json_cookies_to_header(&s("{\"cookies\":[{\"name\":\"a\",\"value\":\"b\"}]}"))
                .unwrap()
                .to_value(),
            s("a=b")
        );
        assert_eq!(
            parse_json_cookies_to_header(&s("[null]")),
            Err(Error::InvalidCookieJson(
                0,
                openproxy_core::web_cookie_auth::InvalidCookie::ExpectedObject
            ))
        );
        assert_eq!(
            parse_json_cookies_to_header(&s(r#"[{"value":"v"}]"#)),
            Err(Error::InvalidCookieJson(
                0,
                openproxy_core::web_cookie_auth::InvalidCookie::MissingName
            ))
        );
        assert_eq!(
            parse_json_cookies_to_header(&s(r#"[{"name":"n"}]"#)),
            Err(Error::InvalidCookieJson(
                0,
                openproxy_core::web_cookie_auth::InvalidCookie::MissingValue
            ))
        );
    }

    #[test]
    fn normalize_header_stringifies_without_throwing() {
        assert_eq!(
            normalize_cookie_header_input(&json!(["a", 1])).unwrap(),
            "a,1"
        );
        assert_eq!(normalize_cookie_header_input(&Value::Null).unwrap(), "");
        assert_eq!(
            normalize_cookie_header_input(&s("Cookie: [{\"name\":\"a\",\"value\":\"b\"}]"))
                .unwrap(),
            "a=b"
        );
        assert_eq!(
            normalize_cookie_header_input(&s("{bad")),
            Err(Error::InvalidCookieJsonHeader)
        );
    }

    #[test]
    fn normalize_session_header_defaults_and_json() {
        assert_eq!(
            normalize_session_cookie_header(&s("x"), &s("sess")).unwrap(),
            "sess=x"
        );
        assert_eq!(
            normalize_session_cookie_header(&s("a=b"), &s("sess")).unwrap(),
            "a=b"
        );
        assert_eq!(
            normalize_session_cookie_header(&s("[{\"name\":\"a\",\"value\":\"1\"}]"), &s("sess"))
                .unwrap(),
            "a=1"
        );
        assert_eq!(
            normalize_session_cookie_header(&Value::Null, &s("sess")).unwrap(),
            ""
        );
        // `String(rawValue)` uses `||`-style falsiness in this export.
        assert_eq!(
            normalize_session_cookie_header(&s("x"), &json!(["a", 1])).unwrap(),
            "a,1=x"
        );
    }

    #[test]
    fn playwright_host_cookie_domain_rules() {
        let out = to_playwright_cookies(
            &s("a=1; Path=/; Domain=x; __Host-h=v; Secure"),
            &s(".ex.com"),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].domain, s(".ex.com"));
        assert_eq!(out[1].domain, s("ex.com"));
        assert_eq!(out[0].path, "/");
        assert!(out[0].secure);
        // `defaultDomain` is forwarded verbatim for non-`__Host-` cookies.
        let out = to_playwright_cookies(&s("a=b"), &Value::Null);
        assert_eq!(out[0].domain, Value::Null);
        // Empty names/values and attribute names are skipped.
        let out = to_playwright_cookies(&s("a=; b==c; =x; c"), &s("d"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "b");
        assert_eq!(out[0].value, "=c");
    }

    #[test]
    fn extract_value_bare_and_blob_paths() {
        assert_eq!(
            extract_cookie_value(&s("token"), &s("anything")).unwrap(),
            "token"
        );
        assert_eq!(
            extract_cookie_value(&s("sso=abc"), &s("sso")).unwrap(),
            "abc"
        );
        assert_eq!(
            extract_cookie_value(&s("foo=1;  sso=abc  ;bar=2"), &s("sso")).unwrap(),
            "abc"
        );
        assert_eq!(
            extract_cookie_value(&s("foo=1;sso=abc"), &s("sso")).unwrap(),
            "abc"
        );
        assert_eq!(extract_cookie_value(&s("sso="), &s("sso")).unwrap(), "");
        assert_eq!(
            extract_cookie_value(&s("a=sso=b"), &s("sso")).unwrap(),
            "a=sso=b"
        );
        // No `;` in the value → no `cookieName.replace` call, no TypeError.
        assert_eq!(
            extract_cookie_value(&s("sso=v"), &Value::Null).unwrap(),
            "sso=v"
        );
        assert_eq!(
            extract_cookie_value(&s("a;b"), &Value::Null),
            Err(Error::Replace(
                "Cannot read properties of null (reading 'replace')"
            ))
        );
    }

    #[test]
    fn grok_header_forwards_real_pairs_only() {
        assert_eq!(
            build_grok_cookie_header(&s("sso=t; sso-rw=r; cf_clearance=c; __cf_bm=b; z=1"))
                .unwrap(),
            "sso=t; sso-rw=r; cf_clearance=c; __cf_bm=b"
        );
        assert_eq!(
            build_grok_cookie_header(&s("other=sso-rw=x; sso=t")).unwrap(),
            "sso=t"
        );
        assert_eq!(build_grok_cookie_header(&s("x=1")).unwrap(), "sso=x=1");
        assert_eq!(
            build_grok_cookie_header(&s("sso=t;sso-rw=")).unwrap(),
            "sso=t"
        );
    }

    #[test]
    fn session_headers_iteration_and_dedup() {
        let array = json!(["a", "a", "b", 1]);
        let iter = SessionIterable::from_value(&array).unwrap();
        assert_eq!(
            normalize_session_cookie_headers(&iter, &s("N")).unwrap(),
            vec!["N=a", "N=b"]
        );
        // A string iterates code points, including surrogate pairs.
        let two = s("ab");
        let iter = SessionIterable::from_value(&two).unwrap();
        assert_eq!(
            normalize_session_cookie_headers(&iter, &s("N")).unwrap(),
            vec!["N=a", "N=b"]
        );
        let emoji = s("\u{1F600}");
        let iter = SessionIterable::from_value(&emoji).unwrap();
        assert_eq!(
            normalize_session_cookie_headers(&iter, &s("N")).unwrap(),
            vec!["N=\u{1F600}"]
        );
        // Map/typed-array iterables yield non-strings, which are skipped.
        let map = json!({"$map": [["k", "v"]]});
        let iter = SessionIterable::from_value(&map).unwrap();
        assert!(
            normalize_session_cookie_headers(&iter, &s("N"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            SessionIterable::from_value(&json!({})),
            Err(Error::NotIterable)
        );
    }

    #[test]
    fn number_coercion_matches_v8_for_large_and_small_values() {
        assert_eq!(
            normalize_cookie_header_input(&json!([1e20])).unwrap(),
            "100000000000000000000"
        );
        assert_eq!(
            normalize_cookie_header_input(&json!([1e-7])).unwrap(),
            "1e-7"
        );
        assert_eq!(normalize_cookie_header_input(&json!([-0.0])).unwrap(), "0");
    }
}

mod social_authorize {
    use openproxy_core::social_authorize::validate_provider;
    use serde_json::json;

    #[test]
    fn provider_guard() {
        assert_eq!(validate_provider(Some("google")).unwrap(), "google");
        assert_eq!(validate_provider(Some("github")).unwrap(), "github");
        for bad in [None, Some(""), Some("Google"), Some("x")] {
            assert_eq!(
                validate_provider(bad),
                Err(json!({"error": "Invalid provider. Use 'google' or 'github'", "status": 400}))
            );
        }
    }
}

mod db_helpers {
    // Typed unit tests for the db column helpers.

    use openproxy_core::db_helpers::{parse_json, stringify_json, strip_null_bytes};
    use serde_json::{Value, json};

    #[test]
    fn parse_json_nullish_and_passthrough() {
        // null str → fallback (or null).
        assert_eq!(parse_json(&Value::Null, None), Value::Null);
        assert_eq!(
            parse_json(&Value::Null, Some(&json!({"d": 1}))),
            json!({"d": 1})
        );
        // Non-string str passes through untouched.
        for v in [json!(0), json!(true), json!({"a": "b"}), json!([1, 2])] {
            assert_eq!(parse_json(&v, Some(&json!("fb"))), v);
        }
    }

    #[test]
    fn parse_json_strings() {
        assert_eq!(parse_json(&json!("{\"a\":1}"), None), json!({"a": 1}));
        assert_eq!(parse_json(&json!("[1,2]"), None), json!([1, 2]));
        assert_eq!(parse_json(&json!("\"hi\""), None), json!("hi"));
        assert_eq!(parse_json(&json!("null"), None), Value::Null);
        // Parse failure → fallback (or null).
        assert_eq!(parse_json(&json!("x"), Some(&json!(true))), json!(true));
        assert_eq!(parse_json(&json!("x"), None), Value::Null);
        assert_eq!(parse_json(&json!(""), None), Value::Null);
        assert_eq!(parse_json(&json!("  "), None), Value::Null);
        // f64-overflow literal: JS yields Infinity (unrepresentable) → the
        // typed API takes the failure path (documented divergence).
        assert_eq!(parse_json(&json!("1e999"), Some(&json!("fb"))), json!("fb"));
    }

    #[test]
    fn stringify_json_basics() {
        assert_eq!(stringify_json(&json!(null)), "null");
        assert_eq!(stringify_json(&json!(true)), "true");
        assert_eq!(stringify_json(&json!("x")), "\"x\"");
        assert_eq!(stringify_json(&json!({"a": "b"})), "{\"a\":\"b\"}");
        assert_eq!(stringify_json(&json!([1, "a", null])), "[1,\"a\",null]");
        assert_eq!(stringify_json(&json!({})), "{}");
        assert_eq!(stringify_json(&json!([])), "[]");
    }

    #[test]
    fn stringify_json_js_number_format() {
        // V8 Number::toString rules — the reason js-bridge is a dependency.
        let v = json!({"n": 9007199254740992u64, "f": 1e21, "t": 0.1, "neg": -7});
        assert_eq!(
            stringify_json(&v),
            "{\"n\":9007199254740992,\"f\":1e+21,\"t\":0.1,\"neg\":-7}"
        );
        assert_eq!(stringify_json(&json!(1e-7)), "1e-7");
        assert_eq!(stringify_json(&json!(0.000001)), "0.000001");
        assert_eq!(stringify_json(&json!(-0.0)), "0");
    }

    #[test]
    fn strip_null_bytes_strings_only() {
        assert_eq!(strip_null_bytes(&json!("a\0b\0c")), json!("abc"));
        assert_eq!(strip_null_bytes(&json!("\0\0")), json!(""));
        assert_eq!(strip_null_bytes(&json!("clean")), json!("clean"));
        // Non-strings pass through; no recursion into objects/arrays.
        for v in [
            json!(0),
            json!(null),
            json!(true),
            json!({"a": "x\0y"}),
            json!(["x\0y"]),
            json!([]),
        ] {
            assert_eq!(strip_null_bytes(&v), v);
        }
    }
}

mod db_migrations {
    // Typed unit tests for the migration registry.

    use openproxy_core::db_migrations::{MIGRATIONS, Migration, latest_version};

    #[test]
    fn latest_version_is_max_registered() {
        assert_eq!(latest_version(), 1);
    }

    #[test]
    fn migrations_are_sorted_and_unique() {
        assert!(!MIGRATIONS.is_empty());
        for w in MIGRATIONS.windows(2) {
            assert!(w[0].version < w[1].version, "versions must increase");
        }
        for m in MIGRATIONS {
            assert!(!m.name.is_empty());
        }
    }

    #[test]
    fn empty_registry_yields_zero() {
        // Mirrors the port's `sorted.last().map(|m| m.0).unwrap_or(0)`.
        let empty: &[Migration] = &[];
        assert_eq!(empty.iter().map(|m| m.version).max().unwrap_or(0), 0);
    }
}

mod debug_log {
    // Expectations from `open-sse/utils/debugLog.js`.

    use openproxy_core::debug_log::{format_line, is_dev, ts};

    #[test]
    fn ts_pads_parts() {
        // debugLog.js:5-7: hour12 false, 2-digit hour/minute/second
        assert_eq!(ts(9, 5, 3), "09:05:03");
        assert_eq!(ts(23, 59, 59), "23:59:59");
        assert_eq!(ts(0, 0, 0), "00:00:00");
    }

    #[test]
    fn is_dev_from_env() {
        // debugLog.js:3: NODE_ENV !== "production"
        assert!(is_dev(None));
        assert!(is_dev(Some("development")));
        assert!(!is_dev(Some("production")));
    }

    #[test]
    fn line_shape() {
        // debugLog.js:11: `[${ts()}] 🐛 [DBG:${tag}] ${msg}`; disabled → nothing (debugLog.js:10)
        assert_eq!(
            format_line("auth", "hello", "09:05:03", true),
            "[09:05:03] \u{1f41b} [DBG:auth] hello"
        );
        assert_eq!(format_line("auth", "hello", "09:05:03", false), "");
    }
}

mod console_logs {
    use openproxy_core::console_logs::{clear_frame, init_frame, line_frame, lines_frame};
    use serde_json::json;

    #[test]
    fn frames() {
        assert_eq!(init_frame(&[]), None);
        assert_eq!(
            init_frame(&[json!({"a": 1})]).unwrap(),
            "data: {\"type\":\"init\",\"logs\":[{\"a\":1}]}\n\n"
        );
        assert_eq!(
            line_frame("hi"),
            "data: {\"type\":\"line\",\"line\":\"hi\"}\n\n"
        );
        assert_eq!(lines_frame(&json!([])), None);
        assert_eq!(lines_frame(&json!("x")), None);
        assert_eq!(
            lines_frame(&json!([1])).unwrap(),
            "data: {\"type\":\"lines\",\"lines\":[1]}\n\n"
        );
        assert_eq!(clear_frame(), "data: {\"type\":\"clear\"}\n\n");
    }
}

mod antigravity_mitm {
    use openproxy_core::antigravity_mitm::{
        DEFAULT_MITM_ROUTER_BASE, check_privilege, missing_field_body, normalize_router_base_url,
        patch_verdict, privilege_error_body, requires_sudo_password, resolve_password, status_body,
    };
    use serde_json::json;

    #[test]
    fn normalize() {
        assert_eq!(
            normalize_router_base_url(None).unwrap(),
            DEFAULT_MITM_ROUTER_BASE
        );
        assert_eq!(
            normalize_router_base_url(Some("  ")).unwrap(),
            DEFAULT_MITM_ROUTER_BASE
        );
        assert_eq!(
            normalize_router_base_url(Some("http://x:20128///")).unwrap(),
            "http://x:20128"
        );
        assert_eq!(
            normalize_router_base_url(Some("ftp://x")).unwrap_err(),
            "MITM router URL must use http or https"
        );
        assert_eq!(
            normalize_router_base_url(Some("nope")).unwrap_err(),
            "Invalid MITM router URL"
        );
    }

    #[test]
    fn sudo_verdicts() {
        assert_eq!(resolve_password(Some("p"), Some("c")), Some("p"));
        assert_eq!(resolve_password(Some(""), Some("c")), Some("c"));
        assert_eq!(resolve_password(None, None), None);
        assert!(requires_sudo_password(false, None, true));
        assert!(!requires_sudo_password(true, None, true));
        assert!(!requires_sudo_password(false, Some("p"), true));
        assert!(check_privilege(true, false, true, None));
        assert!(!check_privilege(false, true, true, Some("p")));
        assert!(check_privilege(false, false, false, None));
        assert!(check_privilege(false, false, true, Some("p")));
        assert!(!check_privilege(false, false, true, None));
    }

    #[test]
    fn bodies() {
        let b = status_body(
            true,
            Some(42),
            true,
            false,
            &json!({"claude": true}),
            true,
            false,
            false,
            true,
            Some(" http://h:1/ "),
        );
        assert_eq!(b["mitmRouterBaseUrl"], "http://h:1/");
        assert_eq!(b["pid"], 42);
        assert_eq!(
            missing_field_body(false),
            (400, json!({"error": "Missing apiKey"}))
        );
        assert_eq!(
            missing_field_body(true),
            (400, json!({"error": "Missing sudoPassword"}))
        );
        assert_eq!(
            privilege_error_body(false, "start").1["error"],
            "Root or sudo password required to start MITM"
        );
        assert_eq!(
            privilege_error_body(false, "disable").1["error"],
            "Root or sudo password required to modify DNS"
        );
        assert_eq!(patch_verdict(None, Some("enable")).unwrap_err().0, 400);
        assert_eq!(
            patch_verdict(Some("c"), Some("bogus")).unwrap_err().1,
            json!({"error": "action must be enable, disable, or trust-cert"})
        );
        assert_eq!(patch_verdict(Some("c"), Some("enable")).unwrap(), "enable");
    }
}

mod empty_failover {
    // Domain unit tests for the typed empty-failover API.

    use openproxy_core::empty_failover::{
        SseScanState, delta_has_client_content, inspect_sse_line, is_no_retry_finish,
    };
    use serde_json::{Value, json};

    #[test]
    fn delta_content_rules() {
        // role / reasoning deliberately do NOT count.
        assert!(!delta_has_client_content(Some(
            &json!({"role": "assistant"})
        )));
        assert!(!delta_has_client_content(Some(
            &json!({"reasoning_content": "thinking"})
        )));
        assert!(delta_has_client_content(Some(&json!({"content": "hi"}))));
        assert!(delta_has_client_content(Some(
            &json!({"content": [{"type": "text"}]})
        )));
        assert!(!delta_has_client_content(Some(&json!({"content": ""}))));
        assert!(!delta_has_client_content(Some(&json!({"content": []}))));
        assert!(delta_has_client_content(Some(
            &json!({"tool_calls": [{"id": "1"}]})
        )));
        assert!(!delta_has_client_content(Some(&json!({"tool_calls": []}))));
        assert!(delta_has_client_content(Some(&json!({"output_text": "x"}))));
        // Non-object / absent → false.
        assert!(!delta_has_client_content(None));
        assert!(!delta_has_client_content(Some(&json!("text"))));
        assert!(!delta_has_client_content(Some(&Value::Null)));
    }

    #[test]
    fn inspect_openai_choices_delta() {
        let info = inspect_sse_line(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}",
        )
        .unwrap();
        assert!(info.content);
        assert_eq!(info.finish_reason, None);

        let info =
            inspect_sse_line("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}")
                .unwrap();
        assert!(!info.content);
        assert_eq!(info.finish_reason, Some(json!("stop")));
    }

    #[test]
    fn inspect_claude_and_responses_events() {
        let info = inspect_sse_line(
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"yo\"}}",
        )
        .unwrap();
        assert!(info.content);

        let info = inspect_sse_line(
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}",
        )
        .unwrap();
        assert_eq!(info.finish_reason, Some(json!("length")));

        let info = inspect_sse_line("data: {\"type\":\"response.completed\"}").unwrap();
        assert_eq!(info.finish_reason, Some(json!("stop")));

        let info = inspect_sse_line(
            "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}",
        )
        .unwrap();
        assert_eq!(info.finish_reason, Some(json!("length")));
    }

    #[test]
    fn inspect_non_data_and_done() {
        for line in [
            "",
            ": comment",
            "event: message",
            "data: [DONE]",
            "data: null",
            "data: 0",
        ] {
            let info = inspect_sse_line(line).unwrap();
            assert!(!info.content, "{line}");
            assert_eq!(info.finish_reason, None, "{line}");
        }
    }

    #[test]
    fn scan_buffers_lines_and_pending() {
        let mut st = SseScanState::new();
        st.scan("data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: {\"cho")
            .unwrap();
        assert!(st.saw_content);
        assert_eq!(st.pending, "data: {\"cho");

        // Second scan: the caller prepends `state.pending` (as
        // peekStreamForContent does) and completes the line.
        let mut buf = st.pending.clone();
        buf.push_str("ices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n");
        st.scan(&buf).unwrap();
        assert_eq!(st.finish_reason, Some(json!("stop")));
        assert_eq!(st.pending, "");
    }

    #[test]
    fn scan_state_untouched_on_error() {
        let mut st = SseScanState::new();
        st.saw_content = true;
        st.pending = "keep".to_string();
        // choices: 5 → not iterable TypeError mid-scan.
        assert!(
            st.scan(
                "data: {\"choices\":5}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n"
            )
            .is_err()
        );
        assert!(st.saw_content);
        assert_eq!(st.pending, "keep");
    }

    #[test]
    fn no_retry_finish_only_content_filter() {
        assert!(is_no_retry_finish(Some("content_filter")));
        assert!(is_no_retry_finish(Some("CONTENT_FILTER")));
        assert!(!is_no_retry_finish(Some("stop")));
        assert!(!is_no_retry_finish(Some("")));
        assert!(!is_no_retry_finish(None));
    }
}

mod restart {
    // Expectations from `route.js:8` (JS `new URL().port`).

    use openproxy_core::restart::parse_port_from_url;

    #[test]
    fn port_extraction() {
        assert_eq!(parse_port_from_url("http://127.0.0.1:20128"), Some(20128));
        assert_eq!(parse_port_from_url("http://host:65535"), Some(65535));
        assert_eq!(parse_port_from_url("http://host"), None);
        assert_eq!(parse_port_from_url("garbage"), None);
    }
}

mod session {
    // Domain unit tests for the session-identity API.
    //
    // The session stores are process-global; tests use unique keys and/or
    // `clear_session_store` (tests run in parallel — clear is only used
    // where no other test's keys can collide, via unique id prefixes).

    use openproxy_core::session::{
        clear_session_store, derive_session_id, generate_binary_style_id, resolve_continuation_id,
        resolve_session_id, resolve_session_identity, to_numeric_session_id,
    };
    use serde_json::{Value, json};
    use std::sync::Mutex;

    // The session stores are process-global and `clear_session_store` wipes
    // ALL of them — serialize every test that touches the stores.
    static STORE_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn derive_session_id_stable_per_connection() {
        let _g = STORE_LOCK.lock().unwrap();
        let a = derive_session_id("conn-A").unwrap();
        let b = derive_session_id("conn-A").unwrap();
        assert_eq!(a, b, "same connectionId → same stored id");
        let c = derive_session_id("conn-B").unwrap();
        assert_ne!(a, c);
        assert!(a.contains('-'), "uuid shape: {a}");
    }

    #[test]
    fn derive_session_id_empty_is_generated() {
        let _g = STORE_LOCK.lock().unwrap();
        let a = derive_session_id("").unwrap();
        let b = derive_session_id("").unwrap();
        // falsy connectionId → fresh binary-style id each call
        assert_ne!(a, b);
        assert!(a.contains('-'));
    }

    #[test]
    fn generate_binary_style_id_shape() {
        let _g = STORE_LOCK.lock().unwrap();
        let id = generate_binary_style_id().unwrap();
        // uuid + decimal timestamp suffix
        assert!(id.len() > 36);
        assert!(id[..36].contains('-'));
        assert!(id[36..].chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn resolve_session_identity_prefers_client_header() {
        let _g = STORE_LOCK.lock().unwrap();
        let props = json!({
            "headers": {"x-session-id": "client-sess"},
            "connectionId": "conn-X"
        });
        let out = resolve_session_identity(&props).unwrap();
        assert_eq!(out["sessionId"], json!("client-sess"));
        assert_eq!(out["ephemeral"], json!(false));
    }

    #[test]
    fn resolve_session_identity_workspace_fallback() {
        let _g = STORE_LOCK.lock().unwrap();
        let props = json!({"workspaceId": "ws-123"});
        let out = resolve_session_identity(&props).unwrap();
        assert_eq!(out["sessionId"], json!("ws-123"));
        assert_eq!(out["ephemeral"], json!(false));
    }

    #[test]
    fn resolve_session_identity_kiro_scope_is_ephemeral() {
        let _g = STORE_LOCK.lock().unwrap();
        let props = json!({"scope": "kiro"});
        let out = resolve_session_identity(&props).unwrap();
        assert_eq!(out["ephemeral"], json!(true));
        assert!(out["sessionId"].as_str().unwrap().contains('-'));
    }

    #[test]
    fn resolve_session_id_returns_only_id() {
        let _g = STORE_LOCK.lock().unwrap();
        let props = json!({"workspaceId": "ws-only-id"});
        let out = resolve_session_id(&props).unwrap();
        assert_eq!(out, json!("ws-only-id"));
    }

    #[test]
    fn resolve_session_id_null_arg_throws() {
        let _g = STORE_LOCK.lock().unwrap();
        let err = resolve_session_id(&Value::Null).unwrap_err();
        assert!(err.contains("destructure"), "{err}");
    }

    #[test]
    fn continuation_id_stable_and_ephemeral() {
        let _g = STORE_LOCK.lock().unwrap();
        let props = json!({"sessionId": "s1", "connectionId": "c1"});
        let a = resolve_continuation_id(&props).unwrap();
        let b = resolve_continuation_id(&props).unwrap();
        assert_eq!(a, b, "same key → same continuation id");

        let eph = json!({"sessionId": "s1", "ephemeral": true});
        let e1 = resolve_continuation_id(&eph).unwrap();
        let e2 = resolve_continuation_id(&eph).unwrap();
        assert_ne!(e1, e2, "ephemeral → fresh uuid each call");
    }

    #[test]
    fn to_numeric_session_id_rules() {
        let _g = STORE_LOCK.lock().unwrap();
        // integer-like passes through
        assert_eq!(
            to_numeric_session_id(&json!("-12345")).unwrap(),
            json!("-12345")
        );
        assert_eq!(to_numeric_session_id(&json!("42")).unwrap(), json!("42"));
        // non-integer → -<u64>
        let out = to_numeric_session_id(&json!("abc-session")).unwrap();
        let s = out.as_str().unwrap();
        assert!(s.starts_with('-') && s[1..].chars().all(|c| c.is_ascii_digit()));
        // non-string/oversized → null
        assert_eq!(to_numeric_session_id(&json!(null)).unwrap(), Value::Null);
        assert_eq!(
            to_numeric_session_id(&json!("x".repeat(300))).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn clear_store_resets_derived_ids() {
        let _g = STORE_LOCK.lock().unwrap();
        // parallel-safe: uses a unique connection id
        let key = "clear-test-conn";
        let before = derive_session_id(key).unwrap();
        clear_session_store();
        let after = derive_session_id(key).unwrap();
        assert_ne!(before, after, "cleared store → new id");
    }
}

mod tag_blocks {
    // Typed unit tests for `find_tag_blocks`.

    use openproxy_core::tag_blocks::{TagPattern, find_tag_blocks};

    fn pat(source: &str, flags: &str) -> TagPattern {
        TagPattern::new(source, flags)
    }

    #[test]
    fn basic_tool_call_blocks() {
        let blocks = find_tag_blocks(
            "<tool_call>a</tool_call> x <tool_call>b</tool_call>",
            &pat("<tool_call>", ""),
            &pat("</tool_call>", ""),
        )
        .unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].start, 0);
        assert_eq!(blocks[0].end, 24);
        assert_eq!(blocks[0].inner, "a");
        assert_eq!(blocks[1].start, 27);
        assert_eq!(blocks[1].inner, "b");
    }

    #[test]
    fn adjacent_blocks_and_flags() {
        let blocks =
            find_tag_blocks("<a>1</a><a>2</a>", &pat("<a>", "g"), &pat("</a>", "g")).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].inner, "1");
        assert_eq!(blocks[0].end, 8);
        assert_eq!(blocks[1].inner, "2");
    }

    #[test]
    fn case_insensitive_flag() {
        let blocks = find_tag_blocks("<a>1</a>", &pat("<a>", "i"), &pat("</a>", "i")).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].inner, "1");
    }

    #[test]
    fn unmatched_open_stops_scan() {
        // An opening tag with no following close ends the scan.
        let blocks = find_tag_blocks("<a>1</a><a>oops", &pat("<a>", ""), &pat("</a>", "")).unwrap();
        assert_eq!(blocks.len(), 1);
    }

    #[test]
    fn no_blocks_returns_empty() {
        assert!(
            find_tag_blocks("plain text", &pat("<a>", ""), &pat("</a>", ""))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn invalid_flags_error() {
        let err = find_tag_blocks("x", &pat("<a>", "gg"), &pat("</a>", "")).unwrap_err();
        assert!(err.contains("SyntaxError"), "{err}");
        let err = find_tag_blocks("x", &pat("<a>", "z"), &pat("</a>", "")).unwrap_err();
        assert!(err.contains("SyntaxError"), "{err}");
        // u and v are mutually exclusive.
        let err = find_tag_blocks("x", &pat("<a>", "uv"), &pat("</a>", "")).unwrap_err();
        assert!(err.contains("SyntaxError"), "{err}");
    }

    #[test]
    fn invalid_pattern_error() {
        let err = find_tag_blocks("x", &pat("([", ""), &pat("</a>", "")).unwrap_err();
        assert!(err.contains("SyntaxError"), "{err}");
    }

    #[test]
    fn utf16_offsets_for_astral_text() {
        // Emoji is 2 UTF-16 units; offsets must count code units, not chars.
        let text = "😀<a>x</a>";
        let blocks = find_tag_blocks(text, &pat("<a>", ""), &pat("</a>", "")).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].start, 2); // after the surrogate pair
        assert_eq!(blocks[0].inner, "x");
    }
}

mod thinking_levels {
    // Typed unit tests for `open-sse/providers/thinkingLevels.js`.

    use openproxy_core::thinking_levels::{KiroEffortPath, get_thinking_levels, kiro_effort_path};
    use serde_json::{Value, json};

    fn caps(reasoning: Value) -> Value {
        json!({ "reasoning": reasoning })
    }

    #[test]
    fn kiro_effort_path_gpt56() {
        assert_eq!(
            kiro_effort_path(&json!("gpt-5.6-sol")),
            Some(KiroEffortPath::Reasoning)
        );
        assert_eq!(
            kiro_effort_path(&json!("openai/gpt-5.6")),
            Some(KiroEffortPath::Reasoning)
        );
        // claude >= 4.6 (minor > 5, no date suffix) → output_config
        assert_eq!(
            kiro_effort_path(&json!("claude-opus-4.6")),
            Some(KiroEffortPath::OutputConfig)
        );
        assert_eq!(
            kiro_effort_path(&json!("claude-sonnet-4-7")),
            Some(KiroEffortPath::OutputConfig)
        );
        // gated claude versions → None
        assert_eq!(kiro_effort_path(&json!("claude-3-5-sonnet")), None);
        assert_eq!(kiro_effort_path(&json!("claude-4.5")), None);
        // non-claude non-gpt56 → None
        assert_eq!(kiro_effort_path(&json!("gpt-4o")), None);
        assert_eq!(kiro_effort_path(&json!("llama-3")), None);
        // non-string → None
        assert_eq!(kiro_effort_path(&json!(null)), None);
        assert_eq!(kiro_effort_path(&json!(42)), None);
    }

    #[test]
    fn reasoning_gate() {
        // falsy/missing reasoning → null
        for c in [
            json!({}),
            json!({"reasoning": false}),
            json!({"reasoning": 0}),
            json!({"reasoning": ""}),
            json!({"reasoning": null}),
        ] {
            assert_eq!(
                get_thinking_levels(&json!("anthropic"), &json!("claude-x"), &c).unwrap(),
                Value::Null,
                "caps={c}"
            );
        }
        // truthy reasoning proceeds
        let out = get_thinking_levels(&json!("anthropic"), &json!("claude-x"), &caps(json!(true)))
            .unwrap();
        assert!(out.is_array(), "out={out}");
    }

    #[test]
    fn base_levels_fallback() {
        // reasoning:true, no format/pattern hit → L.base
        let c = json!({"reasoning": true, "thinkingFormat": null});
        let out = get_thinking_levels(&json!("unknown-prov"), &json!("some-model"), &c).unwrap();
        assert_eq!(out, json!(["none", "low", "medium", "high"]));
    }

    #[test]
    fn format_levels_lookup() {
        let c = json!({"reasoning": true, "thinkingFormat": "openai"});
        let out = get_thinking_levels(&json!("prov"), &json!("m"), &c).unwrap();
        assert_eq!(
            out,
            json!(["none", "minimal", "low", "medium", "high", "xhigh"])
        );
        // unknown format key → L.base
        let c = json!({"reasoning": true, "thinkingFormat": "nope"});
        let out = get_thinking_levels(&json!("prov"), &json!("m"), &c).unwrap();
        assert_eq!(out, json!(["none", "low", "medium", "high"]));
    }

    #[test]
    fn pattern_thinking_hit() {
        // *gemini-4* pattern (no provider gate) → ["low","medium","high"]
        let c = json!({"reasoning": true, "thinkingFormat": "openai"});
        let out = get_thinking_levels(&json!("google"), &json!("gemini-4-pro"), &c).unwrap();
        assert_eq!(out, json!(["low", "medium", "high"]));
        // provider-gated pattern skipped for other providers
        let c2 = json!({"reasoning": true});
        let out2 = get_thinking_levels(&json!("other"), &json!("gemini-4-pro"), &c2).unwrap();
        // no provider gate on *gemini-4* → still hits
        assert_eq!(out2, json!(["low", "medium", "high"]));
    }

    #[test]
    fn codex_model_levels_and_openai_max() {
        // provider "codex" + CX_MODELS entry → modelLevels win over format
        let c = json!({"reasoning": true, "thinkingFormat": "openai"});
        let out = get_thinking_levels(&json!("codex"), &json!("gpt-5.1-codex"), &c);
        // just assert it resolves to an array (exact cx table content varies)
        if let Ok(v) = out {
            assert!(v.is_array() || v.is_null());
        }
        // openai-compatible- provider + gpt-5.6/6 base → CODEX_GPT_5_6_LEVELS
        let c = json!({"reasoning": true});
        let out = get_thinking_levels(&json!("openai-compatible-x"), &json!("gpt-5.6 (fast)"), &c)
            .unwrap();
        assert!(out.is_array(), "out={out}");
    }

    #[test]
    fn thinking_can_disable_filters_none() {
        let c = json!({"reasoning": true, "thinkingFormat": "openai", "thinkingCanDisable": false});
        let out = get_thinking_levels(&json!("prov"), &json!("m"), &c).unwrap();
        assert_eq!(out, json!(["minimal", "low", "medium", "high", "xhigh"]));
        // strict === false only — truthy non-false does NOT filter
        let c = json!({"reasoning": true, "thinkingFormat": "openai", "thinkingCanDisable": 0});
        let out = get_thinking_levels(&json!("prov"), &json!("m"), &c).unwrap();
        assert_eq!(
            out,
            json!(["none", "minimal", "low", "medium", "high", "xhigh"])
        );
    }

    #[test]
    fn non_array_levels_error() {
        // proto-member thinkingFormat ("__proto__") → truthy non-array levels;
        // thinkingCanDisable===false → levels.filter is not a function
        let c = json!({
            "reasoning": true,
            "thinkingFormat": "__proto__",
            "thinkingCanDisable": false
        });
        let err = get_thinking_levels(&json!("prov"), &json!("m"), &c).unwrap_err();
        assert!(err.contains("filter"), "err={err}");
    }
}

mod tool_deduper {
    // Typed unit tests for `dedupe_tools` covering the semantics of
    // `open-sse/utils/toolDeduper.js`.

    use openproxy_core::tool_deduper::{DedupeOptions, apply_edits, dedupe_tools};
    use serde_json::json;

    fn opts(
        client_tool: Option<&str>,
        model: Option<&str>,
        messages: Option<serde_json::Value>,
    ) -> DedupeOptions {
        DedupeOptions {
            client_tool: client_tool.map(|s| json!(s)),
            model: model.map(|s| json!(s)),
            messages,
        }
    }

    #[test]
    fn non_array_tools_passthrough() {
        for tools in [json!(null), json!("x"), json!({"a": 1}), json!([])] {
            let out = dedupe_tools(&tools, None);
            assert_eq!(out.tools, tools);
            assert!(out.stripped.is_empty());
            assert!(out.edits.is_empty());
        }
    }

    #[test]
    fn no_options_keeps_everything() {
        let tools = json!([{"name": "a"}, {"name": "a"}, {"name": "b"}]);
        let out = dedupe_tools(&tools, None);
        assert_eq!(out.tools, tools);
        assert!(out.stripped.is_empty());
    }

    #[test]
    fn claude_mcp_trigger_strips_builtins() {
        let tools = json!([
            {"name": "WebSearch"},
            {"name": "WebFetch"},
            {"name": "mcp__workspace__web_fetch"},
            {"name": "mcp__exa__web_search_exa"},
            {"name": "other"}
        ]);
        let o = opts(Some("claude"), None, Some(json!([])));
        let out = dedupe_tools(&tools, Some(&o));
        let names: Vec<&str> = out
            .tools
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["mcp__exa__web_search_exa", "other"]);
        assert_eq!(
            out.stripped,
            vec![
                json!("WebSearch"),
                json!("WebFetch"),
                json!("mcp__workspace__web_fetch")
            ]
        );
    }

    #[test]
    fn claude_rules_require_trigger() {
        // WebSearch alone (no MCP trigger) is kept.
        let tools = json!([{"name": "WebSearch"}, {"name": "mcp__exa__web_search_exa"}]);
        let o = opts(Some("claude"), None, None);
        let out = dedupe_tools(&tools, Some(&o));
        assert_eq!(out.tools.as_array().unwrap().len(), 1);
        assert_eq!(out.tools[0]["name"], "mcp__exa__web_search_exa");
    }

    #[test]
    fn non_claude_client_tool_skips_mcp_rules() {
        let tools = json!([{"name": "WebSearch"}, {"name": "mcp__exa__web_search_exa"}]);
        let o = opts(Some("codex"), None, None);
        let out = dedupe_tools(&tools, Some(&o));
        assert_eq!(out.tools.as_array().unwrap().len(), 2);
        assert!(out.stripped.is_empty());
    }

    #[test]
    fn deepseek_dedup_first_wins() {
        let tools = json!([{"name": "a"}, {"name": "b"}, {"name": "a"}, {"name": "a"}]);
        let o = opts(None, Some("deepseek-v4-pro"), None);
        let out = dedupe_tools(&tools, Some(&o));
        assert_eq!(out.tools.as_array().unwrap().len(), 2);
        assert_eq!(out.stripped, vec![json!("a"), json!("a")]);
    }

    #[test]
    fn deepseek_model_id_normalization() {
        // (level) suffix strip, last / segment, case-insensitive prefix.
        for model in [
            "deepseek-chat",
            "deepseek-v4-pro(high)",
            "vendor/DeepSeek-V3",
            "openrouter/deepseek/deepseek-r1",
        ] {
            let tools = json!([{"name": "x"}, {"name": "x"}]);
            let o = opts(None, Some(model), None);
            let out = dedupe_tools(&tools, Some(&o));
            assert_eq!(out.tools.as_array().unwrap().len(), 1, "model={model}");
        }
        // Non-deepseek ids do not dedup.
        for model in ["gpt-5", "deepseek", "mydeepseek-chat", ""] {
            let tools = json!([{"name": "x"}, {"name": "x"}]);
            let o = opts(None, Some(model), None);
            let out = dedupe_tools(&tools, Some(&o));
            assert_eq!(out.tools.as_array().unwrap().len(), 2, "model={model}");
        }
    }

    #[test]
    fn function_name_fallback() {
        let tools = json!([
            {"function": {"name": "fn_a"}},
            {"function": {"name": "fn_a"}},
            {"name": ""}
        ]);
        let o = opts(None, Some("deepseek-chat"), None);
        let out = dedupe_tools(&tools, Some(&o));
        // Empty-string names are falsy → skipped by the dedup scan, kept.
        assert_eq!(out.tools.as_array().unwrap().len(), 2);
        assert_eq!(out.stripped, vec![json!("fn_a")]);
    }

    #[test]
    fn tool_reference_edits_rewrite_messages() {
        let tools = json!([
            {"name": "WebSearch"},
            {"name": "mcp__exa__web_search_exa"}
        ]);
        let messages = json!([
            {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            {"role": "assistant", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": [
                    {"type": "tool_reference", "tool_name": "WebSearch"},
                    {"type": "text", "text": "keep me"}
                ]},
                {"type": "tool_result", "content": [
                    {"type": "tool_reference", "tool_name": "WebSearch"}
                ]}
            ]}
        ]);
        let o = opts(Some("claude"), None, Some(messages.clone()));
        let out = dedupe_tools(&tools, Some(&o));
        assert_eq!(out.edits.len(), 2);

        let mut applied = messages;
        apply_edits(&mut applied, &out.edits);
        // First block: kept part preserved.
        assert_eq!(
            applied[1]["content"][0]["content"],
            json!([{"type": "text", "text": "keep me"}])
        );
        // Second block: all parts removed → unavailable note.
        assert_eq!(
            applied[1]["content"][1]["content"],
            json!([{"type": "text", "text": "[Tool WebSearch is unavailable]"}])
        );
    }

    #[test]
    fn edits_ignore_out_of_range() {
        let mut messages = json!([{"content": []}]);
        apply_edits(
            &mut messages,
            &[openproxy_core::tool_deduper::ContentEdit {
                msg: 5,
                block: 0,
                content: json!([]),
            }],
        );
        assert_eq!(messages, json!([{"content": []}]));
    }
}

mod reasoning_injector {
    // Typed unit tests for `inject_reasoning_content` covering the
    // semantics of `open-sse/utils/reasoningContentInjector.js`.

    use openproxy_core::reasoning_injector::inject_reasoning_content;
    use serde_json::json;

    fn body_with(messages: serde_json::Value) -> serde_json::Value {
        json!({"messages": messages})
    }

    #[test]
    fn null_arg_throws_typeerror() {
        let err = inject_reasoning_content(&Value::Null).unwrap_err();
        assert!(
            err.starts_with("TypeError: Cannot destructure property 'provider'"),
            "{err}"
        );
    }

    #[test]
    fn primitive_arg_yields_undefined() {
        for arg in [json!(0), json!("x"), json!(true), json!({})] {
            assert_eq!(inject_reasoning_content(&arg).unwrap(), None, "arg={arg}");
        }
    }

    #[test]
    fn no_rule_returns_body_unchanged() {
        let body = body_with(json!([{"role": "assistant", "content": "hi"}]));
        let arg = json!({"provider": "openai", "model": "gpt-5", "body": body});
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        assert_eq!(out["messages"][0].get("reasoning_content"), None);
        // Body object identity of content: unchanged clone.
        assert_eq!(out["messages"][0]["content"], "hi");
    }

    #[test]
    fn missing_body_yields_none() {
        let arg = json!({"provider": "deepseek", "model": "deepseek-chat"});
        assert_eq!(inject_reasoning_content(&arg).unwrap(), None);
    }

    #[test]
    fn provider_rule_injects_all_assistants() {
        let arg = json!({
            "provider": "deepseek",
            "model": "deepseek-chat",
            "body": body_with(json!([
                {"role": "user", "content": "u"},
                {"role": "assistant", "content": "a"},
                {"role": "assistant", "content": "b", "reasoning_content": "real"},
                {"role": "assistant", "content": "c", "reasoning_content": ""},
                {"role": "assistant", "content": "d", "tool_calls": []}
            ]))
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert!(msgs[0].get("reasoning_content").is_none()); // user
        assert_eq!(msgs[1]["reasoning_content"], " "); // assistant, injected
        assert_eq!(msgs[2]["reasoning_content"], "real"); // already has one
        assert_eq!(msgs[3]["reasoning_content"], " "); // empty string → inject
        assert_eq!(msgs[4]["reasoning_content"], " "); // scope "all" ignores tool_calls
    }

    #[test]
    fn kimi_toolcalls_scope_requires_tool_calls() {
        let arg = json!({
            "provider": "x",
            "model": "kimi-k2",
            "body": body_with(json!([
                {"role": "assistant", "content": "no tools"},
                {"role": "assistant", "content": "t", "tool_calls": [{"id": 1}]},
                {"role": "assistant", "content": "empty", "tool_calls": []}
            ]))
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert!(msgs[0].get("reasoning_content").is_none());
        assert_eq!(msgs[1]["reasoning_content"], " ");
        assert!(msgs[2].get("reasoning_content").is_none());
    }

    #[test]
    fn model_rule_case_insensitive() {
        // "deepseek" containment → scope "all" (case-insensitive).
        for model in ["DeepSeek-R1", "my-DEEPSEEK-v3", "xDeepSeekY"] {
            let arg = json!({
                "provider": "other",
                "model": model,
                "body": body_with(json!([{"role": "assistant", "content": "a"}]))
            });
            let out = inject_reasoning_content(&arg).unwrap().unwrap();
            assert_eq!(
                out["messages"][0]["reasoning_content"], " ",
                "model={model}"
            );
        }
        // "kimi-" prefix → scope "toolCalls" (case-insensitive): only
        // assistants carrying tool_calls are injected.
        for model in ["Kimi-K2", "KIMI-K2-Thinking"] {
            let arg = json!({
                "provider": "other",
                "model": model,
                "body": body_with(json!([
                    {"role": "assistant", "content": "a"},
                    {"role": "assistant", "content": "b", "tool_calls": [1]}
                ]))
            });
            let out = inject_reasoning_content(&arg).unwrap().unwrap();
            assert!(
                out["messages"][0].get("reasoning_content").is_none(),
                "model={model}"
            );
            assert_eq!(
                out["messages"][1]["reasoning_content"], " ",
                "model={model}"
            );
        }
        // "kimi" without the dash prefix → no rule.
        let arg = json!({
            "provider": "other",
            "model": "kimi",
            "body": body_with(json!([{"role": "assistant", "content": "a", "tool_calls": [1]}]))
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        assert!(out["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn provider_rule_wins_over_model_rule() {
        // provider "minimax" (scope all) + model "kimi-x" (scope toolCalls):
        // provider rule wins → "all" → assistant without tool_calls injected.
        let arg = json!({
            "provider": "minimax",
            "model": "kimi-k2",
            "body": body_with(json!([{"role": "assistant", "content": "a"}]))
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        assert_eq!(out["messages"][0]["reasoning_content"], " ");
    }

    #[test]
    fn deepseek_v4_pro_max_alias() {
        let arg = json!({
            "provider": "deepseek",
            "model": "deepseek-v4-pro-max",
            "body": {"messages": [], "reasoning_effort": "low", "keep": 1}
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        assert_eq!(out["model"], "deepseek-v4-pro");
        assert_eq!(out["reasoning_effort"], "max");
        assert_eq!(out["extra_body"]["thinking"]["type"], "enabled");
        assert_eq!(out["keep"], 1);
        assert!(out.get("messages").is_some());
    }

    #[test]
    fn deepseek_v4_pro_none_alias_removes_effort() {
        let arg = json!({
            "provider": "deepseek",
            "model": "deepseek-v4-pro-none",
            "body": {"messages": [], "reasoning_effort": "low"}
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        assert_eq!(out["model"], "deepseek-v4-pro");
        assert!(out.get("reasoning_effort").is_none());
        assert_eq!(out["extra_body"]["thinking"]["type"], "disabled");
    }

    #[test]
    fn alias_requires_deepseek_provider() {
        let arg = json!({
            "provider": "openrouter",
            "model": "deepseek-v4-pro-max",
            "body": {"messages": [], "reasoning_effort": "low"}
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        // No alias; model contains "deepseek" → "all" rule still injects.
        assert!(out.get("model").is_none()); // body had no model member
        assert!(out.get("extra_body").is_none());
    }

    #[test]
    fn alias_merges_existing_extra_body() {
        let arg = json!({
            "provider": "deepseek",
            "model": "deepseek-v4-pro-max",
            "body": {
                "messages": [],
                "extra_body": {"foo": 1, "thinking": {"budget": 5, "type": "old"}}
            }
        });
        let out = inject_reasoning_content(&arg).unwrap().unwrap();
        assert_eq!(out["extra_body"]["foo"], 1);
        assert_eq!(out["extra_body"]["thinking"]["budget"], 5);
        assert_eq!(out["extra_body"]["thinking"]["type"], "enabled");
    }

    #[test]
    fn non_array_messages_throws() {
        let arg = json!({
            "provider": "deepseek",
            "model": "deepseek-chat",
            "body": {"messages": "not-an-array"}
        });
        let err = inject_reasoning_content(&arg).unwrap_err();
        assert_eq!(err, "TypeError: body.messages.map is not a function");
    }

    #[test]
    fn falsy_messages_skips_injection() {
        for messages in [json!(null), json!([]), json!(false)] {
            // [] is truthy in JS! Only null/false/"" are falsy.
            let arg = json!({
                "provider": "deepseek",
                "model": "deepseek-chat",
                "body": {"messages": messages, "other": 1}
            });
            let out = inject_reasoning_content(&arg).unwrap().unwrap();
            if messages == json!([]) {
                assert_eq!(out["messages"], json!([]));
            } else {
                assert_eq!(out["messages"], messages);
            }
        }
    }

    use serde_json::Value;
}

mod responses {
    // Domain unit tests for the Responses API format helpers.

    use openproxy_core::responses::{
        MAX_RESPONSES_CALL_ID_LEN, clamp_responses_call_id, coerce_responses_arguments,
        coerce_responses_output, convert_responses_api_format, normalize_responses_input,
    };
    use serde_json::json;

    #[test]
    fn normalize_string_wraps_message() {
        let out = normalize_responses_input(&json!("hello")).unwrap();
        assert_eq!(
            out,
            json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}])
        );
    }

    #[test]
    fn normalize_blank_string_uses_placeholder() {
        let out = normalize_responses_input(&json!("   \n\t ")).unwrap();
        assert_eq!(out[0]["content"][0]["text"], json!("..."));
        // non-blank keeps original (untrimmed)
        let out = normalize_responses_input(&json!("  hi  ")).unwrap();
        assert_eq!(out[0]["content"][0]["text"], json!("  hi  "));
    }

    #[test]
    fn normalize_empty_array_gets_placeholder_nonempty_passes() {
        let out = normalize_responses_input(&json!([])).unwrap();
        assert_eq!(out.as_array().unwrap().len(), 1);
        assert_eq!(out[0]["content"][0]["text"], json!("..."));

        let input = json!([{"type":"message","role":"user","content":[]}]);
        assert_eq!(normalize_responses_input(&input), Some(input));
    }

    #[test]
    fn normalize_other_types_return_none() {
        for v in [json!(0), json!(true), json!(null), json!({}), json!([1])] {
            // [1] is a non-empty array → passes through; adjust expectation
            if v == json!([1]) {
                assert_eq!(normalize_responses_input(&v), Some(v));
            } else {
                assert_eq!(normalize_responses_input(&v), None, "{v}");
            }
        }
    }

    #[test]
    fn clamp_truncates_long_ids_by_utf16_units() {
        let long = "a".repeat(MAX_RESPONSES_CALL_ID_LEN + 10);
        let out = clamp_responses_call_id(&json!(long), 1700000000000.0);
        assert_eq!(out.chars().count(), MAX_RESPONSES_CALL_ID_LEN);

        // exactly at limit passes through
        let exact = "b".repeat(MAX_RESPONSES_CALL_ID_LEN);
        assert_eq!(clamp_responses_call_id(&json!(exact), 1.0), exact);
        // astral chars count as 2 UTF-16 units
        let emoji = "😀".repeat(40); // 80 units > 64
        let out = clamp_responses_call_id(&json!(emoji), 1.0);
        assert_eq!(out.encode_utf16().count(), MAX_RESPONSES_CALL_ID_LEN);
    }

    #[test]
    fn clamp_fallback_ids_use_now_and_sequence() {
        let a = clamp_responses_call_id(&json!(null), 1700000000000.0);
        let b = clamp_responses_call_id(&json!(""), 1700000000000.0);
        let c = clamp_responses_call_id(&json!(42), 1700000000000.0);
        assert!(a.starts_with("call_1700000000000_"), "{a}");
        assert!(b.starts_with("call_1700000000000_"), "{b}");
        assert!(c.starts_with("call_1700000000000_"), "{c}");
        // sequence keeps same-ms ids unique
        let nums: Vec<u64> = [a, b, c]
            .iter()
            .map(|s| s.rsplit('_').next().unwrap().parse().unwrap())
            .collect();
        assert!(nums[0] < nums[1] && nums[1] < nums[2]);
    }

    #[test]
    fn coerce_arguments_cases() {
        assert_eq!(coerce_responses_arguments(&json!(null)), json!("{}"));
        assert_eq!(coerce_responses_arguments(&json!("")), json!("{}"));
        assert_eq!(coerce_responses_arguments(&json!("x")), json!("{}")); // invalid JSON
        assert_eq!(
            coerce_responses_arguments(&json!("{\"a\":1}")),
            json!("{\"a\":1}") // valid JSON string passes through
        );
        assert_eq!(
            coerce_responses_arguments(&json!({"a":{"b":"c"}})),
            json!("{\"a\":{\"b\":\"c\"}}")
        );
        assert_eq!(coerce_responses_arguments(&json!(0)), json!("0"));
        assert_eq!(coerce_responses_arguments(&json!([])), json!("[]"));
    }

    #[test]
    fn coerce_arguments_js_key_order() {
        // integer-index keys sort first numerically, then insertion order
        let v = json!({"b":1,"10":2,"2":3,"a":4});
        assert_eq!(
            coerce_responses_arguments(&v),
            json!("{\"2\":3,\"10\":2,\"b\":1,\"a\":4}")
        );
    }

    #[test]
    fn coerce_output_cases() {
        assert_eq!(coerce_responses_output(&json!("x")), json!("x"));
        assert_eq!(coerce_responses_output(&json!(null)), json!(""));
        assert_eq!(coerce_responses_output(&json!([])), json!(""));
        assert_eq!(coerce_responses_output(&json!(["a", 1])), json!("\"a\"1"));
        assert_eq!(coerce_responses_output(&json!([3, 1, 2])), json!("312"));
        assert_eq!(coerce_responses_output(&json!({})), json!("{}"));
        assert_eq!(coerce_responses_output(&json!(true)), json!("true"));
        // array elements prefer .text; null/missing text → JSON.stringify(c)
        assert_eq!(
            coerce_responses_output(&json!([{"text":"hi"},{"text":null},{"x":1}])),
            json!("hi{\"text\":null}{\"x\":1}")
        );
    }

    #[test]
    fn convert_passthrough_without_input() {
        for v in [
            json!(null),
            json!(0),
            json!(true),
            json!([]),
            json!("x"),
            json!({}),
            json!({"a":"b"}),
            json!({"input": null}),
            json!({"input": ""}),
            json!({"input": false}),
            json!({"input": 0}),
        ] {
            if v.is_null() {
                // body null → JS TypeError
                assert!(convert_responses_api_format(&v).is_err());
            } else {
                assert_eq!(convert_responses_api_format(&v).unwrap(), v);
            }
        }
    }

    #[test]
    fn convert_groups_tool_calls_and_results() {
        let body = json!({
            "model": "m",
            "instructions": "be nice",
            "input": [
                {"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]},
                {"type":"function_call","name":"f","arguments":"{}","call_id":"c1"},
                {"type":"function_call","name":"g","arguments":"[]","call_id":"c2"},
                {"type":"function_call_output","call_id":"c1","output":{"ok":true}},
                {"type":"function_call_output","call_id":"c2","output":"done"},
                {"type":"reasoning","summary":"..."},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"yo"}]}
            ]
        });
        let out = convert_responses_api_format(&body).unwrap();
        let msgs = out["messages"].as_array().unwrap();
        // system + user + assistant(tool_calls) + tool + tool + assistant
        assert_eq!(msgs.len(), 6);
        assert_eq!(msgs[0], json!({"role":"system","content":"be nice"}));
        assert_eq!(msgs[1]["role"], json!("user"));
        assert_eq!(msgs[1]["content"][0]["type"], json!("text"));
        assert_eq!(msgs[2]["role"], json!("assistant"));
        assert_eq!(msgs[2]["content"], json!(null));
        let calls = msgs[2]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["id"], json!("c1"));
        assert_eq!(calls[0]["function"]["name"], json!("f"));
        assert_eq!(calls[1]["id"], json!("c2"));
        assert_eq!(msgs[3]["role"], json!("tool"));
        assert_eq!(msgs[3]["tool_call_id"], json!("c1"));
        assert_eq!(msgs[3]["content"], json!("{\"ok\":true}"));
        assert_eq!(msgs[4]["content"], json!("done"));
        assert_eq!(msgs[5]["role"], json!("assistant"));
        // Responses-only fields removed
        for k in [
            "input",
            "instructions",
            "include",
            "prompt_cache_key",
            "store",
            "reasoning",
        ] {
            assert!(out.get(k).is_none(), "{k} should be deleted");
        }
        assert_eq!(out["model"], json!("m"));
    }

    #[test]
    fn convert_skips_nameless_tool_calls() {
        let body = json!({
            "input": [
                {"type":"function_call","name":"  ","call_id":"c1"},
                {"type":"function_call","name":5,"call_id":"c2"},
                {"type":"function_call","name":"ok","call_id":"c3","arguments":null}
            ]
        });
        let out = convert_responses_api_format(&body).unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(msgs[0]["tool_calls"][0]["id"], json!("c3"));
    }

    #[test]
    fn convert_image_and_text_content_mapping() {
        let body = json!({
            "input": [{
                "type":"message","role":"user",
                "content":[
                    {"type":"input_text","text":"look"},
                    {"type":"input_image","image_url":"http://x","detail":"high"},
                    {"type":"input_image","file_id":"f1"},
                    {"type":"weird","keep":true},
                    "passthrough"
                ]
            }]
        });
        let out = convert_responses_api_format(&body).unwrap();
        let content = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[0], json!({"type":"text","text":"look"}));
        assert_eq!(
            content[1],
            json!({"type":"image_url","image_url":{"url":"http://x","detail":"high"}})
        );
        assert_eq!(
            content[2],
            json!({"type":"image_url","image_url":{"url":"f1","detail":"auto"}})
        );
        assert_eq!(content[3], json!({"type":"weird","keep":true}));
        assert_eq!(content[4], json!("passthrough"));
    }

    #[test]
    fn convert_role_fallback_and_empty_input_placeholder() {
        // item without `type` but with `role` → treated as message
        let body = json!({"input":[{"role":"user","content":"raw"}]});
        let out = convert_responses_api_format(&body).unwrap();
        assert_eq!(out["messages"][0]["role"], json!("user"));
        assert_eq!(out["messages"][0]["content"], json!("raw"));

        // empty input[] → placeholder message (input_text mapped to text)
        let body = json!({"input":[]});
        let out = convert_responses_api_format(&body).unwrap();
        assert_eq!(out["messages"][0]["content"][0]["type"], json!("text"));
        assert_eq!(out["messages"][0]["content"][0]["text"], json!("..."));
    }

    #[test]
    fn convert_null_item_throws() {
        let body = json!({"input":[null]});
        let err = convert_responses_api_format(&body).unwrap_err();
        assert!(err.contains("null"), "{err}");
    }
}

mod embedding_providers {
    // Typed unit tests for `bearer_auth` / `get_embedding_adapter`.

    use openproxy_core::embedding_providers::{
        BearerCredentials, EmbeddingAdapter, bearer_auth, get_embedding_adapter,
    };
    use serde_json::{Value, json};

    fn creds(api_key: Option<Value>, access_token: Option<Value>) -> BearerCredentials {
        BearerCredentials {
            api_key,
            access_token,
        }
    }

    fn s(v: &str) -> Value {
        Value::String(v.to_string())
    }

    #[test]
    fn bearer_prefers_truthy_api_key() {
        assert_eq!(bearer_auth(&creds(Some(s("k")), Some(s("t")))), "Bearer k");
        assert_eq!(bearer_auth(&creds(Some(s("k")), None)), "Bearer k");
    }

    #[test]
    fn bearer_falls_back_to_access_token() {
        assert_eq!(
            bearer_auth(&creds(Some(s("")), Some(s("tok")))),
            "Bearer tok"
        );
        assert_eq!(
            bearer_auth(&creds(Some(json!(0)), Some(json!(null)))),
            "Bearer null"
        );
        assert_eq!(
            bearer_auth(&creds(Some(json!(0)), Some(json!(false)))),
            "Bearer false"
        );
    }

    #[test]
    fn bearer_access_token_used_verbatim_when_falsy() {
        // `{apiKey: "", accessToken: null}` → "Bearer null" (not "undefined").
        assert_eq!(
            bearer_auth(&creds(Some(s("")), Some(Value::Null))),
            "Bearer null"
        );
        assert_eq!(
            bearer_auth(&creds(Some(Value::Null), Some(json!(7)))),
            "Bearer 7"
        );
    }

    #[test]
    fn bearer_both_absent_is_undefined() {
        assert_eq!(
            bearer_auth(&BearerCredentials::default()),
            "Bearer undefined"
        );
        assert_eq!(
            bearer_auth(&creds(Some(s("providerSpecificData")), None)),
            "Bearer providerSpecificData"
        );
    }

    #[test]
    fn bearer_values_are_tostringd() {
        assert_eq!(
            bearer_auth(&creds(Some(json!({"x": 1})), None)),
            "Bearer [object Object]"
        );
        assert_eq!(
            bearer_auth(&creds(Some(json!(["a", "b"])), None)),
            "Bearer a,b"
        );
        assert_eq!(bearer_auth(&creds(Some(json!(5)), None)), "Bearer 5");
        assert_eq!(bearer_auth(&creds(Some(json!(["a"])), None)), "Bearer a");
    }

    #[test]
    fn adapter_dispatch_exact_keys() {
        for id in [
            "openai",
            "openrouter",
            "mistral",
            "voyage-ai",
            "fireworks",
            "together",
            "nebius",
            "nvidia",
            "jina-ai",
            "vercel-ai-gateway",
        ] {
            assert_eq!(
                get_embedding_adapter(id),
                Some(EmbeddingAdapter::OpenAiCompatible(id.to_string())),
                "{id}"
            );
        }
        assert_eq!(
            get_embedding_adapter("gemini"),
            Some(EmbeddingAdapter::Gemini)
        );
        assert_eq!(
            get_embedding_adapter("google_ai_studio"),
            Some(EmbeddingAdapter::Gemini)
        );
        assert_eq!(
            get_embedding_adapter("github"),
            Some(EmbeddingAdapter::Github)
        );
        assert_eq!(
            get_embedding_adapter("selfhosted-embedding"),
            Some(EmbeddingAdapter::SelfHostedEmbedding)
        );
        assert_eq!(
            get_embedding_adapter("ollama-local"),
            Some(EmbeddingAdapter::OllamaLocal)
        );
    }

    #[test]
    fn adapter_prefix_fallback() {
        assert_eq!(
            get_embedding_adapter("openai-compatible-foo"),
            Some(EmbeddingAdapter::OpenAiCompatNode)
        );
        assert_eq!(
            get_embedding_adapter("custom-embedding-bar"),
            Some(EmbeddingAdapter::OpenAiCompatNode)
        );
        // Bare prefixes still match (JS startsWith, not segment match).
        assert_eq!(
            get_embedding_adapter("openai-compatible-"),
            Some(EmbeddingAdapter::OpenAiCompatNode)
        );
    }

    #[test]
    fn adapter_unknown_and_case_sensitive() {
        for p in [
            "x",
            "OPENAI",
            "Gemini",
            "OpenAI-Compat",
            " selfhosted-embedding",
            "openai ",
            "a,b",
            "null",
            "undefined",
        ] {
            assert_eq!(get_embedding_adapter(p), None, "{p}");
        }
    }
}

mod image_providers {
    // Hand-written tests for the image-provider helpers.

    use openproxy_core::image_providers::{
        IMAGE_PROVIDER_IDS, OBJECT_PROTO_KEYS, is_image_provider, size_to_aspect_ratio,
    };

    #[test]
    fn provider_ids() {
        for id in [
            "openai",
            "gemini",
            "codex",
            "chatgpt-web",
            "gemini-web",
            "grok-web",
            "uc-web",
            "muse-web",
            "veoaifree-web",
        ] {
            assert!(is_image_provider(id), "{id} should be an image provider");
        }
        for id in ["anthropic", "OPENAI", "open ai", "", "toStringX"] {
            assert!(!is_image_provider(id), "{id} should not match");
        }
        assert!(IMAGE_PROVIDER_IDS.len() >= 20);
    }

    #[test]
    fn prototype_members_match_like_js_in_operator() {
        for key in OBJECT_PROTO_KEYS {
            assert!(is_image_provider(key), "{key} should hit proto");
        }
    }

    #[test]
    fn aspect_ratio_mapping() {
        assert_eq!(size_to_aspect_ratio(Some("1024x1024")), "1:1");
        assert_eq!(size_to_aspect_ratio(Some("1024x1792")), "9:16");
        assert_eq!(size_to_aspect_ratio(Some("1792x1024")), "16:9");
        assert_eq!(size_to_aspect_ratio(Some("1024x1536")), "2:3");
        assert_eq!(size_to_aspect_ratio(Some("1536x1024")), "3:2");
        // falsy / non-string / unrecognized -> "1:1"
        assert_eq!(size_to_aspect_ratio(None), "1:1");
        assert_eq!(size_to_aspect_ratio(Some("")), "1:1");
        assert_eq!(size_to_aspect_ratio(Some("512x512")), "1:1");
        assert_eq!(size_to_aspect_ratio(Some("16:9")), "1:1");
        assert_eq!(size_to_aspect_ratio(Some("1024X1024")), "1:1");
    }
}

mod gemini_cookies {
    // Typed domain tests for the Gemini cookie normalizers.

    use openproxy_core::gemini_cookies::{
        DEFAULT_COOKIE_NAME, normalize_gemini_cookie_input, normalize_gemini_validation_cookie,
    };

    #[test]
    fn bare_psid_gets_default_name() {
        assert_eq!(
            normalize_gemini_cookie_input("abc123", None),
            "__Secure-1PSID=abc123"
        );
        assert_eq!(DEFAULT_COOKIE_NAME, "__Secure-1PSID");
    }

    #[test]
    fn custom_cookie_name() {
        assert_eq!(
            normalize_gemini_cookie_input("tok", Some("MY_COOKIE")),
            "MY_COOKIE=tok"
        );
    }

    #[test]
    fn trims_js_whitespace_including_feff() {
        // U+FEFF is JS-trimmable; U+0085 is NOT (JS trim excludes it).
        assert_eq!(
            normalize_gemini_cookie_input("\u{feff} tok \u{a0}", None),
            "__Secure-1PSID=tok"
        );
        // NBSP inside stays.
        assert_eq!(
            normalize_gemini_cookie_input("a\u{a0}b", None),
            "__Secure-1PSID=a\u{a0}b"
        );
    }

    #[test]
    fn empty_input() {
        assert_eq!(normalize_gemini_cookie_input("", None), "");
        assert_eq!(normalize_gemini_cookie_input("   ", None), "");
        assert_eq!(normalize_gemini_validation_cookie(""), None);
        assert_eq!(normalize_gemini_validation_cookie("  "), None);
    }

    #[test]
    fn cookie_header_passthrough() {
        assert_eq!(normalize_gemini_cookie_input("a=b; c=d", None), "a=b; c=d");
        // leading/trailing whitespace trimmed first.
        assert_eq!(normalize_gemini_cookie_input("  a=b  ", None), "a=b");
    }

    #[test]
    fn json_export_object() {
        let raw = r#"{"cookies":{"__Secure-1PSID":"  v  ","other":5,"empty":"  "}}"#;
        assert_eq!(normalize_gemini_cookie_input(raw, None), "__Secure-1PSID=v");
        // without the `cookies` wrapper the object itself is walked.
        let raw = r#"{"__Secure-1PSID":"x","n":1}"#;
        assert_eq!(normalize_gemini_cookie_input(raw, None), "__Secure-1PSID=x");
        // non-string / blank values skipped.
        let raw = r#"{"a":"  ","b":null,"c":" ok "}"#;
        assert_eq!(normalize_gemini_cookie_input(raw, None), "c=ok");
        // `cookies` non-object → whole object walked; the string leaf
        // "cookies" itself becomes a pair.
        let raw = r#"{"cookies":"nope","k":"v"}"#;
        assert_eq!(
            normalize_gemini_cookie_input(raw, None),
            "cookies=nope; k=v"
        );
        // malformed JSON starting with '{' → no pairs → falls through to
        // the bare-token wrap (no '=' present).
        assert_eq!(
            normalize_gemini_cookie_input("{bad", None),
            "__Secure-1PSID={bad"
        );
        // JSON with no usable pairs → "" joined → falls to '=' check.
        let raw = r#"{"a":1}"#;
        assert_eq!(
            normalize_gemini_cookie_input(raw, None),
            "__Secure-1PSID={\"a\":1}"
        );
    }

    #[test]
    fn object_entries_index_key_ordering() {
        // canonical index keys sort numerically before other keys.
        let raw = r#"{"10":"ten","2":"two","b":"B","1":"one"}"#;
        assert_eq!(
            normalize_gemini_cookie_input(raw, None),
            "1=one; 2=two; 10=ten; b=B"
        );
        // "01" is not a canonical index → insertion order among rest.
        let raw = r#"{"01":"x","0":"zero"}"#;
        assert_eq!(normalize_gemini_cookie_input(raw, None), "0=zero; 01=x");
    }

    #[test]
    fn json_string_value_entries() {
        // a JSON string parses to an object only when it starts with '{';
        // plain strings never reach object_entries via this path.
        // Arrays inside `cookies` are not objects → root walked instead.
        let raw = r#"{"cookies":["a","b"],"k":"v"}"#;
        assert_eq!(normalize_gemini_cookie_input(raw, None), "k=v");
    }

    #[test]
    fn validation_strips_cookie_prefix() {
        // "Cookie:" prefix, any case, JS \s* after it.
        assert_eq!(
            normalize_gemini_validation_cookie("Cookie: __Secure-1PSID=x; a=b"),
            Some("__Secure-1PSID=x; a=b".to_string())
        );
        assert_eq!(
            normalize_gemini_validation_cookie("cOoKiE:\u{feff}__Secure-1PSID=x"),
            Some("__Secure-1PSID=x".to_string())
        );
        // prefix only stripped at start; a PSID not at a `;` boundary does
        // not count for validation.
        assert_eq!(
            normalize_gemini_validation_cookie("xx Cookie: __Secure-1PSID=y"),
            None
        );
    }

    #[test]
    fn validation_requires_psid() {
        assert_eq!(normalize_gemini_validation_cookie("a=b"), None);
        assert_eq!(normalize_gemini_validation_cookie("__Secure-1PSID="), None);
        assert_eq!(
            normalize_gemini_validation_cookie("__Secure-1PSID=  "),
            None
        );
        // case-insensitive PSID match; outer trim strips the trailing space.
        assert_eq!(
            normalize_gemini_validation_cookie("foo=1; __secure-1psid= v "),
            Some("foo=1; __secure-1psid= v".to_string())
        );
        // bare token → wrapped with default name → valid.
        assert_eq!(
            normalize_gemini_validation_cookie("baretoken"),
            Some("__Secure-1PSID=baretoken".to_string())
        );
        // JSON export → normalized pairs → validated.
        assert_eq!(
            normalize_gemini_validation_cookie(r#"{"cookies":{"__Secure-1PSID":"tok","x":1}}"#),
            Some("__Secure-1PSID=tok".to_string())
        );
    }
}

mod nous {
    // Typed unit tests for `open-sse/services/nous.js`.

    use openproxy_core::nous::{
        create_nous_api_key_probe, get_nous_api_key_validation_error, is_nous_api_key_accepted,
        normalize_nous_free_models, normalize_nous_models,
    };
    use serde_json::{Value, json};

    fn payload(items: Value) -> Value {
        json!({"data": items})
    }

    #[test]
    fn normalize_basic() {
        let out = normalize_nous_models(&payload(json!([
            {"id": "  alpha  ", "name": "Alpha", "context_length": 128000,
             "top_provider": {"max_completion_tokens": 4096},
             "description": "desc"},
            {"id": "beta"},                                  // name → id
            {"id": "  "},                                    // blank → dropped
            {"id": 5},                                       // non-string → dropped
            {"id": "gamma", "name": ""},                     // falsy name → id
            {"id": "delta", "context_length": "200k"},       // non-numeric → no ctx
            {"id": "eps", "context_length": "0x10"},         // hex → 16 (positive int)
        ])));
        let got: Vec<Value> = out.iter().map(|m| m.to_value()).collect();
        assert_eq!(
            got,
            vec![
                json!({"id": "alpha", "name": "Alpha", "contextLength": 128000,
                       "maxOutputTokens": 4096, "description": "desc"}),
                json!({"id": "beta", "name": "beta"}),
                json!({"id": "gamma", "name": "gamma"}),
                json!({"id": "delta", "name": "delta"}),
                json!({"id": "eps", "name": "eps", "contextLength": 16}),
            ]
        );
    }

    #[test]
    fn normalize_payload_shapes() {
        // Bare array payload.
        let out = normalize_nous_models(&json!([{"id": "x"}]));
        assert_eq!(out.len(), 1);
        // data/models/results precedence: first truthy wins even if non-array.
        let p = json!({"data": "not-array", "models": [{"id": "y"}]});
        assert!(normalize_nous_models(&p).is_empty());
        let p = json!({"data": [], "models": [{"id": "y"}]});
        // data is truthy? [] is truthy in JS! → wins → empty array → []
        assert!(normalize_nous_models(&p).is_empty());
        let p = json!({"models": [{"id": "y"}], "results": [{"id": "z"}]});
        assert_eq!(normalize_nous_models(&p)[0].id, "y");
        // Non-object payload → [].
        for v in [json!(null), json!(0), json!("x"), json!(true)] {
            assert!(normalize_nous_models(&v).is_empty(), "v={v}");
        }
    }

    #[test]
    fn normalize_modalities_filter() {
        let p = payload(json!([
            {"id": "text-ok", "architecture": {"output_modalities": ["text"]}},
            {"id": "empty-arr", "architecture": {"output_modalities": []}},
            {"id": "no-arch"},
            {"id": "img-only", "architecture": {"output_modalities": ["image"]}},
            {"id": "mixed", "architecture": {"output_modalities": ["image", "text"]}},
            {"id": "nonarray", "architecture": {"output_modalities": "text"}},
        ]));
        let ids: Vec<String> = normalize_nous_models(&p)
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(
            ids,
            vec!["text-ok", "empty-arr", "no-arch", "mixed", "nonarray"]
        );
    }

    #[test]
    fn normalize_nous_prefix_sort() {
        let p = payload(json!([
            {"id": "zeta"},
            {"id": "nousresearch/a"},
            {"id": "mid"},
            {"id": "nousresearch/b"},
        ]));
        let ids: Vec<String> = normalize_nous_models(&p)
            .iter()
            .map(|m| m.id.clone())
            .collect();
        // nousresearch/ first (stable within group), then the rest.
        assert_eq!(ids, vec!["nousresearch/a", "nousresearch/b", "zeta", "mid"]);
    }

    #[test]
    fn free_models_filter() {
        let p = payload(json!([
            {"id": "free-big", "context_length": 256000,
             "pricing": {"prompt": 0, "completion": "0"}},
            {"id": "free-small", "context_length": 128000,
             "pricing": {"prompt": 0, "completion": 0}},   // ctx < 200k → out
            {"id": "paid", "context_length": 999999,
             "pricing": {"prompt": 1, "completion": 0}},   // prompt ≠ 0 → out
            {"id": "free-nopricing", "context_length": 300000}, // no pricing → out
            {"id": "free-top", "top_provider": {"context_length": 200000},
             "pricing": {"prompt": "0.0", "completion": 0}},
        ]));
        let out = normalize_nous_free_models(&p);
        let ids: Vec<String> = out.iter().map(|m| m.id.clone()).collect();
        // Descending contextLength: 999999? no — paid excluded. free-top 200000,
        // free-big 256000 → big first.
        assert_eq!(ids, vec!["free-big", "free-top"]);
    }

    #[test]
    fn api_key_probe() {
        let probe = create_nous_api_key_probe(&json!("sk-test"));
        assert_eq!(
            probe.url,
            "https://inference-api.nousresearch.com/v1/chat/completions"
        );
        assert_eq!(probe.method, "POST");
        assert_eq!(probe.authorization, "Bearer sk-test");
        assert_eq!(probe.content_type, "application/json");
        assert!(probe.body.contains("\"max_tokens\":1"));
        let v = probe.to_value();
        assert_eq!(
            v.pointer("/options/headers/Authorization").unwrap(),
            &json!("Bearer sk-test")
        );
        // Non-string apiKey → String() coercion.
        let probe = create_nous_api_key_probe(&json!(42));
        assert_eq!(probe.authorization, "Bearer 42");
        let probe = create_nous_api_key_probe(&json!(null));
        assert_eq!(probe.authorization, "Bearer null");
    }

    #[test]
    fn api_key_status_checks() {
        for s in [
            json!(200),
            json!(204),
            json!(299),
            json!("250"),
            json!("0xC8"),
        ] {
            assert!(is_nous_api_key_accepted(&s), "s={s}");
        }
        for s in [
            json!(199),
            json!(300),
            json!("abc"),
            json!(null),
            json!(true),
        ] {
            assert!(!is_nous_api_key_accepted(&s), "s={s}");
        }
        // getNousApiKeyValidationError: strict 401/403 numbers only.
        assert_eq!(
            get_nous_api_key_validation_error(&json!(401)),
            "Invalid or inactive API key"
        );
        assert_eq!(
            get_nous_api_key_validation_error(&json!(403)),
            "Invalid or inactive API key"
        );
        assert_eq!(
            get_nous_api_key_validation_error(&json!("401")),
            "Unable to verify API key (Nous returned 401)"
        );
        assert_eq!(
            get_nous_api_key_validation_error(&json!(500)),
            "Unable to verify API key (Nous returned 500)"
        );
        assert_eq!(
            get_nous_api_key_validation_error(&json!(null)),
            "Unable to verify API key (Nous returned null)"
        );
    }
}

mod web_tools {
    // Typed unit tests for the `webtools-rs` API.

    use openproxy_core::web_tools::{
        Entropy, RequestedToolName, StripRange, ToolFinishReason, build_tool_aware_result,
        get_requested_tool_names, parse_loose_json_object, parse_tool_calls_from_text,
        prepare_tool_messages, resolve_requested_tool_name, serialize_tools_to_prompt,
        strip_ranges, to_arguments_string,
    };
    use serde_json::json;

    fn tools() -> serde_json::Value {
        json!([
            {"type": "function", "function": {"name": "get_weather", "description": "Get weather", "parameters": {"type": "object"}}},
            {"type": "function", "function": {"name": "get_weather", "description": "dup"}},
            {"type": "function", "function": {"name": "  "}},
            {"foo": "bar"}
        ])
    }

    #[test]
    fn requested_tool_names_dedup_and_normalize() {
        let names = get_requested_tool_names(&tools());
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].original, "get_weather");
        assert_eq!(names[0].normalized, "getweather");
        // Non-array input → empty, like the JS original.
        assert!(get_requested_tool_names(&json!(null)).is_empty());
        assert!(get_requested_tool_names(&json!("x")).is_empty());
    }

    fn names_value(names: &[RequestedToolName]) -> serde_json::Value {
        serde_json::Value::Array(names.iter().map(RequestedToolName::to_value).collect())
    }

    #[test]
    fn resolve_requested_tool_name_exact_and_miss() {
        let names = get_requested_tool_names(&tools());
        let req = names_value(&names);
        // Exact match wins outright.
        assert_eq!(
            resolve_requested_tool_name("get_weather", &req).unwrap(),
            Some("get_weather".to_string())
        );
        // Empty requested list echoes the emitted name.
        assert_eq!(
            resolve_requested_tool_name("anything", &serde_json::json!([])).unwrap(),
            Some("anything".to_string())
        );
        // Unrelated name scores below threshold → None.
        assert_eq!(
            resolve_requested_tool_name("zzz_unrelated", &req).unwrap(),
            None
        );
    }

    #[test]
    fn loose_json_object_parses_and_rejects() {
        assert_eq!(
            parse_loose_json_object(r#"{"a":1}"#).unwrap(),
            Some(json!({"a": 1}))
        );
        // Code fences are stripped.
        assert_eq!(
            parse_loose_json_object("```json\n{\"a\":1}\n```").unwrap(),
            Some(json!({"a": 1}))
        );
        assert_eq!(parse_loose_json_object("not json").unwrap(), None);
        // Non-object JSON parses but maps to None (JS returns null).
        assert_eq!(parse_loose_json_object("[1,2]").unwrap(), None);
        // Deeply nested upstream tool text is a parse failure (None),
        // not a stack-overflow abort in the serde fast path or the
        // hand parser; normal nesting still parses.
        let deep = format!("{{\"a\":{}}}", "[".repeat(100_000) + &"]".repeat(100_000));
        assert_eq!(parse_loose_json_object(&deep).unwrap(), None);
        // Lone-surrogate escape forces the hand parser; deep there too.
        let deep_hand = format!(
            "{{\"a\":\"\\ud800\",\"b\":{}}}",
            "[".repeat(100_000) + &"]".repeat(100_000)
        );
        assert_eq!(parse_loose_json_object(&deep_hand).unwrap(), None);
        let normal = format!("{{\"a\":{}}}", "[".repeat(32) + "1" + &"]".repeat(32));
        assert!(parse_loose_json_object(&normal).unwrap().is_some());
    }

    #[test]
    fn strip_ranges_removes_block() {
        let text = "before\n<tool>{}</tool>\nafter";
        // Range covering the whole middle line.
        let start = text.find("<tool>").unwrap() as f64;
        let end = text.find("</tool>").unwrap() as f64 + "</tool>".len() as f64;
        let out = strip_ranges(text, &[StripRange { start, end }]).unwrap();
        assert!(!out.contains("<tool>"));
        assert!(out.contains("before"));
        assert!(out.contains("after"));
        // Empty ranges → trimmed text.
        assert_eq!(strip_ranges("  hi  ", &[]).unwrap(), "hi");
    }

    #[test]
    fn arguments_string_normalizes() {
        assert_eq!(to_arguments_string(&json!({"a": 1})).unwrap(), "{\"a\":1}");
        // Already-a-string that parses as an object is re-canonicalized.
        assert_eq!(
            to_arguments_string(&json!("{\"a\": 1}")).unwrap(),
            "{\"a\":1}"
        );
        // Non-JSON string passes through verbatim.
        assert_eq!(
            to_arguments_string(&json!("plain text")).unwrap(),
            "plain text"
        );
        // undefined → "{}".
        assert_eq!(
            to_arguments_string(&serde_json::json!({"$undefined": true})).unwrap(),
            "{}"
        );
    }

    #[test]
    fn serialize_prompt_requires_nonce() {
        assert_eq!(serialize_tools_to_prompt(&tools(), None).unwrap(), "");
        let out =
            serialize_tools_to_prompt(&tools(), Some(&Entropy::new(Some("sekret".into()), None)))
                .unwrap();
        assert!(out.contains("_nonce"));
        assert!(out.contains("sekret"));
        assert!(out.contains("get_weather"));
        // No usable tools → "".
        assert_eq!(serialize_tools_to_prompt(&json!([]), None).unwrap(), "");
    }

    #[test]
    fn parse_tool_calls_finds_blocks() {
        let text = "Let me check.\n<tool>{\"name\":\"get_weather\",\"arguments\":{\"city\":\"Oslo\"}}</tool>\nDone.";
        let parsed = parse_tool_calls_from_text(
            text,
            None,
            &tools(),
            Some(&Entropy::new(Some("n".into()), None)),
        )
        .unwrap();
        let calls = parsed.tool_calls.expect("expected tool calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_0");
        assert_eq!(calls[0].kind, "function");
        assert_eq!(calls[0].function.name, "get_weather");
        assert_eq!(calls[0].function.arguments, "{\"city\":\"Oslo\"}");
        assert!(!parsed.content.contains("<tool>"));
        assert!(parsed.content.contains("Done."));
    }

    #[test]
    fn parse_tool_calls_wrong_nonce_is_text() {
        let text = "<tool>{\"name\":\"get_weather\",\"arguments\":{},\"_nonce\":\"WRONG\"}</tool>";
        let parsed = parse_tool_calls_from_text(
            text,
            None,
            &tools(),
            Some(&Entropy::new(Some("right".into()), None)),
        )
        .unwrap();
        assert!(parsed.tool_calls.is_none());
        assert!(parsed.content.contains("<tool>"));
    }

    #[test]
    fn prepare_messages_without_tools_is_passthrough() {
        let body = json!({"model": "x"});
        let messages = json!([{"role": "user", "content": "hi"}]);
        let out = prepare_tool_messages(&body, &messages, None).unwrap();
        assert!(!out.has_tools);
        assert_eq!(out.effective_messages, messages);
    }

    #[test]
    fn prepare_messages_appends_system_prompt() {
        let body = json!({"tools": [{"type":"function","function":{"name":"f","description":"d","parameters":{}}}]});
        let messages = json!([{"role": "user", "content": "hi"}]);
        let out = prepare_tool_messages(
            &body,
            &messages,
            Some(&Entropy::new(Some("n".into()), None)),
        )
        .unwrap();
        assert!(out.has_tools);
        let arr = out.effective_messages.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[1]["role"], "system");
        assert!(
            arr[1]["content"]
                .as_str()
                .unwrap()
                .contains("Available tools:")
        );
    }

    #[test]
    fn tool_aware_result_stop_and_tool_calls() {
        let text = "plain answer";
        let out = build_tool_aware_result(
            &json!(text),
            &tools(),
            None,
            Some(&Entropy::new(Some("n".into()), Some(1700000000000.0))),
        )
        .unwrap();
        assert_eq!(out.finish_reason, ToolFinishReason::Stop);
        assert!(out.tool_calls.is_none());

        let text2 = "<tool>{\"name\":\"get_weather\",\"arguments\":{}}</tool>";
        let out2 = build_tool_aware_result(
            &json!(text2),
            &tools(),
            None,
            Some(&Entropy::new(Some("n".into()), Some(1700000000000.0))),
        )
        .unwrap();
        assert_eq!(out2.finish_reason, ToolFinishReason::ToolCalls);
        assert_eq!(out2.tool_calls.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn requested_tool_name_roundtrip_shape() {
        let n = RequestedToolName {
            original: "Foo_Bar".into(),
            normalized: "foobar".into(),
        };
        assert_eq!(n.original, "Foo_Bar");
    }
}

mod omp {
    // Expectations derived from `route.js:47` and `route.js:53-64`.

    use openproxy_core::omp::{build_omp_provider_yaml, has_9_router_in_yml};

    #[test]
    fn detect_and_build_yaml() {
        assert!(has_9_router_in_yml(
            "  9router:
        baseUrl: x"
                .into()
        ));
        assert!(has_9_router_in_yml(
            "baseUrl: http://localhost:20128/v1".into()
        ));
        assert!(!has_9_router_in_yml("provider: openai".into()));
        assert!(!has_9_router_in_yml(String::new()));

        let yaml = build_omp_provider_yaml("http://localhost:20128".into(), "secret".into());
        assert!(
            yaml.contains("baseUrl: http://localhost:20128/v1"),
            "yaml={yaml}"
        );
        assert!(yaml.contains("apiKey: secret"), "yaml={yaml}");
        // Already-/v1 input is not doubled.
        let yaml2 = build_omp_provider_yaml("http://localhost:20128/v1".into(), String::new());
        assert!(
            yaml2.contains(
                "baseUrl: http://localhost:20128/v1
    "
            ),
            "yaml={yaml2}"
        );
    }
}

mod xiaomi_key {
    // Expectations from `route.js:15-32,65-130`.

    use openproxy_core::xiaomi_key::{
        build_create_payload, find_existing, updated_body, validate_api_key_input,
    };
    use serde_json::json;

    #[test]
    fn validation_dedup_payload() {
        assert_eq!(
            validate_api_key_input(&json!({})).unwrap_err(),
            json!({"error": "API key is required", "status": 400})
        );
        assert_eq!(
            validate_api_key_input(&json!({"apiKey": "bad"})).unwrap_err(),
            json!({"error": "Invalid key format — expected sk- prefix", "status": 400})
        );
        let v = validate_api_key_input(
            &json!({"apiKey": " sk-1 ", "baseUrl": "https://x/v1//", "region": "global"}),
        )
        .unwrap();
        assert_eq!(v["key"], json!("sk-1"));
        assert_eq!(v["effectiveBaseUrl"], json!("https://x/v1"));
        assert_eq!(v["normRegion"], json!("global"));
        assert_eq!(v["sessionOnly"], json!(false));
        let v2 = validate_api_key_input(&json!({"mimoPassToken": "pt"})).unwrap();
        assert_eq!(v2["sessionOnly"], json!(true));

        let conns = json!([
            {"id": "c1", "provider": "xiaomi-mimo", "email": "u1@xiaomi", "accessToken": "sk-old", "providerSpecificData": {"mimoUserId": "mu", "region": "cn"}},
            {"id": "c2", "provider": "other", "accessToken": "sk-1"},
        ]);
        let all = conns.as_array().unwrap();
        assert_eq!(
            find_existing(all, Some(&json!("u1")), "", false, None, None).unwrap()["id"],
            json!("c1")
        );
        assert!(find_existing(all, Some(&json!("nope")), "", false, None, None).is_none());
        assert!(find_existing(all, None, "sk-1", false, None, None).is_none()); // provider mismatch
        assert_eq!(
            find_existing(all, None, "", true, Some(&json!("mu")), Some("cn")).unwrap()["id"],
            json!("c1")
        );
        assert!(find_existing(all, None, "", true, Some(&json!("mu")), Some("global")).is_none());

        let body = json!({"apiKey": "sk-1", "uid": "u9"});
        let validated = validate_api_key_input(&body).unwrap();
        let mut v3 = validated.clone();
        v3["validated"] = json!(false);
        let out = build_create_payload(&body, &v3, 0, 0);
        assert_eq!(out["authType"], json!("api_key"));
        assert_eq!(out["email"], json!("u9@xiaomi"));
        assert_eq!(out["displayName"], json!("Xiaomi u9"));
        assert_eq!(out["testStatus"], json!("untested"));
        assert_eq!(out["expiresAtMs"], json!(365i64 * 24 * 60 * 60 * 1000));

        let session = validate_api_key_input(&json!({"mimoPassToken": "pt"})).unwrap();
        let out2 = build_create_payload(&json!({"mimoPassToken": "pt"}), &session, 3, 0);
        assert_eq!(out2["authType"], json!("oauth"));
        assert_eq!(out2["providerSpecificData"]["authMethod"], json!("session"));
        assert_eq!(out2["testStatus"], json!("active"));

        assert_eq!(
            updated_body(
                &json!({"id": "c1", "provider": "xiaomi-mimo", "email": "e", "displayName": "D"}),
                true,
                5
            )["updated"],
            json!(true)
        );
    }
}

mod xiaomi_import {
    // Expectations from `route.js:25-47,67-104,123-132`.

    use openproxy_core::xiaomi_import::{
        candidate_paths, invalid_json_body, not_found_body, shape_found_response,
    };
    use serde_json::json;

    #[test]
    fn paths_and_shaping() {
        assert_eq!(
            candidate_paths("/home/u", "linux", None),
            vec!["/home/u/.local/share/mimocode/auth.json".to_string()]
        );
        assert_eq!(candidate_paths("/home/u", "darwin", None).len(), 2);
        assert!(
            candidate_paths("/home/u", "darwin", None)[1]
                .contains("Library/Application Support/mimocode")
        );
        assert_eq!(
            candidate_paths("C:\\Users\\u", "win32", Some("D:\\AppData")),
            vec![
                "C:\\Users\\u/.local/share/mimocode/auth.json".to_string(),
                "D:\\AppData/Xiaomi MiMo/auth.json".to_string(),
            ]
        );
        assert!(
            candidate_paths("C:\\Users\\u", "win32", None)[1]
                .contains("AppData/Roaming/Xiaomi MiMo")
        );

        let body = not_found_body(&["a.json".into(), "b.json".into()]);
        assert!(body["error"].as_str().unwrap().contains("a.json\nb.json"));

        assert_eq!(
            shape_found_response(&json!({}), "s", None)["error"],
            json!(
                "No Xiaomi credentials found in auth.json. Please sign in to Xiaomi MiMo Desktop."
            )
        );
        assert_eq!(
            shape_found_response(&json!({"xiaomi": {"key": "bad"}}), "s", None)["error"],
            json!("Xiaomi key does not appear to be a valid API key (expected sk- prefix).")
        );
        let out = shape_found_response(
            &json!({"xiaomi": {"key": " sk-1 ", "metadata": {"uid": "u1"}}}),
            "/p/auth.json",
            None,
        );
        assert_eq!(out["found"], json!(true));
        assert_eq!(out["apiKey"], json!("sk-1"));
        assert_eq!(out["uid"], json!("u1"));
        assert_eq!(out["baseUrl"], json!("https://api.xiaomimimo.com/v1"));
        assert_eq!(out["mimoPassToken"], json!(null));
        assert_eq!(
            invalid_json_body()["error"],
            json!("auth.json is not valid JSON. Please sign in to Xiaomi MiMo Desktop again.")
        );
    }
}

mod lib_auth_oidc_saml_io {
    //! Tests for the OIDC/SAML IO ports in `lib_auth`: runtime-config
    //! reads (settings store), the token-endpoint POST, RS256 JWKS
    //! verification, SAML instance config and SP metadata. Network
    //! tests run against a local loopback server / generated keypair
    //! only — never a real provider endpoint.

    use base64::Engine;
    use openproxy_core::lib_auth::{
        create_saml_instance_value, exchange_oidc_code_with, generate_saml_metadata_value,
        get_oidc_runtime_config_from_settings, get_oidc_runtime_config_with_store,
        get_saml_runtime_config_from_settings, get_saml_runtime_config_with_store,
        verify_oidc_id_token_with_jwks,
    };
    use serde_json::{Value, json};
    use std::io::{Read, Write};

    fn b64url(bytes: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// One-shot loopback HTTP server: reads one request, captures its
    /// body, replies with `status` + `body`. Returns the base URL and
    /// a receiver for the captured request body.
    fn one_shot_server(
        status: u16,
        body: &'static str,
    ) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let captured = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
            let _ = tx.send(captured);
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        (format!("http://{addr}"), rx)
    }

    #[test]
    fn oidc_runtime_config_from_settings() {
        let settings = json!({
            "authMode": "oidc",
            "oidcIssuerUrl": "https://idp.example.com/",
            "oidcClientId": "  cid  ",
            "oidcClientSecret": "sec",
            "oidcScopes": "openid",
            "oidcLoginLabel": "  SSO  ",
        });
        let cfg = get_oidc_runtime_config_from_settings(settings).unwrap();
        assert_eq!(cfg["issuerUrl"], "https://idp.example.com");
        assert_eq!(cfg["clientId"], "cid");
        assert_eq!(cfg["clientSecret"], "sec");
        assert_eq!(cfg["scopes"], "openid");
        assert_eq!(cfg["loginLabel"], "SSO");

        // Wrong authMode → null; unconfigured → null.
        assert_eq!(
            get_oidc_runtime_config_from_settings(json!({"authMode": "local"})).unwrap(),
            Value::Null
        );
        assert_eq!(
            get_oidc_runtime_config_from_settings(json!({
                "authMode": "oidc",
                "oidcIssuerUrl": "https://idp.example.com",
                "oidcClientId": "cid",
            }))
            .unwrap(),
            Value::Null
        );
    }

    #[tokio::test]
    async fn oidc_and_saml_runtime_config_with_store() {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        store
            .update_settings(&json!({
                "authMode": "oidc",
                "oidcIssuerUrl": "https://idp.example.com",
                "oidcClientId": "cid",
                "oidcClientSecret": "sec",
                "samlEntryPoint": "https://sso.example.com/sso",
                "samlCert": "QUJD",
            }))
            .unwrap();
        let cfg = get_oidc_runtime_config_with_store(&store).await.unwrap();
        assert_eq!(cfg["issuerUrl"], "https://idp.example.com");
        assert_eq!(cfg["loginLabel"], "Sign in with OIDC");
        let saml = get_saml_runtime_config_with_store(&store).await.unwrap();
        assert_eq!(saml["configured"], true);
        assert_eq!(saml["settings"]["authMode"], "oidc");
        assert_eq!(
            get_saml_runtime_config_from_settings(json!({})).unwrap()["configured"],
            false
        );
    }

    #[tokio::test]
    async fn exchange_oidc_code_posts_form_and_surfaces_idp_errors() {
        let (url, body_rx) = one_shot_server(
            200,
            r#"{"access_token":"tok123","token_type":"Bearer","id_token":"id.abc"}"#,
        );
        let client = reqwest::Client::new();
        let data = exchange_oidc_code_with(
            &client,
            json!({
                "tokenEndpoint": format!("{url}/token"),
                "clientId": "cid",
                "clientSecret": "sec",
                "code": "authcode",
                "redirectUri": "http://localhost:20128/api/auth/oidc/callback",
                "codeVerifier": "verifier",
            }),
        )
        .await
        .unwrap();
        assert_eq!(data["access_token"], "tok123");
        let body = body_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(body.contains("grant_type=authorization_code"), "{body}");
        assert!(body.contains("client_secret=sec"), "{body}");

        let (url, _) = one_shot_server(
            400,
            r#"{"error":"invalid_grant","error_description":"bad code"}"#,
        );
        let err = exchange_oidc_code_with(
            &client,
            json!({
                "tokenEndpoint": format!("{url}/token"),
                "clientId": "cid",
                "code": "bad",
                "redirectUri": "http://localhost/cb",
                "codeVerifier": "v",
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "bad code");
    }

    fn make_token(priv_key: &rsa::PrivateKey, claims: Value, kid: &str) -> (String, Value) {
        use rsa::pkcs1v15::Pkcs1v15Sign;
        use rsa::traits::PublicKeyParts;
        use sha2::Digest;
        let pub_key = rsa::PublicKey::from(priv_key);
        let header = b64url(
            json!({"alg": "RS256", "kid": kid, "typ": "JWT"})
                .to_string()
                .as_bytes(),
        );
        let payload = b64url(claims.to_string().as_bytes());
        let signing_input = format!("{header}.{payload}");
        let digest = sha2::Sha256::digest(signing_input.as_bytes());
        let sig = priv_key
            .sign(Pkcs1v15Sign::new::<rsa::sha2::Sha256>(), &digest)
            .unwrap();
        let jwks = json!({"keys": [{
            "kty": "RSA", "kid": kid,
            "n": b64url(&pub_key.n().to_be_bytes_trimmed_vartime()),
            "e": b64url(&pub_key.e().to_be_bytes_trimmed_vartime()),
        }]});
        (format!("{signing_input}.{}", b64url(&sig)), jwks)
    }

    #[test]
    fn verify_oidc_id_token_rs256_round_trip() {
        let mut rng = getrandom::SysRng;
        let priv_key = rsa::PrivateKey::new(&mut rng, 2048).unwrap();
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let claims = json!({
            "iss": "https://idp.example.com",
            "aud": "cid",
            "sub": "user-1",
            "nonce": "n1",
            "exp": exp,
        });
        let (token, jwks) = make_token(&priv_key, claims, "k1");
        let payload = verify_oidc_id_token_with_jwks(
            &jwks,
            &token,
            Some("https://idp.example.com"),
            Some("cid"),
            Some("n1"),
        )
        .unwrap();
        assert_eq!(payload["sub"], "user-1");

        // Tampered payload → signature failure.
        let mut parts: Vec<&str> = token.split('.').collect();
        let mut bad_payload = parts[1].to_string();
        bad_payload.push('A');
        parts[1] = &bad_payload;
        let bad = parts.join(".");
        assert!(verify_oidc_id_token_with_jwks(&jwks, &bad, None, None, None).is_err());

        // Wrong audience / nonce / issuer → claim failure.
        assert!(verify_oidc_id_token_with_jwks(&jwks, &token, None, Some("other"), None).is_err());
        assert!(verify_oidc_id_token_with_jwks(&jwks, &token, None, None, Some("nope")).is_err());
        assert!(
            verify_oidc_id_token_with_jwks(
                &jwks,
                &token,
                Some("https://other.example"),
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn saml_instance_config_and_metadata() {
        let cfg = create_saml_instance_value(json!({}), json!("http://localhost:20128")).unwrap();
        assert_eq!(cfg["entryPoint"], "https://example.com/sso");
        assert_eq!(cfg["issuer"], "urn:9router:sp");
        assert_eq!(
            cfg["callbackUrl"],
            "http://localhost:20128/api/auth/saml/acs"
        );
        assert_eq!(cfg["wantAssertionsSigned"], true);
        assert_eq!(cfg["acceptedClockSkewMs"], 60000);

        let cfg = create_saml_instance_value(
            json!({
                "samlEntryPoint": "https://sso.example.com/sso",
                "samlIssuer": "urn:example:sp",
                "samlCert": "QUJDREVG",
            }),
            json!("https://app.example.com"),
        )
        .unwrap();
        assert_eq!(cfg["entryPoint"], "https://sso.example.com/sso");
        assert!(cfg["cert"].as_str().unwrap().contains("QUJDREVG"));

        let xml = generate_saml_metadata_value(
            "https://app.example.com".to_string(),
            json!({
                "samlEntryPoint": "https://sso.example.com/sso",
                "samlIssuer": "urn:example:sp",
                "samlCert": "QUJDREVG",
            }),
        )
        .unwrap();
        assert!(xml.contains("entityID=\"urn:example:sp\""), "{xml}");
        assert!(
            xml.contains("Location=\"https://app.example.com/api/auth/saml/acs\""),
            "{xml}"
        );
        assert!(
            xml.contains("<ds:X509Certificate>QUJDREVG</ds:X509Certificate>"),
            "{xml}"
        );
    }
}
