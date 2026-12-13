// Adapted from rust/*/tests/unit.rs (one module per former micro-crate).

mod cline_auth {
    // Typed unit tests for the Cline auth helpers.

    use openproxy_settings::cline_auth::{
        cline_access_token as access, cline_authorization_header as header,
    };

    #[test]
    fn empty_and_blank_tokens_yield_empty() {
        for t in ["", "   ", "\t\n "] {
            assert_eq!(access(t), "", "input {t:?}");
            assert_eq!(header(t), "", "input {t:?}");
        }
    }

    #[test]
    fn plain_token_is_trimmed() {
        assert_eq!(access("  tok_abc  "), "tok_abc");
        assert_eq!(header("  tok_abc  "), "Bearer tok_abc");
    }

    #[test]
    fn workos_prefix_passes_through_with_original_case() {
        assert_eq!(access("workos:abc"), "workos:abc");
        // Case-insensitive detection, but the returned token keeps its casing.
        assert_eq!(access("WORKOS:AbC"), "WORKOS:AbC");
        assert_eq!(access("  WorkOs:x  "), "WorkOs:x");
    }

    #[test]
    fn workos_jwt_gets_scheme_prefix() {
        // eyJ + base64url + '.' + base64url — a JWT header/payload pair.
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0";
        assert_eq!(access(jwt), format!("workos:{jwt}"));
        assert_eq!(header(jwt), format!("Bearer workos:{jwt}"));
        // Prefix match only — trailing junk is allowed, like the JS regex.
        assert!(access("eyJabc.def.extra").starts_with("workos:"));
    }

    #[test]
    fn non_jwt_eyj_strings_are_not_prefixed() {
        // Missing the '.' + second segment → not a WorkOS JWT.
        assert_eq!(access("eyJhbGciOiJIUzI1NiJ9"), "eyJhbGciOiJIUzI1NiJ9");
        assert_eq!(access("eyJabc."), "eyJabc."); // second segment empty → no match
    }

    #[test]
    fn header_wraps_normalized_token() {
        assert_eq!(header("workos:tok"), "Bearer workos:tok");
        assert_eq!(header("plain"), "Bearer plain");
    }
}

mod cline_envelope {
    // Typed unit tests for `unwrap_cline_envelope` covering the semantics of
    // `open-sse/shared/clineEnvelope.js` (see the JS wrapper, which delegates
    // to this crate).

    use openproxy_settings::cline_envelope::unwrap_cline_envelope;
    use serde_json::json;

    fn unwrap(body: serde_json::Value, provider: serde_json::Value) -> serde_json::Value {
        unwrap_cline_envelope(&body, &provider)
    }

    #[test]
    fn unwraps_only_for_opted_in_providers() {
        let inner = json!({"choices": []});
        let body = json!({"success": true, "data": inner});
        assert_eq!(unwrap(body.clone(), json!("cline")), inner);
        assert_eq!(unwrap(body.clone(), json!("clinepass")), inner);
        // alias and unknown providers pass through
        for p in ["cl", "deepseek", "__proto__", "constructor", ""] {
            assert_eq!(unwrap(body.clone(), json!(p)), body, "provider={p}");
        }
    }

    #[test]
    fn provider_to_property_key_coercion() {
        let inner = json!({"choices": []});
        let body = json!({"success": true, "data": inner});
        // Arrays stringify via join(","): ["cline"] -> "cline" opts in.
        assert_eq!(unwrap(body.clone(), json!(["cline"])), inner);
        assert_eq!(unwrap(body.clone(), json!(["cl", "ine"])), body);
        // Numbers/bools/objects never match the opt-in set.
        for p in [json!(1), json!(true), json!(null), json!({}), json!(["x"])] {
            assert_eq!(unwrap(body.clone(), p.clone()), body, "provider={p}");
        }
        // Falsy providers short-circuit before the lookup.
        for p in [json!(""), json!(0), json!(false), json!(null)] {
            assert_eq!(unwrap(body.clone(), p.clone()), body, "provider={p}");
        }
    }

    #[test]
    fn envelope_guards() {
        for b in [
            json!({"success": false, "data": {"usage": {}}}),
            json!({"success": "true", "data": {"usage": {}}}),
            json!({"success": 1, "data": {"usage": {}}}),
            json!({"success": true}),
            json!({"success": true, "data": null}),
            json!({"success": true, "data": []}),
            json!({"success": true, "data": "x"}),
            json!({"success": true, "data": 0}),
            json!({}),
            json!(null),
            json!(0),
            json!(""),
            json!([1, 2]),
        ] {
            assert_eq!(unwrap(b.clone(), json!("cline")), b, "{b}");
        }
        // data may itself be an empty object
        assert_eq!(
            unwrap(json!({"success": true, "data": {}}), json!("cline")),
            json!({})
        );
        // truthy non-object bodies still pass through (no success/data props)
        assert_eq!(unwrap(json!("x"), json!("cline")), json!("x"));
        assert_eq!(unwrap(json!(true), json!("cline")), json!(true));
    }
}

mod cline {
    // Expectations from `route.js:47`.

    use openproxy_settings::cline::has_9_router_config;
    use serde_json::json;

    #[test]
    fn openai_local_base_url_detected() {
        assert!(has_9_router_config(
            &json!({"actModeApiProvider": "openai", "openAiBaseUrl": "http://localhost:20128/v1"})
        ));
        assert!(has_9_router_config(
            &json!({"planModeApiProvider": "openai", "openAiBaseUrl": "http://127.0.0.1:20128"})
        ));
        assert!(!has_9_router_config(
            &json!({"actModeApiProvider": "anthropic", "openAiBaseUrl": "http://localhost:20128"})
        ));
        assert!(!has_9_router_config(
            &json!({"actModeApiProvider": "openai", "openAiBaseUrl": "https://api.openai.com"})
        ));
        assert!(!has_9_router_config(&json!(null)));
    }
}

mod copilot_models {
    // Typed domain tests for `expand_catalog`.

    use openproxy_settings::copilot_models::expand_catalog;
    use serde_json::{Value, json};

    fn expand(raw: Value) -> Vec<Value> {
        expand_catalog(&raw)
            .unwrap()
            .iter()
            .map(|m| m.to_value())
            .collect()
    }

    #[test]
    fn keeps_only_chat_capable_enabled_models() {
        let raw = json!([
            {"id": "a", "capabilities": {"type": "chat"}},
            {"id": "b", "capabilities": {"type": "embedding"}},
            {"id": "c"},
            {"id": "d", "capabilities": {"type": "chat"}, "policy": {"state": "disabled"}},
            {"id": "e", "capabilities": {"type": "chat"}, "policy": {"state": "enabled"}},
            {"id": "f", "capabilities": {"type": "chat"}, "policy": null},
            {"id": "g", "capabilities": {"type": "chat"}, "policy": 0},
            {"id": "h", "capabilities": {"type": "chat"}, "policy": "yes"},
            "not-an-object",
            42,
            null,
            [1, 2],
        ]);
        let out = expand(raw);
        let ids: Vec<&str> = out.iter().map(|m| m["id"].as_str().unwrap()).collect();
        // a: no policy → kept. d: disabled → dropped. e: enabled → kept.
        // f/g: falsy policy → kept. h: truthy non-object policy → state
        // undefined ≠ "enabled" → dropped. c/b: wrong/missing type → dropped.
        assert_eq!(ids, vec!["a", "e", "f", "g"]);
    }

    #[test]
    fn dedups_by_id_first_wins() {
        let raw = json!([
            {"id": "x", "name": "first", "capabilities": {"type": "chat"}},
            {"id": "x", "name": "second", "capabilities": {"type": "chat"}},
            {"id": "y", "capabilities": {"type": "chat"}},
        ]);
        let out = expand(raw);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["name"], json!("first"));
        // name falls back to id.
        assert_eq!(out[1]["name"], json!("y"));
    }

    #[test]
    fn dedup_same_value_zero_across_json_shapes() {
        let raw = json!([
            {"id": 1, "capabilities": {"type": "chat"}},
            {"id": 1.0, "capabilities": {"type": "chat"}},
            {"id": "1", "capabilities": {"type": "chat"}},
            {"id": true, "capabilities": {"type": "chat"}},
            {"id": {"a": 1}, "capabilities": {"type": "chat"}},
            {"id": {"a": 1}, "capabilities": {"type": "chat"}},
        ]);
        let out = expand(raw);
        // 1 and 1.0 are SameValueZero-equal → deduped; "1"/true distinct;
        // two structurally identical objects are distinct JS identities.
        // 6 entries − 1 numeric dup = 5.
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn falsy_ids_are_skipped() {
        let raw = json!([
            {"id": "", "capabilities": {"type": "chat"}},
            {"id": 0, "capabilities": {"type": "chat"}},
            {"id": false, "capabilities": {"type": "chat"}},
            {"id": null, "capabilities": {"type": "chat"}},
            {"capabilities": {"type": "chat"}},
            {"id": [], "capabilities": {"type": "chat"}},
        ]);
        // [] is truthy in JS — kept, name falls back to the array id.
        let out = expand(raw);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!([]));
        assert_eq!(out[0]["name"], json!([]));
    }

    #[test]
    fn name_uses_first_truthy() {
        let raw = json!([
            {"id": "a", "name": "", "capabilities": {"type": "chat"}},
            {"id": "b", "name": 0, "capabilities": {"type": "chat"}},
            {"id": "c", "name": "named", "capabilities": {"type": "chat"}},
        ]);
        let out = expand(raw);
        assert_eq!(out[0]["name"], json!("a"));
        assert_eq!(out[1]["name"], json!("b"));
        assert_eq!(out[2]["name"], json!("named"));
    }

    #[test]
    fn string_and_non_iterable_inputs() {
        // Strings iterate code points → all non-objects → empty result.
        assert!(expand_catalog(&json!("abc")).unwrap().is_empty());
        assert!(expand_catalog(&json!("")).unwrap().is_empty());
        // null/undefined-ish/bool/number/plain object → TypeError.
        for bad in [
            Value::Null,
            json!(true),
            json!(0),
            json!({}),
            json!({"a": 1}),
        ] {
            let err = expand_catalog(&bad).unwrap_err();
            assert_eq!(err, "TypeError: raw is not iterable");
        }
    }
}

mod copilot {
    // Expectations from `route.js:34,39`.

    use openproxy_settings::copilot::{get_9_router_entry, has_9_router_config};
    use serde_json::json;

    #[test]
    fn entry_lookup() {
        let cfg = json!([{"name": "Other"}, {"name": "9Router", "url": "http://localhost:20128"}]);
        assert!(has_9_router_config(&cfg));
        assert_eq!(
            get_9_router_entry(&cfg).unwrap()["url"],
            json!("http://localhost:20128")
        );
        assert!(!has_9_router_config(&json!([{"name": "Other"}])));
        assert!(!has_9_router_config(&json!({"name": "9Router"})));
        assert!(get_9_router_entry(&json!(null)).is_none());
    }
}

mod cowork {
    // Expectations from `route.js:156,182,261` + `coworkPlugins.js:26`.

    use openproxy_settings::cowork::{
        build_custom_entries, build_local_bridge_entries, has_9_router,
    };
    use serde_json::json;

    #[test]
    fn bridge_entry_for_browsermcp() {
        let out = build_local_bridge_entries(&json!(["browsermcp", "nope"]));
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["name"], json!("browsermcp"));
        assert_eq!(
            arr[0]["url"],
            json!("http://localhost:20128/api/mcp/browsermcp/sse")
        );
        assert_eq!(arr[0]["transport"], json!("sse"));
        assert_eq!(arr[0]["toolPolicy"]["browser_click"], json!("allow"));
        assert_eq!(
            arr[0]["toolPolicy"]["browsermcp-browser_click"],
            json!("allow")
        );
    }

    #[test]
    fn bridge_skips_non_array_and_unknown() {
        assert_eq!(build_local_bridge_entries(&json!("browsermcp")), json!([]));
        assert_eq!(build_local_bridge_entries(&json!(null)), json!([]));
        assert_eq!(build_local_bridge_entries(&json!(["unknown"])), json!([]));
    }

    #[test]
    fn custom_entries_default_transport() {
        let out = build_custom_entries(&json!([
            {"name": "mine", "url": "http://localhost:9999/mcp"},
            {"name": "bad"},
            {"url": "http://x"},
            {"name": "w", "url": "http://y", "transport": "http"}
        ]));
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["transport"], json!("sse"));
        assert_eq!(arr[0]["custom"], json!(true));
        assert_eq!(arr[1]["transport"], json!("http"));
        assert_eq!(build_custom_entries(&json!(null)), json!([]));
    }

    #[test]
    fn gateway_provider_detection() {
        assert!(has_9_router(
            &json!({"inferenceProvider": "gateway", "inferenceGatewayBaseUrl": "http://localhost:20128"})
        ));
        assert!(!has_9_router(
            &json!({"inferenceProvider": "anthropic", "inferenceGatewayBaseUrl": "http://localhost:20128"})
        ));
        assert!(!has_9_router(&json!({"inferenceProvider": "gateway"})));
        assert!(!has_9_router(&json!(null)));
    }
}

mod crush {
    // Expectations from `route.js:36` (crush uses `base_url`).

    use openproxy_settings::crush::has_9_router_config;
    use serde_json::json;

    #[test]
    fn provider_detection() {
        assert!(has_9_router_config(
            &json!({"providers": {"9router": {"base_url": "http://localhost:20128"}}})
        ));
        assert!(has_9_router_config(
            &json!({"providers": {"mine": {"base_url": "http://localhost:20128"}}})
        ));
        assert!(!has_9_router_config(
            &json!({"providers": {"mine": {"base_url": "https://api.openai.com"}}})
        ));
        assert!(!has_9_router_config(&json!({})));
    }
}

mod hermes_profiles {
    use openproxy_settings::hermes_profiles::{
        IDENTITY_FILES, error_body, has_identity_file, is_valid_profile_name,
    };
    use serde_json::json;

    #[test]
    fn name_regex() {
        assert!(is_valid_profile_name("a"));
        assert!(is_valid_profile_name("Abc-1_2"));
        assert!(!is_valid_profile_name(""));
        assert!(!is_valid_profile_name("-x"));
        assert!(!is_valid_profile_name("_x"));
        assert!(!is_valid_profile_name("a b"));
        assert!(!is_valid_profile_name(&"a".repeat(65)));
        assert!(is_valid_profile_name(&"a".repeat(64)));
    }

    #[test]
    fn identity_files() {
        assert_eq!(
            IDENTITY_FILES,
            [
                "config.yaml",
                ".env",
                "SOUL.md",
                "profile.yaml",
                "auth.json",
                "state.db"
            ]
        );
        assert!(has_identity_file(&["x".to_string(), ".env".to_string()]));
        assert!(!has_identity_file(&["x".to_string()]));
        assert_eq!(
            error_body(),
            json!({"error": "Failed to list hermes profiles"})
        );
    }
}

mod hermes {

    use openproxy_settings::hermes::{
        build_model_block, get_hermes_root, is_valid_profile_name, parse_model_block,
        upsert_delegation_block,
    };
    use serde_json::json;

    #[test]
    fn hermes_root_object_passthrough() {
        // Corpus row: getHermesRoot({a:b}) -> {a:b}
        assert_eq!(
            get_hermes_root(&json!({"a": "b"})).unwrap(),
            json!({"a": "b"})
        );
    }

    #[test]
    fn null_profile_name_invalid_and_parse_null() {
        // Corpus rows: isValidProfileName(null) -> false; parseModelBlock("x") -> null
        assert_eq!(is_valid_profile_name(&json!(null)).unwrap(), json!(false));
        assert_eq!(
            parse_model_block(&json!("x")).unwrap(),
            serde_json::Value::Null
        );
    }

    #[test]
    fn model_block_template() {
        // Corpus row: buildModelBlock({a:b}, true) -> template with [object Object]/true
        let out = build_model_block(&json!({"a": "b"}), &json!(true)).unwrap();
        let s = out.as_str().unwrap_or_default();
        assert!(s.starts_with("model:"), "out={s}");
        assert!(s.contains("[object Object]"), "out={s}");
    }

    #[test]
    fn upsert_delegation_nonstring_yaml_errors() {
        // Corpus row: upsertDelegationBlock([], {a:b}) -> "yaml.endsWith is not a function"
        let err = upsert_delegation_block(&json!([]), &json!({"a": "b"})).unwrap_err();
        assert!(err.contains("endsWith"), "err={err}");
    }
}

mod kilo {
    // Expectations from `route.js:47`.

    use openproxy_settings::kilo::has_9_router_config;
    use serde_json::json;

    #[test]
    fn entry_url_detection() {
        assert!(has_9_router_config(
            &json!({"openai-compatible": {"baseUrl": "http://localhost:20128/v1"}})
        ));
        assert!(has_9_router_config(
            &json!({"9router": {"baseURL": "http://127.0.0.1:20128"}})
        ));
        assert!(!has_9_router_config(
            &json!({"openai-compatible": {"baseUrl": "https://api.openai.com"}})
        ));
        assert!(!has_9_router_config(&json!({})));
        assert!(!has_9_router_config(&json!(null)));
    }
}

mod openclaw {
    // Expectations from `route.js:15,60`.

    use openproxy_settings::openclaw::{has_9_router_config, resolve_agent_model};
    use serde_json::json;

    #[test]
    fn provider_presence_and_model_resolution() {
        assert!(has_9_router_config(
            &json!({"models": {"providers": {"9router": {"models": []}}}})
        ));
        assert!(!has_9_router_config(&json!({"models": {"providers": {}}})));
        assert!(!has_9_router_config(&json!(null)));
        assert_eq!(resolve_agent_model(&json!("gpt-5")), "gpt-5");
        assert_eq!(
            resolve_agent_model(&json!({"primary": "9router/gpt-5"})),
            "9router/gpt-5"
        );
        assert_eq!(resolve_agent_model(&json!({})), "");
        assert_eq!(resolve_agent_model(&json!(42)), "");
    }
}

mod pi {
    // Expectations from `route.js:41` (pi uses `baseUrl`).

    use openproxy_settings::pi::has_9_router_config;
    use serde_json::json;

    #[test]
    fn provider_detection() {
        assert!(has_9_router_config(
            &json!({"providers": {"9router": {"baseUrl": "http://localhost:20128"}}})
        ));
        assert!(has_9_router_config(
            &json!({"providers": {"mine": {"baseUrl": "http://localhost:20128"}}})
        ));
        assert!(!has_9_router_config(
            &json!({"providers": {"mine": {"baseUrl": "https://api.openai.com"}}})
        ));
        assert!(!has_9_router_config(&json!({})));
    }
}
