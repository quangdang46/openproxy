//! Adapted from rust/*/tests/unit.rs (one module per former micro-crate), deduped.
//! api-forge-settings is byte-identical to api-cli-tools-codewhale-settings (same fns, same
//! assertions) and is covered by that module; it is not duplicated.
//! Renames from the merge: combos `combo_duplicate_error` -> `combo_duplicate_error_create`
//! / `combo_duplicate_error_update`; gitbook engine `t`/`get_navigation`/`is_valid_lang`/
//! `get_language` -> `*_typed`; search `parse_domain_filter` -> `parse_domain_filter_typed`;
//! grok `has_9_router_config` -> `grok_has_9_router_config`; xiaomi `success_body`/`error_body`
//! -> `xiaomi_success_body`/`xiaomi_error_body`; kiro `build_connection_payload`/`success_body`
//! -> `kiro_*`; pxpipe `error_body` -> `pxpipe_install_error_body`/`pxpipe_stop_error_body`;
//! mcp `error_body` -> `mcp_error_body`; version `success_body` ->
//! `version_shutdown_success_body`/`update_success_body`; shutdown `success_body` ->
//! `shutdown_success_body`; providers `port::` prefix dropped.
//! `compare_versions` takes owned `String`s and `normalize_search_response`
//! takes owned `Value`s in the merged crate (the source typed wrappers took
//! `&str`/`&Value`); test calls pass owned values, assertions unchanged.

// former micro-crate: api-antigravity-mitm-alias
mod api_antigravity_mitm_alias {
    use openproxy_http_api::settings::{
        aliases_body, dns_gate, fetch_error_body, filter_mappings, save_error_body,
        validate_put_input,
    };
    use serde_json::json;
    #[test]
    fn put_validation() {
        assert_eq!(validate_put_input(&json!({})).unwrap_err().0, 400);
        assert_eq!(
            validate_put_input(&json!({"tool": "claude"}))
                .unwrap_err()
                .0,
            400
        );
        // JS typeof null === "object": null mappings pass the gate.
        assert!(validate_put_input(&json!({"tool": "claude", "mappings": null})).is_ok());
        assert!(validate_put_input(&json!({"tool": "claude", "mappings": {}})).is_ok());
        assert_eq!(
            validate_put_input(&json!({"tool": "", "mappings": {}}))
                .unwrap_err()
                .0,
            400
        );
    }

    #[test]
    fn dns_gate_and_filter() {
        assert!(dns_gate("claude", &json!({"claude": true})).is_ok());
        assert_eq!(
            dns_gate("claude", &json!({})).unwrap_err().1,
            json!({"error": "DNS must be enabled for claude before editing model mappings"})
        );
        assert_eq!(
            filter_mappings(&json!({"opus": "  m1 ", "blank": "  ", "n": 3})),
            json!({"opus": "m1"})
        );
        assert_eq!(aliases_body(&json!({"a": 1})), json!({"aliases": {"a": 1}}));
        assert_eq!(fetch_error_body().0, 500);
        assert_eq!(
            save_error_body(),
            (500, json!({"error": "Failed to save aliases"}))
        );
    }
}

// former micro-crate: api-auth-oidc-start
mod api_auth_oidc_start {
    use openproxy_http_api::oauth_import::{
        START_COOKIES, cookie_options, error_redirect, get_public_origin, not_configured_redirect,
    };
    use serde_json::json;
    #[test]
    fn origin_priority() {
        assert_eq!(
            get_public_origin(Some("https://env/"), None, None, None, None, None, None).unwrap(),
            "https://env"
        );
        assert_eq!(
            get_public_origin(None, None, Some("https:"), None, Some("h"), None, None).unwrap(),
            "https://h"
        );
        assert_eq!(
            get_public_origin(None, None, None, None, None, Some("http://o/"), None).unwrap(),
            "http://o"
        );
        assert!(get_public_origin(None, None, None, None, None, None, None).is_none());
    }

    #[test]
    fn redirects_and_cookie() {
        assert_eq!(
            not_configured_redirect("http://o/"),
            "http://o/login?error=oidc_not_configured"
        );
        assert_eq!(
            error_redirect("http://o", Some("x y")),
            "http://o/login?error=x%20y"
        );
        assert_eq!(
            error_redirect("http://o", None),
            "http://o/login?error=oidc_start_failed"
        );
        assert_eq!(
            cookie_options(false),
            json!({"httpOnly": true, "secure": false, "sameSite": "lax", "path": "/", "maxAge": 600})
        );
        assert_eq!(
            START_COOKIES,
            ["oidc_state", "oidc_nonce", "oidc_code_verifier"]
        );
    }
}

// former micro-crate: api-cli-all-statuses
mod api_cli_all_statuses {
    use openproxy_http_api::providers::{STATUS_TOOL_IDS, from_entries};
    use serde_json::json;
    #[test]
    fn tool_ids_and_from_entries() {
        assert_eq!(STATUS_TOOL_IDS.len(), 19);
        assert_eq!(STATUS_TOOL_IDS[0], "claude");
        assert_eq!(STATUS_TOOL_IDS[18], "codewhale");
        let out = from_entries(&[
            ("a".into(), json!(1)),
            ("b".into(), json!(2)),
            ("a".into(), json!(3)),
        ]);
        assert_eq!(out["a"], json!(3));
        assert_eq!(out["b"], json!(2));
    }
}

// former micro-crate: api-cli-tools
mod api_cli_tools {
    use openproxy_http_api::providers::caller_key;
    #[test]
    fn caller_key_rules() {
        assert_eq!(caller_key(Some(" sk-real ")), Some("sk-real".to_string()));
        assert_eq!(caller_key(Some("sk_9router")), None);
        assert_eq!(caller_key(Some(" sk_9router ")), None);
        assert_eq!(caller_key(Some("  ")), None);
        assert_eq!(caller_key(None), None);
    }
}

// former micro-crate: api-cli-tools-codewhale-settings
mod api_cli_tools_codewhale_settings {
    use openproxy_http_api::providers::{has_9_router_config, normalize_base_url_v1};
    #[test]
    fn has_9router_config_detection() {
        assert!(!has_9_router_config(""));
        assert!(has_9_router_config("# config - managed by 9Router"));
        assert!(has_9_router_config(
            "base_url = \"http://localhost:20128/v1\""
        ));
        assert!(!has_9_router_config(
            "base_url = \"https://api.openai.com/v1\""
        ));
    }

    #[test]
    fn normalize_v1_suffix() {
        assert_eq!(
            normalize_base_url_v1("http://localhost:20128"),
            "http://localhost:20128/v1"
        );
        assert_eq!(
            normalize_base_url_v1("http://localhost:20128/v1"),
            "http://localhost:20128/v1"
        );
    }
}

// former micro-crate: api-cli-tools-grok-build-settings
mod api_cli_tools_grok_build_settings {
    use openproxy_http_api::providers::{explicit_context_window, grok_has_9_router_config};
    use serde_json::json;
    #[test]
    fn has_9router_config_from_settings_object() {
        assert!(grok_has_9_router_config(
            &json!({"model": {"base_url": "http://localhost:20128/v1"}})
        ));
        assert!(!grok_has_9_router_config(
            &json!({"model": {"base_url": ""}})
        ));
        assert!(!grok_has_9_router_config(&json!({})));
        assert!(!grok_has_9_router_config(&json!(null)));
    }

    #[test]
    fn explicit_context_window_branches() {
        assert_eq!(explicit_context_window(&json!(128000)), Some(128000));
        assert_eq!(explicit_context_window(&json!("64000")), Some(64000));
        assert_eq!(explicit_context_window(&json!(0)), None);
        assert_eq!(explicit_context_window(&json!(-5)), None);
        assert_eq!(explicit_context_window(&json!(null)), None);
    }
}

// former micro-crate: api-combos
mod api_combos {
    use openproxy_http_api::combos::{
        combo_duplicate_error_create, shape_create_combo, valid_combo_name, validate_combo_name,
    };
    use serde_json::json;
    #[test]
    fn name_regex() {
        // route.js:7 /^[a-zA-Z0-9_.\-]+$/
        assert!(valid_combo_name(&json!("a-B_c.d09")));
        assert!(!valid_combo_name(&json!("")));
        assert!(!valid_combo_name(&json!("a b")));
        assert!(!valid_combo_name(&json!("a/b")));
        assert!(!valid_combo_name(&json!("é")));
        // JS RegExp.test coerces via String(): String(42) = "42".
        assert!(valid_combo_name(&json!(42)));
        assert!(!valid_combo_name(&json!(null)));
    }

    #[test]
    fn post_validation_order() {
        // route.js:26 then :31.
        assert_eq!(
            validate_combo_name(&json!({})).unwrap()["error"],
            json!("Name is required")
        );
        assert_eq!(
            validate_combo_name(&json!({"name": ""})).unwrap()["error"],
            json!("Name is required")
        );
        assert_eq!(
            validate_combo_name(&json!({"name": "a b"})).unwrap()["error"],
            json!("Name can only contain letters, numbers, -, _ and .")
        );
        assert_eq!(validate_combo_name(&json!({"name": "ok-1"})), None);
    }

    #[test]
    fn duplicate_verdict() {
        // route.js:38
        assert_eq!(
            combo_duplicate_error_create(Some(&json!({"id": "1"}))).unwrap()["error"],
            json!("Combo name already exists")
        );
        assert_eq!(combo_duplicate_error_create(Some(&json!(null))), None);
        assert_eq!(combo_duplicate_error_create(None), None);
    }

    #[test]
    fn create_shaping_defaults() {
        // route.js:41 `models || []`, `kind || null`
        assert_eq!(
            shape_create_combo(&json!({"name": "c"})),
            json!({"name": "c", "models": [], "kind": null})
        );
        assert_eq!(
            shape_create_combo(&json!({"name": "c", "models": ["m"], "kind": "round-robin"})),
            json!({"name": "c", "models": ["m"], "kind": "round-robin"})
        );
        // Falsy models/kind fall back too (JS `||`).
        assert_eq!(
            shape_create_combo(&json!({"name": "c", "models": 0, "kind": ""}))["models"],
            json!([])
        );
        assert_eq!(
            shape_create_combo(&json!({"name": "c", "models": 0, "kind": ""}))["kind"],
            json!(null)
        );
    }
}

// former micro-crate: api-headroom-start
mod api_headroom_start {
    use openproxy_http_api::tooling::parse_port_from_url;
    #[test]
    fn port_extraction() {
        assert_eq!(parse_port_from_url("http://127.0.0.1:8787"), Some(8787));
        assert_eq!(
            parse_port_from_url("http://localhost:8787/proxy?x=1"),
            Some(8787)
        );
        assert_eq!(
            parse_port_from_url("http://user:pass@host:9000"),
            Some(9000)
        );
        assert_eq!(parse_port_from_url("http://[::1]:8080"), Some(8080));
        assert_eq!(parse_port_from_url("http://host"), None);
        assert_eq!(parse_port_from_url("http://host:0"), None);
        assert_eq!(parse_port_from_url("not a url"), None);
    }
}

// former micro-crate: api-health
mod api_health {
    use openproxy_http_api::health_version::{cors_headers, health_body, options_status};
    use serde_json::json;
    #[test]
    fn health_response_shape() {
        // route.js:10-14
        assert_eq!(health_body(), json!({"ok": true}));
        assert_eq!(options_status(), 204);
        let h = cors_headers();
        assert_eq!(h["Access-Control-Allow-Origin"], json!("*"));
        assert_eq!(h["Access-Control-Allow-Methods"], json!("GET, OPTIONS"));
    }
}

// former micro-crate: api-init
mod api_init {
    use openproxy_http_api::health_version::{initialized_body, initialized_status};
    #[test]
    fn init_response_shape() {
        // route.js:3: new Response("Initialized", { status: 200 })
        assert_eq!(initialized_body(), "Initialized");
        assert_eq!(initialized_status(), 200);
    }
}

// former micro-crate: api-keys
mod api_keys {
    use openproxy_http_api::keys::{shape_created_key, validate_create_key_name};
    use serde_json::json;
    #[test]
    fn name_required_on_falsy() {
        // route.js:24 `if (!name)`
        for body in [
            json!({}),
            json!({"name": null}),
            json!({"name": ""}),
            json!({"name": 0}),
            json!({"name": false}),
        ] {
            assert_eq!(
                validate_create_key_name(&body)["error"],
                json!("Name is required")
            );
        }
        assert_eq!(
            validate_create_key_name(&json!(null))["error"],
            json!("Name is required")
        );
    }

    #[test]
    fn truthy_name_passes_through_verbatim() {
        assert_eq!(
            validate_create_key_name(&json!({"name": "k1"}))["name"],
            json!("k1")
        );
        // JS truthiness: non-empty string / non-zero number / [] / {} are truthy.
        assert_eq!(
            validate_create_key_name(&json!({"name": 7}))["name"],
            json!(7)
        );
        assert_eq!(
            validate_create_key_name(&json!({"name": []}))["name"],
            json!([])
        );
        assert_eq!(
            validate_create_key_name(&json!({"name": {}}))["name"],
            json!({})
        );
    }

    #[test]
    fn created_key_shaping() {
        // route.js:32-37
        let out = shape_created_key(
            &json!({"key": "sk", "name": "n", "id": "1", "machineId": "m", "extra": true}),
        );
        assert_eq!(
            out,
            json!({"key": "sk", "name": "n", "id": "1", "machineId": "m"})
        );
        assert_eq!(shape_created_key(&json!({}))["key"], json!(null));
    }
}

// former micro-crate: api-keys-id
mod api_keys_id {
    use openproxy_http_api::keys::{key_not_found_error, shape_key_update};
    use serde_json::json;
    #[test]
    fn update_shaping_present_fields_only() {
        // route.js:33-34 `!== undefined` on each field independently.
        assert_eq!(shape_key_update(&json!({}), None), json!({}));
        assert_eq!(
            shape_key_update(&json!({"isActive": false}), None),
            json!({"isActive": false})
        );
        assert_eq!(
            shape_key_update(&json!({"isActive": true, "name": "x"}), None),
            json!({"isActive": true})
        );
        // null stands in for `undefined` in JSON: field skipped.
        assert_eq!(
            shape_key_update(&json!({"isActive": null}), None),
            json!({})
        );
        // isActive copied verbatim, no coercion (route.js:33).
        assert_eq!(
            shape_key_update(&json!({"isActive": 0}), None),
            json!({"isActive": 0})
        );
    }

    #[test]
    fn access_uses_prevalidated_value() {
        // route.js:37 `updateData.access = checked.value`.
        let body = json!({"access": {"restricted": true, "allow": ["a"]}});
        let checked = json!({"restricted": true, "allow": ["a"]});
        assert_eq!(
            shape_key_update(&body, Some(&checked)),
            json!({"access": checked})
        );
        // Without a checked value the field is left to the JS validator.
        assert_eq!(shape_key_update(&body, None), json!({}));
    }

    #[test]
    fn not_found_verdict() {
        // route.js:28,55 `if (!key)`
        assert_eq!(
            key_not_found_error(None).unwrap()["error"],
            json!("Key not found")
        );
        assert_eq!(
            key_not_found_error(Some(&json!(null))).unwrap()["error"],
            json!("Key not found")
        );
        assert_eq!(
            key_not_found_error(Some(&json!(""))).unwrap()["error"],
            json!("Key not found")
        );
        assert_eq!(key_not_found_error(Some(&json!({"id": "1"}))), None);
        assert_eq!(key_not_found_error(Some(&json!({"id": "1"}))), None);
    }
}

// former micro-crate: api-kiro-social-exchange
mod api_kiro_social_exchange {
    use openproxy_http_api::oauth_import::{
        kiro_build_connection_payload, kiro_success_body, validate_exchange_input,
    };
    use serde_json::{Value, json};
    #[test]
    fn validates_required_fields() {
        assert_eq!(
            validate_exchange_input(&json!({"code": "c"})),
            Err(json!({"error": "Missing required fields", "status": 400}))
        );
        assert_eq!(
            validate_exchange_input(&json!({"code": 0, "codeVerifier": "v", "provider": "google"})),
            Err(json!({"error": "Missing required fields", "status": 400}))
        );
        assert_eq!(
            validate_exchange_input(
                &json!({"code": "", "codeVerifier": "v", "provider": "google"})
            ),
            Err(json!({"error": "Missing required fields", "status": 400}))
        );
    }

    #[test]
    fn validates_provider() {
        assert_eq!(
            validate_exchange_input(&json!({"code": "c", "codeVerifier": "v", "provider": "x"})),
            Err(json!({"error": "Invalid provider", "status": 400}))
        );
        assert_eq!(
            validate_exchange_input(
                &json!({"code": "c", "codeVerifier": "v", "provider": "google"})
            ),
            Ok(json!({"code": "c", "codeVerifier": "v", "provider": "google"}))
        );
    }

    #[test]
    fn payload_shapes() {
        let td = json!({"accessToken": "a", "refreshToken": "r", "profileArn": "arn"});
        let p = kiro_build_connection_payload(&td, "github", Some("e@x"), 111);
        assert_eq!(p["providerSpecificData"]["provider"], "Github");
        assert_eq!(p["providerSpecificData"]["authMethod"], "github");
        assert_eq!(p["expiresAtMs"], 111);
        assert_eq!(
            kiro_success_body(&json!({"id": 7, "provider": "kiro", "email": "e@x"})),
            json!({"success": true, "connection": {"id": 7, "provider": "kiro", "email": "e@x"}})
        );
        let _: Value = p;
    }
}

// former micro-crate: api-mcp-plugin-message
mod api_mcp_plugin_message {
    use openproxy_http_api::tooling::{mcp_error_body, unknown_plugin_body};
    use serde_json::json;
    #[test]
    fn bodies() {
        assert_eq!(
            unknown_plugin_body("foo"),
            (404, json!({"error": "Unknown plugin: foo"}))
        );
        assert_eq!(
            mcp_error_body(Some("boom")),
            (500, json!({"error": "boom"}))
        );
        assert_eq!(mcp_error_body(None), (500, json!({"error": ""})));
    }
}

// former micro-crate: api-models
mod api_models {
    use openproxy_http_api::models::{
        alias_conflict, filter_custom, full_model, put_validation_error, routed_model, shape_custom,
    };
    use serde_json::{Map, json};
    #[test]
    fn model_strings() {
        // route.js:21-23
        assert_eq!(full_model("openai", "gpt-5"), "openai/gpt-5");
        assert_eq!(routed_model("oai", "gpt-5"), "oai/gpt-5");
    }

    #[test]
    fn custom_filter() {
        // route.js:51-55: truthy id, kind llm, not shadowed by seen sets.
        let custom = vec![
            json!({"id": "custom-1", "providerAlias": "oai"}),
            json!({"id": "tts-1", "providerAlias": "el", "kind": "tts"}),
            json!({"providerAlias": "oai"}),
            json!({"id": "", "providerAlias": "oai"}),
            json!({"id": "shadowed", "providerAlias": "oai"}),
            json!({"id": "by-type", "providerAlias": "ocg", "type": "llm"}),
        ];
        let seen_full = vec!["oai/shadowed".to_string()];
        let kept = filter_custom(&custom, &seen_full, &[]);
        let ids: Vec<&str> = kept.iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(ids, vec!["custom-1", "by-type"]);
        // seenRouted also shadows (route.js:53).
        let kept2 = filter_custom(&custom, &[], &["oai/custom-1".to_string()]);
        assert!(!kept2.iter().any(|m| m["id"] == "custom-1"));
    }

    #[test]
    fn shape_custom_row() {
        // route.js:56-76
        let m = json!({"id": "gpt-x", "providerAlias": "oai", "caps": {"vision": true}});
        let alias_to_id: Map<String, serde_json::Value> =
            [("oai".into(), json!("openai"))].into_iter().collect();
        let caps = json!({"vision": false, "contextWindow": 128000});
        let aliases: Map<String, serde_json::Value> = [("oai/gpt-x".into(), json!("My GPT"))]
            .into_iter()
            .collect();
        let (provider_id, shaped) = shape_custom(&m, &alias_to_id, &caps, &aliases);
        assert_eq!(provider_id, "openai"); // ALIAS_TO_ID (route.js:58)
        assert_eq!(shaped["fullModel"], json!("oai/gpt-x"));
        assert_eq!(shaped["routedModel"], json!("oai/gpt-x"));
        assert_eq!(shaped["name"], json!("gpt-x")); // m.name || m.id (route.js:63)
        assert_eq!(shaped["alias"], json!("My GPT"));
        assert_eq!(shaped["caps"]["vision"], json!(true)); // stored caps win (route.js:73)
        assert_eq!(shaped["caps"]["contextWindow"], json!(128000));
    }

    #[test]
    fn put_validation_and_conflict() {
        // route.js:91-104
        assert!(put_validation_error(&json!({"model": "a/b"})).is_some());
        assert!(put_validation_error(&json!({"model": "", "alias": "x"})).is_some());
        assert!(put_validation_error(&json!({"model": "a/b", "alias": "x"})).is_none());
        let aliases: Map<String, serde_json::Value> =
            [("a/b".into(), json!("x")), ("c/d".into(), json!("y"))]
                .into_iter()
                .collect();
        assert!(alias_conflict(&aliases, "c/d", "x")); // same alias, different model
        assert!(!alias_conflict(&aliases, "a/b", "x")); // same model re-set
    }
}

// former micro-crate: api-models-alias
mod api_models_alias {
    use openproxy_http_api::models::{
        shape_set_alias_response, validate_delete_alias, validate_set_alias,
    };
    use serde_json::json;
    #[test]
    fn put_requires_both_fields() {
        // route.js:23 `if (!model || !alias)`
        for body in [
            json!({}),
            json!({"model": "m"}),
            json!({"alias": "a"}),
            json!({"model": "", "alias": "a"}),
            json!({"model": "m", "alias": 0}),
        ] {
            assert_eq!(
                validate_set_alias(&body).unwrap()["error"],
                json!("Model and alias required")
            );
        }
        assert_eq!(
            validate_set_alias(&json!({"model": "m", "alias": "a"})),
            None
        );
    }

    #[test]
    fn put_response_shape() {
        // route.js:29
        assert_eq!(
            shape_set_alias_response(&json!({"model": "m", "alias": "a"})),
            json!({"success": true, "model": "m", "alias": "a"})
        );
    }

    #[test]
    fn delete_requires_alias_param() {
        // route.js:42 `if (!alias)`; searchParams.get yields string|null.
        assert_eq!(
            validate_delete_alias(None).unwrap()["error"],
            json!("Alias required")
        );
        assert_eq!(
            validate_delete_alias(Some(&json!(null))).unwrap()["error"],
            json!("Alias required")
        );
        assert_eq!(
            validate_delete_alias(Some(&json!(""))).unwrap()["error"],
            json!("Alias required")
        );
        assert_eq!(validate_delete_alias(Some(&json!("x"))), None);
    }
}

// former micro-crate: api-models-disabled
mod api_models_disabled {
    use openproxy_http_api::models::{
        shape_enable_ids, shape_get_disabled, validate_disable, validate_enable,
    };
    use serde_json::json;
    #[test]
    fn get_filtering_by_provider_alias() {
        // route.js:12 `all[providerAlias] || []`
        let all = json!({"pa": ["m1"], "pb": []});
        assert_eq!(shape_get_disabled(&all, Some("pa")), json!({"ids": ["m1"]}));
        assert_eq!(
            shape_get_disabled(&all, Some("missing")),
            json!({"ids": []})
        );
        // Absent/empty param (searchParams.get null or "") returns the whole map.
        assert_eq!(shape_get_disabled(&all, None), json!({"disabled": all}));
        assert_eq!(shape_get_disabled(&all, Some("")), json!({"disabled": all}));
    }

    #[test]
    fn post_validation() {
        // route.js:24 `if (!providerAlias || !Array.isArray(ids))`
        assert_eq!(
            validate_disable(&json!({"providerAlias": "pa", "ids": ["m"]})),
            None
        );
        assert_eq!(
            validate_disable(&json!({"providerAlias": "pa"})).unwrap()["error"],
            json!("providerAlias and ids[] required")
        );
        assert_eq!(
            validate_disable(&json!({"ids": []})).unwrap()["error"],
            json!("providerAlias and ids[] required")
        );
        assert_eq!(
            validate_disable(&json!({"providerAlias": "", "ids": []})).unwrap()["error"],
            json!("providerAlias and ids[] required")
        );
        assert_eq!(
            validate_disable(&json!({"providerAlias": "pa", "ids": "m"})).unwrap()["error"],
            json!("providerAlias and ids[] required")
        );
    }

    #[test]
    fn delete_validation_and_ids() {
        // route.js:41-44
        assert_eq!(
            validate_enable(None).unwrap()["error"],
            json!("providerAlias required")
        );
        assert_eq!(
            validate_enable(Some(&json!(""))).unwrap()["error"],
            json!("providerAlias required")
        );
        assert_eq!(validate_enable(Some(&json!("pa"))), None);
        assert_eq!(shape_enable_ids(Some("m1")), json!(["m1"]));
        assert_eq!(shape_enable_ids(Some("")), json!([]));
        assert_eq!(shape_enable_ids(None), json!([]));
    }
}

// former micro-crate: api-oauth-codex-bulk-import
mod api_oauth_codex_bulk_import {
    use openproxy_http_api::oauth_import::{bulk_results, normalize_accounts, shape_codex_account};
    use serde_json::json;
    #[test]
    fn shaping() {
        assert_eq!(normalize_accounts(&json!([{"a": 1}])).unwrap().len(), 1);
        assert_eq!(
            normalize_accounts(&json!({"accounts": [{"a": 1}]}))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(normalize_accounts(&json!({"a": 1})).unwrap().len(), 1);
        assert_eq!(
            normalize_accounts(&json!([])).unwrap_err(),
            "No accounts provided"
        );
        assert_eq!(
            normalize_accounts(&json!(null)).unwrap_err(),
            "No accounts provided"
        );

        assert_eq!(
            shape_codex_account(&json!(5), None, 0, "now").unwrap_err(),
            "Item is not an object"
        );
        assert_eq!(
            shape_codex_account(&json!({"x": 1}), None, 0, "now").unwrap_err(),
            "Missing accessToken"
        );

        let out = shape_codex_account(
            &json!({"id": 1, "provider": "p", "accessToken": "tok", "expiresIn": 60}),
            None,
            1_000,
            "2026-01-01T00:00:00.000Z",
        )
        .unwrap();
        assert!(out.get("id").is_none());
        assert_eq!(out["testStatus"], json!("active"));
        assert_eq!(out["isActive"], json!(true));
        assert_eq!(out["expiresAtMs"], json!(61_000));
        assert_eq!(out["lastRefreshAt"], json!("2026-01-01T00:00:00.000Z"));

        // JWT backfill (:82-91)
        let info = json!({"email": "e@x", "chatgptAccountId": "acc", "chatgptPlanType": "plus"});
        let out =
            shape_codex_account(&json!({"accessToken": "tok"}), Some(&info), 0, "now").unwrap();
        assert_eq!(out["email"], json!("e@x"));
        assert_eq!(
            out["providerSpecificData"]["chatgptAccountId"],
            json!("acc")
        );
        assert_eq!(
            out["providerSpecificData"]["chatgptPlanType"],
            json!("plus")
        );

        // existing testStatus/isActive preserved (:102-103 undefined-only defaults)
        let out = shape_codex_account(
            &json!({"accessToken": "t", "testStatus": "error", "isActive": false, "lastRefreshAt": "keep"}),
            None, 0, "now",
        )
        .unwrap();
        assert_eq!(out["testStatus"], json!("error"));
        assert_eq!(out["isActive"], json!(false));
        assert_eq!(out["lastRefreshAt"], json!("keep"));

        let out = bulk_results(&[Ok(json!({"id": "c1"})), Err("Missing accessToken".into())]);
        assert_eq!(
            out,
            json!({"success": 1, "failed": 1, "results": [
                {"index": 0, "ok": true, "id": "c1"},
                {"index": 1, "ok": false, "error": "Missing accessToken"},
            ]})
        );
    }
}

// former micro-crate: api-oauth-cursor-import
mod api_oauth_cursor_import {
    use openproxy_http_api::oauth_import::{instructions_body, validate_import_input};
    use serde_json::json;
    #[test]
    fn validation_and_instructions() {
        assert_eq!(
            validate_import_input(&json!({})).unwrap_err(),
            json!({"error": "Access token is required", "status": 400})
        );
        assert_eq!(
            validate_import_input(&json!({"accessToken": "t"})).unwrap_err(),
            json!({"error": "Machine ID is required", "status": 400})
        );
        assert_eq!(
            validate_import_input(&json!({"accessToken": 1, "machineId": "m"})).unwrap_err(),
            json!({"error": "Access token is required", "status": 400})
        );
        let (tok, mid) =
            validate_import_input(&json!({"accessToken": " t ", "machineId": " m "})).unwrap();
        assert_eq!((tok.as_str(), mid.as_str()), ("t", "m"));

        let body = instructions_body(&json!("do it"));
        assert_eq!(body["provider"], json!("cursor"));
        assert_eq!(body["method"], json!("import_token"));
        assert_eq!(body["instructions"], json!("do it"));
        assert_eq!(body["requiredFields"][0]["name"], json!("accessToken"));
        assert_eq!(body["requiredFields"][1]["type"], json!("text"));
    }
}

// former micro-crate: api-oauth-xiaomi-mimo-login-start
mod api_oauth_xiaomi_mimo_login_start {
    use openproxy_http_api::oauth_import::{
        LOCAL_PROXY_PORTS, SESSION_COOKIE, SESSION_TTL_MS, mask_egress, select_egress,
        select_region, session_cookie_options, unexpected_login_body, unexpected_me_body,
        xiaomi_error_body, xiaomi_success_body,
    };
    use serde_json::json;
    #[test]
    fn region_and_egress() {
        assert_eq!(select_region(Some("SGP")), "sgp");
        assert_eq!(select_region(Some("xx")), "cn");
        assert_eq!(select_region(None), "cn");
        assert_eq!(
            select_egress("cn", Some("http://127.0.0.1:7890")),
            (None, "direct")
        );
        assert_eq!(
            select_egress("sgp", Some("http://127.0.0.1:7890")),
            (Some("http://127.0.0.1:7890".to_string()), "local-probe")
        );
        assert_eq!(select_egress("sgp", None), (None, "direct"));
    }

    #[test]
    fn masking_and_bodies() {
        assert_eq!(
            mask_egress(Some("http://user:pass@127.0.0.1:7890")),
            "http://***@127.0.0.1:7890"
        );
        assert_eq!(
            mask_egress(Some("http://127.0.0.1:7890")),
            "http://127.0.0.1:7890"
        );
        assert_eq!(mask_egress(None), "");
        assert_eq!(
            unexpected_me_body(502).1["error"],
            "Unexpected me response (502) \u{2014} no account redirect"
        );
        assert_eq!(
            unexpected_login_body(500).1["error"],
            "Unexpected serviceLogin response (500)"
        );
        assert_eq!(
            xiaomi_success_body("st", "/p", "cn"),
            json!({"success": true, "state": "st", "pageUrl": "/p", "region": "cn"})
        );
        assert_eq!(
            session_cookie_options(),
            json!({"path": "/", "httpOnly": true, "sameSite": "lax", "maxAge": 900})
        );
        assert_eq!(
            xiaomi_error_body(None),
            (500, json!({"error": "login start failed"}))
        );
        assert_eq!(SESSION_COOKIE, "9r_mimo_login");
        assert_eq!(SESSION_TTL_MS, 900_000);
        assert_eq!(LOCAL_PROXY_PORTS.len(), 8);
    }
}

// former micro-crate: api-oauth-zed-import
mod api_oauth_zed_import {
    use openproxy_http_api::oauth_import::normalize_import_input;
    use serde_json::json;
    #[test]
    fn input_shaping() {
        let out = normalize_import_input(&json!({"accessToken": " tok ", "userId": 42}), "uuid-1");
        assert_eq!(out["accessToken"], json!("tok"));
        assert_eq!(out["userId"], json!("42"));
        assert_eq!(out["systemId"], json!("uuid-1"));
        let out2 = normalize_import_input(
            &json!({"accessToken": 1, "userId": " u ", "systemId": " sys "}),
            "uuid-1",
        );
        assert_eq!(out2["accessToken"], json!(""));
        assert_eq!(out2["userId"], json!("u"));
        assert_eq!(out2["systemId"], json!("sys"));
    }
}

// former micro-crate: api-providers
mod api_providers {
    use openproxy_http_api::providers::{
        normalize_proxy_config, normalize_proxy_pool_id, proxy_pool_sentinel,
    };
    use serde_json::json;
    #[test]
    fn proxy_config_normalisation() {
        assert_eq!(
            normalize_proxy_config(&json!(null)),
            json!({"connectionProxyEnabled": false, "connectionProxyUrl": "", "connectionNoProxy": ""})
        );
        let on = normalize_proxy_config(
            &json!({"connectionProxyEnabled": true, "connectionProxyUrl": " http://p:8080 "}),
        );
        assert_eq!(on["connectionProxyUrl"], json!("http://p:8080"));
        let bad = normalize_proxy_config(&json!({"connectionProxyEnabled": true}));
        assert_eq!(
            bad["error"],
            json!("Connection proxy URL is required when connection proxy is enabled")
        );
        // Only strict `true` enables (JS `=== true`).
        let truthy =
            normalize_proxy_config(&json!({"connectionProxyEnabled": 1, "connectionNoProxy": "x"}));
        assert_eq!(truthy["connectionProxyEnabled"], json!(false));
        assert_eq!(truthy["connectionNoProxy"], json!("x"));
    }

    #[test]
    fn pool_id_sentinels_and_trim() {
        assert_eq!(proxy_pool_sentinel(None), Some(json!(null)));
        assert_eq!(
            proxy_pool_sentinel(Some(&json!("__none__"))),
            Some(json!(null))
        );
        assert_eq!(
            normalize_proxy_pool_id(Some(&json!("  pool-1 "))),
            Some("pool-1".to_string())
        );
        assert_eq!(normalize_proxy_pool_id(Some(&json!("   "))), None);
        assert_eq!(
            normalize_proxy_pool_id(Some(&json!(42))),
            Some("42".to_string())
        );
        assert_eq!(normalize_proxy_pool_id(None), None);
    }
}

// former micro-crate: api-providers-client
mod api_providers_client {
    use openproxy_http_api::providers::{
        is_usage_eligible, mask_name, parse_positive_int, sanitize, sort_connections,
    };
    use serde_json::json;
    #[test]
    fn mask_long_token_names() {
        let long_token = format!("key-{}-end", "a".repeat(32));
        assert_eq!(mask_name(&json!(long_token)), json!("key-aaaa***"));
        assert_eq!(
            mask_name(&json!("short name here!")),
            json!("short name here!")
        );
        assert_eq!(mask_name(&json!(42)), json!(42));
        // >16 chars but no 32-char run stays visible.
        let spaced = "word ".repeat(6);
        assert_eq!(mask_name(&json!(spaced.trim())), json!(spaced.trim()));
    }

    #[test]
    fn sanitize_whitelists_fields() {
        let c = json!({
            "id": "c1", "provider": "openai", "name": "My Key",
            "apiKey": "secret", "providerSpecificData": {"baseUrl": "http://x", "apiKey": "no"}
        });
        let out = sanitize(&c);
        assert_eq!(out["id"], json!("c1"));
        assert!(out.get("apiKey").is_none());
        assert_eq!(out["providerSpecificData"]["baseUrl"], json!("http://x"));
        assert!(out["providerSpecificData"].get("apiKey").is_none());
    }

    #[test]
    fn parse_positive_int_rules() {
        assert_eq!(parse_positive_int(Some(&json!("12abc")), 1), 12);
        assert_eq!(parse_positive_int(Some(&json!(" 7 ")), 1), 7);
        assert_eq!(parse_positive_int(Some(&json!("-3")), 1), 1);
        assert_eq!(parse_positive_int(Some(&json!("0")), 9), 9);
        assert_eq!(parse_positive_int(Some(&json!("x")), 9), 9);
        assert_eq!(parse_positive_int(Some(&json!(5)), 9), 5);
        assert_eq!(parse_positive_int(None, 3), 3);
    }

    #[test]
    fn sort_by_priority_then_provider() {
        let list = vec![
            json!({"provider": "b-prov"}),
            json!({"provider": "a-prov", "priority": 2}),
            json!({"provider": "c-prov", "priority": 1}),
        ];
        let out = sort_connections(&list, "priority", &[]);
        assert_eq!(out[0]["provider"], json!("c-prov"));
        assert_eq!(out[1]["provider"], json!("a-prov"));
        assert_eq!(out[2]["provider"], json!("b-prov"));
        // JS: indexOf miss = -1, so unlisted providers sort first.
        let by_provider = sort_connections(&list, "provider", &["c-prov", "a-prov"]);
        assert_eq!(by_provider[0]["provider"], json!("b-prov"));
        assert_eq!(by_provider[1]["provider"], json!("c-prov"));
        assert_eq!(by_provider[2]["provider"], json!("a-prov"));
    }

    #[test]
    fn usage_eligibility() {
        let supported = &["openai", "claude"];
        let apikey = &["claude"];
        assert!(is_usage_eligible(
            &json!({"provider": "openai", "authType": "oauth"}),
            supported,
            apikey
        ));
        assert!(is_usage_eligible(
            &json!({"provider": "claude", "authType": "apikey"}),
            supported,
            apikey
        ));
        assert!(is_usage_eligible(
            &json!({"provider": "openai", "authType": "mcode-lease"}),
            supported,
            apikey
        ));
        assert!(!is_usage_eligible(
            &json!({"provider": "openai", "authType": "apikey"}),
            supported,
            apikey
        ));
        assert!(!is_usage_eligible(
            &json!({"provider": "other", "authType": "oauth"}),
            supported,
            apikey
        ));
    }
}

// former micro-crate: api-pxpipe-install
mod api_pxpipe_install {
    use openproxy_http_api::tooling::{
        INSTALL_TIMEOUT_MS, MAX_DURATION_SECS, PXPIPE_PACKAGE, install_body,
        pxpipe_install_error_body,
    };
    use serde_json::json;
    #[test]
    fn constants_and_bodies() {
        assert_eq!(PXPIPE_PACKAGE, "pxpipe-proxy");
        assert_eq!(INSTALL_TIMEOUT_MS, 300_000);
        assert_eq!(MAX_DURATION_SECS, 300);
        assert_eq!(
            install_body(
                &json!({"installed": true, "version": "1.0"}),
                &json!({"healthy": true})
            ),
            json!({"installed": true, "version": "1.0", "health": {"healthy": true}})
        );
        assert_eq!(
            pxpipe_install_error_body("npm missing", Some("NPM_NOT_FOUND")),
            (
                500,
                json!({"error": "npm missing", "code": "NPM_NOT_FOUND"})
            )
        );
    }
}

// former micro-crate: api-pxpipe-logs
mod api_pxpipe_logs {
    use openproxy_http_api::tooling::{logs_envelope, parse_limit};
    use serde_json::json;
    #[test]
    fn limit_rules() {
        assert_eq!(parse_limit(None), 100.0);
        assert_eq!(parse_limit(Some("abc")), 100.0);
        assert_eq!(parse_limit(Some("0")), 100.0);
        assert_eq!(parse_limit(Some("50")), 50.0);
        assert_eq!(parse_limit(Some("9999")), 500.0);
        assert_eq!(parse_limit(Some("-5")), -5.0);
    }

    #[test]
    fn envelope_reverses() {
        let out = logs_envelope("tail", &[json!(1), json!(2), json!(3)]);
        assert_eq!(out["installLog"], json!("tail"));
        assert_eq!(out["events"], json!([3, 2, 1]));
    }
}

// former micro-crate: api-pxpipe-stop
mod api_pxpipe_stop {
    use openproxy_http_api::tooling::{pxpipe_stop_error_body, stop_body};
    use serde_json::json;
    #[test]
    fn overlay() {
        assert_eq!(
            stop_body(true, &json!({"running": false, "mode": "library"})),
            json!({"stopped": true, "running": false, "mode": "library"})
        );
        assert_eq!(
            pxpipe_stop_error_body("nope"),
            (500, json!({"error": "nope"}))
        );
    }
}

// former micro-crate: api-shutdown
mod api_shutdown {
    use openproxy_http_api::health_version::{shutdown_gate, shutdown_success_body};
    use serde_json::json;
    #[test]
    fn production_banned() {
        let (s, b) = shutdown_gate("production", Some("k"), Some("Bearer k")).unwrap_err();
        assert_eq!(s, 403);
        assert_eq!(
            b,
            json!({"success": false, "message": "Not allowed in production"})
        );
    }

    #[test]
    fn secret_required() {
        assert_eq!(shutdown_gate("development", None, None).unwrap_err().0, 401);
        assert_eq!(
            shutdown_gate("development", Some("k"), Some("Bearer wrong"))
                .unwrap_err()
                .0,
            401
        );
        assert!(shutdown_gate("development", Some("k"), Some("Bearer k")).is_ok());
        assert_eq!(
            shutdown_success_body(),
            json!({"success": true, "message": "Shutting down..."})
        );
    }
}

// former micro-crate: api-v1-api-chat
mod api_v1_api_chat {
    use openproxy_http_api::v1::cors_headers_chat as cors_headers;
    use serde_json::json;
    #[test]
    fn cors_headers_pinned() {
        assert_eq!(
            cors_headers(),
            json!({
                "Access-Control-Allow-Origin": "*",
                "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
                "Access-Control-Allow-Headers": "*",
            })
        );
    }
}

// former micro-crate: api-v1-responses
mod api_v1_responses {
    use openproxy_http_api::v1::cors_headers_responses as cors_headers;
    use serde_json::json;
    #[test]
    fn cors_headers_pinned() {
        assert_eq!(
            cors_headers(),
            json!({
                "Access-Control-Allow-Origin": "*",
                "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
                "Access-Control-Allow-Headers": "*",
            })
        );
    }
}

// former micro-crate: api-v1-search
mod api_v1_search {
    use openproxy_http_api::search::cors_headers;
    use serde_json::json;
    #[test]
    fn cors_headers_pinned() {
        assert_eq!(
            cors_headers(),
            json!({
                "Access-Control-Allow-Origin": "*",
                "Access-Control-Allow-Methods": "POST, OPTIONS",
                "Access-Control-Allow-Headers": "*",
            })
        );
    }
}

// former micro-crate: api-v1-videos-edits
mod api_v1_videos_edits {
    use openproxy_http_api::v1::cors_headers_videos_edits as cors_headers;
    use serde_json::json;
    #[test]
    fn cors_headers_pinned() {
        assert_eq!(
            cors_headers(),
            json!({
                "Access-Control-Allow-Origin": "*",
                "Access-Control-Allow-Methods": "POST, OPTIONS",
                "Access-Control-Allow-Headers": "*",
            })
        );
    }
}

// former micro-crate: combos-id
mod combos_id {
    use openproxy_http_api::combos::{
        combo_duplicate_error_update, delete_reset_name, rotation_reset_names, valid_combo_name,
        validate_update_name,
    };
    use serde_json::json;
    #[test]
    fn name_regex() {
        assert!(valid_combo_name(&json!("a-B_c.d09")));
        assert!(!valid_combo_name(&json!("a b")));
        assert!(valid_combo_name(&json!(42)));
    }

    #[test]
    fn update_name_checked_only_when_truthy() {
        // route.js:32 `if (body.name)`
        assert_eq!(validate_update_name(&json!({})), None);
        assert_eq!(validate_update_name(&json!({"name": ""})), None);
        assert_eq!(
            validate_update_name(&json!({"name": "a b"})).unwrap()["error"],
            json!("Name can only contain letters, numbers, -, _ and .")
        );
        assert_eq!(validate_update_name(&json!({"name": "ok"})), None);
    }

    #[test]
    fn duplicate_excludes_self() {
        // route.js:39 `existing && existing.id !== id`
        let existing = json!({"id": "7", "name": "c"});
        assert_eq!(
            combo_duplicate_error_update(Some(&existing), &json!("8")).unwrap()["error"],
            json!("Combo name already exists")
        );
        assert_eq!(
            combo_duplicate_error_update(Some(&existing), &json!("7")),
            None
        );
        assert_eq!(
            combo_duplicate_error_update(Some(&json!(null)), &json!("7")),
            None
        );
        assert_eq!(combo_duplicate_error_update(None, &json!("7")), None);
    }

    #[test]
    fn rotation_reset_selection() {
        // route.js:53-54
        let prev = json!({"name": "old"});
        assert_eq!(
            rotation_reset_names(Some(&prev), &json!({"name": "new"})),
            vec![json!("old"), json!("new")]
        );
        assert_eq!(
            rotation_reset_names(Some(&prev), &json!({"name": "old"})),
            vec![json!("old")]
        );
        assert_eq!(
            rotation_reset_names(Some(&json!({"name": ""})), &json!({"name": "new"})),
            vec![json!("new")]
        );
        assert_eq!(
            rotation_reset_names(None, &json!({})),
            Vec::<serde_json::Value>::new()
        );
        // route.js:74
        assert_eq!(delete_reset_name(Some(&prev)), Some(json!("old")));
        assert_eq!(delete_reset_name(Some(&json!({"name": ""}))), None);
        assert_eq!(delete_reset_name(None), None);
    }
}

// former micro-crate: gitbook-constants
mod gitbook_constants {
    use openproxy_http_api::gitbook::{
        LANGUAGES, Language, get_language_typed, get_navigation_typed, is_valid_lang_typed, t_typed,
    };
    use serde_json::json;
    #[test]
    fn t_translation_and_fallback() {
        // Known translation key in English.
        assert_eq!(
            t_typed(&json!("vi"), &json!("quickStart")),
            json!("Bắt đầu nhanh")
        );
        // Unknown lang falls back to English.
        assert_eq!(
            t_typed(&json!("xx"), &json!("quickStart")),
            json!("Quick Start")
        );
        // Unknown key returns the key verbatim — any JSON type.
        assert_eq!(t_typed(&json!("en"), &json!("nope")), json!("nope"));
        assert_eq!(t_typed(&json!("en"), &json!(0)), json!(0));
        assert_eq!(t_typed(&json!("en"), &json!(null)), json!(null));
    }

    #[test]
    fn t_property_key_coercion() {
        // Array lang coerces via join → "en" is not reachable this way, but
        // a single-element array ["en"] joins to "en".
        assert_eq!(t_typed(&json!(["en"]), &json!("faq")), json!("FAQ"));
        // Number/bool keys stringify before lookup, then return verbatim.
        assert_eq!(t_typed(&json!("en"), &json!(true)), json!(true));
    }

    #[test]
    fn navigation_shape() {
        let nav = get_navigation_typed(&json!("ja"));
        assert_eq!(nav.len(), 6);
        assert_eq!(nav[0].key, "gettingStarted");
        assert_eq!(nav[0].title, "はじめに");
        assert_eq!(nav[0].items.len(), 3);
        assert_eq!(nav[0].items[0].key, "introduction");
        assert_eq!(nav[0].items[0].slug, "");
        assert_eq!(nav[0].items[1].slug, "getting-started/quick-start");
        // Unknown lang → English titles.
        let en = get_navigation_typed(&json!("zz"));
        assert_eq!(en[0].title, "Getting Started");
    }

    #[test]
    fn valid_lang_strict() {
        for code in ["en", "vi", "zh-CN", "es", "ja"] {
            assert!(is_valid_lang_typed(&json!(code)), "{code}");
        }
        for code in ["EN", "en-US", "x", "", "en "] {
            assert!(!is_valid_lang_typed(&json!(code)), "{code}");
        }
        // SameValueZero: no coercion — numbers/objects never match.
        assert!(!is_valid_lang_typed(&json!(0)));
        assert!(!is_valid_lang_typed(&json!({"a": "en"})));
        assert!(!is_valid_lang_typed(&json!(null)));
    }

    #[test]
    fn language_lookup() {
        let vi = get_language_typed(&json!("vi"));
        assert_eq!(
            vi,
            Language {
                code: "vi",
                name: "Vietnamese",
                native: "Tiếng Việt",
                flag: "🇻🇳"
            }
        );
        // Fallback to first (en) for unknown and non-string codes.
        assert_eq!(get_language_typed(&json!("zz")).code, "en");
        assert_eq!(get_language_typed(&json!(0)).code, "en");
        assert_eq!(LANGUAGES.len(), 5);
    }
}

// former micro-crate: gitbook-content
mod gitbook_content {
    use openproxy_http_api::gitbook::{DEFAULT_LANG, resolve_lang, slug_of, slug_path, slugs_from};
    use serde_json::json;
    #[test]
    fn lang_and_slugs() {
        assert_eq!(DEFAULT_LANG, "en");
        assert_eq!(resolve_lang(&json!("vi"), true), "vi");
        assert_eq!(resolve_lang(&json!("vi"), false), "en");
        assert_eq!(resolve_lang(&json!(null), true), "en");
    }

    #[test]
    fn slug_shaping() {
        assert_eq!(slug_of("index.md"), None);
        assert_eq!(
            slug_of("guide/start.md"),
            Some(vec!["guide".to_string(), "start".to_string()])
        );
        assert_eq!(slug_of("notes.txt"), None);
        let paths: Vec<String> = ["index.md", "a/b.md", "c.txt", "d.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(slugs_from(&paths), vec![json!(["a", "b"]), json!(["d"])]);
        assert_eq!(slug_path(&json!(["x", "y"])), "x/y");
        assert_eq!(slug_path(&json!("x/y")), "x/y");
    }
}

// former micro-crate: i18n
mod i18n {
    use openproxy_http_api::i18n::{
        DEFAULT_LOCALE, LOCALE_NAMES, LOCALES, is_supported_locale, normalize_locale,
    };
    #[test]
    fn zh_aliases() {
        assert_eq!(normalize_locale("zh"), "zh-CN");
        assert_eq!(normalize_locale("zh-CN"), "zh-CN");
        // "zh" is NOT a supported locale even though normalize accepts it.
        assert!(!is_supported_locale("zh"));
        assert!(is_supported_locale("zh-CN"));
    }

    #[test]
    fn supported_tags_pass_through() {
        for tag in LOCALES {
            assert_eq!(normalize_locale(tag), *tag, "{tag}");
            assert!(is_supported_locale(tag), "{tag}");
        }
    }

    #[test]
    fn unsupported_falls_back_to_en() {
        for tag in ["x", "", "EN", "en-US", "zh-TW ", "jp", "zh-HK"] {
            assert_eq!(normalize_locale(tag), DEFAULT_LOCALE, "{tag}");
            assert!(!is_supported_locale(tag), "{tag}");
        }
    }

    #[test]
    fn data_tables_are_consistent() {
        assert_eq!(LOCALES.len(), 35);
        assert_eq!(LOCALE_NAMES.len(), LOCALES.len());
        for (tag, _) in LOCALE_NAMES {
            assert!(LOCALES.contains(tag), "name without locale: {tag}");
        }
    }
}

// former micro-crate: search-handlers
mod search_handlers {
    use openproxy_http_api::search::{
        DomainFilter, normalize_search_response, parse_domain_filter_typed, to_page_number,
    };
    use serde_json::{Value, json};
    #[test]
    fn domain_filter_splits_includes_and_excludes() {
        let f = parse_domain_filter_typed(Some(vec![
            "example.com".into(),
            "-ads.example.com".into(),
            "ns:key.path".into(),
            "-".into(),
        ]))
        .unwrap();
        assert_eq!(
            f,
            DomainFilter {
                includes: vec!["example.com".into(), "ns:key.path".into()],
                excludes: vec!["ads.example.com".into(), String::new()],
            }
        );
    }

    #[test]
    fn domain_filter_empty_inputs() {
        for input in [None, Some(vec![])] {
            let f = parse_domain_filter_typed(input).unwrap();
            assert_eq!(f, DomainFilter::default());
        }
    }

    #[test]
    fn page_number_math() {
        assert_eq!(to_page_number(Some(10.0), 42.0).unwrap(), Some(1.0));
        assert_eq!(to_page_number(Some(1000.0), 1000.0).unwrap(), Some(2.0));
        assert_eq!(to_page_number(Some(0.0), 10.0).unwrap(), None);
        assert_eq!(to_page_number(None, 10.0).unwrap(), None);
        assert_eq!(to_page_number(Some(5.0), 0.0).unwrap(), None);
        assert_eq!(to_page_number(Some(5.0), -3.0).unwrap(), None);
        // NaN offset: `NaN <= 0` is false in IEEE, so it flows into the
        // computation and yields NaN — matching JS.
        let nan = to_page_number(Some(f64::NAN), 10.0).unwrap().unwrap();
        assert!(nan.is_nan());
    }

    #[test]
    fn normalize_search_response_unknown_provider_is_empty() {
        let out =
            normalize_search_response(Value::Null, json!({}), json!("q"), json!("web")).unwrap();
        assert_eq!(out, json!({"results": [], "totalResults": null}));
    }
}

// former micro-crate: tags-api
mod tags_api {
    use openproxy_http_api::tags::{cors_headers, get_body, get_headers};
    use serde_json::json;
    #[test]
    fn cors_headers_match_route() {
        // route.js:3-7
        let h = cors_headers();
        assert_eq!(h["Access-Control-Allow-Origin"], json!("*"));
        assert_eq!(h["Access-Control-Allow-Methods"], json!("GET, OPTIONS"));
        assert_eq!(h["Access-Control-Allow-Headers"], json!("*"));
    }

    #[test]
    fn get_body_is_stringified_models() {
        // route.js:14: JSON.stringify(ollamaModels)
        assert_eq!(get_body(&json!({"models": []})), "{\"models\":[]}");
        // route.js:15: Content-Type merged with CORS_HEADERS
        let h = get_headers();
        assert_eq!(h["Content-Type"], json!("application/json"));
        assert_eq!(h["Access-Control-Allow-Origin"], json!("*"));
    }
}

// former micro-crate: version-route
mod version_route {
    use openproxy_http_api::health_version::compare_versions;
    #[test]
    fn numeric_component_compare() {
        assert_eq!(compare_versions("1.2.3".into(), "1.2.4".into()), -1);
        assert_eq!(compare_versions("1.2.4".into(), "1.2.3".into()), 1);
        assert_eq!(compare_versions("2.0.0".into(), "1.9.9".into()), 1);
        assert_eq!(compare_versions("1.0.0".into(), "1.0.0".into()), 0);
        // Only the first three components participate.
        assert_eq!(compare_versions("1.0.0.9".into(), "1.0.0.1".into()), 0);
        // Missing components are undefined -> NaN comparisons are false.
        assert_eq!(compare_versions("1.2".into(), "1.2.0".into()), 0);
        // Non-numeric component -> NaN -> skipped, later components decide.
        assert_eq!(compare_versions("1.x.5".into(), "1.x.3".into()), 1);
    }
}

// former micro-crate: version-shutdown
mod version_shutdown {
    use openproxy_http_api::health_version::version_shutdown_success_body;
    use serde_json::json;
    #[test]
    fn body() {
        assert_eq!(
            version_shutdown_success_body(),
            json!({"success": true, "message": "Shutting down for manual update..."})
        );
    }
}

// former micro-crate: version-update
mod version_update {
    use openproxy_http_api::health_version::{update_gate, update_success_body};
    use serde_json::json;
    #[test]
    fn gate() {
        let (s, b) = update_gate("development").unwrap_err();
        assert_eq!(s, 403);
        assert_eq!(
            b,
            json!({"success": false, "message": "Update is only available in production build (9router CLI)"})
        );
        assert!(update_gate("production").is_ok());
        assert_eq!(
            update_success_body(),
            json!({"success": true, "message": "Updater started. This app will exit shortly."})
        );
    }
}

// version/shutdown/tags handlers (subagent C burn-down; the Node
// updater spawn was deleted in round 7 — live update is in-process Rust)
mod health_version_handlers {
    use openproxy_http_api::health_version::{
        FakeProcessRunner, fetch_latest_version_from_url, get_latest_version_cached_from_url,
        post_shutdown_with, post_version_shutdown_with,
    };
    use openproxy_http_api::tags;
    use std::io::{Read, Write};

    fn one_shot_server(status: u16, body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        format!("http://{addr}/latest")
    }

    #[tokio::test]
    async fn tags_get_returns_static_ollama_models() {
        let r = tags::get().await.unwrap();
        assert_eq!(r["status"], 200);
        let models = r["body"]["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["name"], "llama3.2");
        assert_eq!(models[1]["name"], "qwen2.5");
        assert_eq!(r["headers"]["Content-Type"], "application/json");
    }

    #[tokio::test]
    async fn npm_fetch_parses_version_and_tolerates_bad_bodies() {
        let client = reqwest::Client::new();
        let url = one_shot_server(200, r#"{"version":"9.9.9"}"#);
        assert_eq!(
            fetch_latest_version_from_url(&client, &url).await,
            Some("9.9.9".to_string())
        );
        let url = one_shot_server(200, "not json");
        assert_eq!(fetch_latest_version_from_url(&client, &url).await, None);
        let url = one_shot_server(200, r#"{"name":"x"}"#);
        assert_eq!(fetch_latest_version_from_url(&client, &url).await, None);
    }

    #[tokio::test]
    async fn npm_version_cache_serves_second_call_without_refetch() {
        let client = reqwest::Client::new();
        // One-shot server: only the first request can succeed.
        let url = one_shot_server(200, r#"{"version":"8.8.8"}"#);
        assert_eq!(
            get_latest_version_cached_from_url(&client, &url).await,
            Some("8.8.8".to_string())
        );
        assert_eq!(
            get_latest_version_cached_from_url(&client, &url).await,
            Some("8.8.8".to_string())
        );
    }

    #[tokio::test]
    async fn version_shutdown_kills_and_schedules_exit_via_runner() {
        let runner = FakeProcessRunner::default();
        let r = post_version_shutdown_with(&runner).await.unwrap();
        assert_eq!(r["body"]["success"], true);
        assert_eq!(runner.kills.lock().unwrap().len(), 1);
        assert_eq!(*runner.exits.lock().unwrap(), vec![500]);
    }

    #[tokio::test]
    async fn shutdown_gate_and_exit_via_runner() {
        let runner = FakeProcessRunner::default();
        // Wrong secret → 401, no exit scheduled.
        let r = post_shutdown_with(&runner, "development", Some("k"), Some("Bearer wrong"))
            .await
            .unwrap();
        assert_eq!(r["status"], 401);
        assert!(runner.exits.lock().unwrap().is_empty());

        // Production → 403 even with the right secret.
        let r = post_shutdown_with(&runner, "production", Some("k"), Some("Bearer k"))
            .await
            .unwrap();
        assert_eq!(r["status"], 403);
        assert!(runner.exits.lock().unwrap().is_empty());

        // Right secret → success + exit scheduled in 500ms.
        let r = post_shutdown_with(&runner, "development", Some("k"), Some("Bearer k"))
            .await
            .unwrap();
        assert_eq!(r["status"], 200);
        assert_eq!(r["body"]["success"], true);
        assert_eq!(*runner.exits.lock().unwrap(), vec![500]);
    }
}
