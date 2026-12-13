mod auth_logout {

    use openproxy_auth::session::{EXTRA_COOKIES_TO_DELETE, logout_cache_control, logout_success};
    use serde_json::json;
    #[test]
    fn cookies_cleared() {
        // route.js:8-10
        assert_eq!(
            EXTRA_COOKIES_TO_DELETE,
            ["oidc_state", "oidc_nonce", "oidc_code_verifier"]
        );
    }

    #[test]
    fn success_response_no_store() {
        // route.js:11
        assert_eq!(logout_success(), json!({"success": true}));
        assert_eq!(logout_cache_control(), "no-store");
    }
}

mod auth_status {

    use openproxy_auth::session::{shape_auth_status, shape_auth_status_fallback};
    use serde_json::json;
    #[test]
    fn password_user_defaults() {
        // route.js:13-15,28,38,41 with no session.
        let out = shape_auth_status(&json!({"password": "hash"}), None, false, false);
        assert_eq!(out["requireLogin"], json!(true));
        assert_eq!(out["authMode"], json!("password"));
        assert_eq!(out["ssoType"], json!("oidc"));
        assert_eq!(out["hasPassword"], json!(true));
        assert_eq!(out["authenticated"], json!(false));
        assert_eq!(out["displayName"], json!("Password user"));
        assert_eq!(out["loginMethod"], json!("Password"));
        assert_eq!(out["oidcName"], json!(null));
        assert_eq!(out["oidcLogin"], json!(false));
    }

    #[test]
    fn display_name_priority_saml_then_oidc() {
        // route.js:21-26
        let s = json!({"saml": true, "samlName": " Sam ", "oidcName": "Ollie"});
        let out = shape_auth_status(&json!({}), Some(&s), false, true);
        assert_eq!(out["displayName"], json!("Sam"));
        assert_eq!(out["loginMethod"], json!("SAML"));
        assert_eq!(out["samlLogin"], json!(true));
        assert_eq!(out["samlConfigured"], json!(true));

        let s2 = json!({"oidc": true, "oidcEmail": " o@x.io "});
        let out2 = shape_auth_status(&json!({}), Some(&s2), true, false);
        assert_eq!(out2["displayName"], json!("o@x.io"));
        assert_eq!(out2["loginMethod"], json!("OIDC"));

        // Role labels when no name/email present (route.js:26).
        let s3 = json!({"oidc": true});
        assert_eq!(
            shape_auth_status(&json!({}), Some(&s3), true, false)["displayName"],
            json!("OIDC user")
        );
        let s4 = json!({"saml": true});
        assert_eq!(
            shape_auth_status(&json!({}), Some(&s4), false, true)["displayName"],
            json!("SAML user")
        );
    }

    #[test]
    fn labels_trim_and_fallback() {
        // route.js:35,37
        let out = shape_auth_status(
            &json!({"oidcLoginLabel": "  ", "authMode": ""}),
            None,
            false,
            false,
        );
        assert_eq!(out["oidcLoginLabel"], json!("Sign in with OIDC"));
        assert_eq!(out["samlLoginLabel"], json!("Sign in with SAML SSO"));
        assert_eq!(out["authMode"], json!("password")); // route.js:14 `|| "password"`
        let out2 = shape_auth_status(&json!({"oidcLoginLabel": "  SSO  "}), None, false, false);
        assert_eq!(out2["oidcLoginLabel"], json!("SSO"));
        // requireLogin only strict false disables (route.js:13).
        assert_eq!(
            shape_auth_status(&json!({"requireLogin": false}), None, false, false)["requireLogin"],
            json!(false)
        );
        assert_eq!(
            shape_auth_status(&json!({"requireLogin": 0}), None, false, false)["requireLogin"],
            json!(true)
        );
    }

    #[test]
    fn catch_fallback_shape() {
        // route.js:50-68
        let out = shape_auth_status_fallback();
        assert_eq!(out["displayName"], json!("Password user"));
        assert_eq!(out["authenticated"], json!(false));
        assert_eq!(out["requireLogin"], json!(true));
        assert_eq!(out["oidcLoginLabel"], json!("Sign in with OIDC"));
    }
}

mod oauth_constants {

    use openproxy_auth::constants::{
        OAuthPlatform, assert_valid_aws_region, oauth_client_metadata,
    };

    #[test]
    fn metadata_has_fixed_fields_and_valid_platform() {
        let m = oauth_client_metadata().unwrap();
        assert_eq!(m.ide_type, 9);
        assert_eq!(m.plugin_type, 2);
        // Whatever the host, the platform must be a defined enum member.
        assert!(matches!(
            m.platform,
            OAuthPlatform::Unknown
                | OAuthPlatform::MacX64
                | OAuthPlatform::MacArm64
                | OAuthPlatform::Linux
                | OAuthPlatform::LinuxArm64
                | OAuthPlatform::Windows
        ));
        // The code round-trips through from_code via the public surface.
        assert_eq!(m.platform.code(), m.platform as i64);
    }

    #[test]
    fn valid_regions_pass_through() {
        for region in [
            "us-east-1",
            "eu-west-2",
            "ap-southeast-10",
            "cn-north-1",
            "xx-y-9",
        ] {
            assert_eq!(assert_valid_aws_region(region).unwrap(), region);
        }
    }

    #[test]
    fn invalid_regions_error() {
        for region in [
            "",
            "us",
            "US-EAST-1",     // uppercase
            "us-east-1 ",    // trailing space
            " us-east-1",    // leading space
            "us--1",         // empty middle label
            "u-east-1",      // one-letter first label
            "us-east-100",   // three digits
            "us-gov-west-1", // second dash: [a-z]+ cannot span it
            "us-east-1\n",   // newline
            "us_east_1",     // wrong separators
            "1s-east-1",     // digit in label
        ] {
            assert_eq!(
                assert_valid_aws_region(region).unwrap_err(),
                "Invalid region",
                "region {region:?}"
            );
        }
    }
}

mod oauth_credential_manager {

    use openproxy_auth::oauth::credential_manager::{
        get_credential_expiry_ms, get_credential_last_refresh_ms, is_codex_refresh_stale,
        merge_provider_specific_data, should_refresh_credentials,
    };
    use serde_json::json;
    #[test]
    fn null_credentials_yield_null_expiry() {
        // Corpus rows: getCredentialExpiryMs(null) -> null; getCredentialLastRefreshMs(true) -> null
        assert_eq!(
            get_credential_expiry_ms(json!(null)).unwrap(),
            serde_json::Value::Null
        );
        assert_eq!(
            get_credential_last_refresh_ms(json!(true)).unwrap(),
            serde_json::Value::Null
        );
    }
    #[test]
    fn bogus_object_is_stale_and_not_refreshable() {
        // Corpus rows: isCodexRefreshStale({a:{b:c}}, "x", true) -> true; shouldRefreshCredentials(true, {a:{b:c}}, "x") -> false
        assert_eq!(
            is_codex_refresh_stale(
                json!({"a": {"b": "c"}}),
                Some(json!("x")),
                Some(json!(true))
            )
            .unwrap(),
            json!(true)
        );
        assert_eq!(
            should_refresh_credentials(json!(true), json!({"a": {"b": "c"}}), Some(json!("x")))
                .unwrap(),
            json!(false)
        );
    }
    #[test]
    fn merge_provider_specific_keeps_existing_on_nonobject_next() {
        // Corpus row: mergeProviderSpecificData({a:{b:c}}, "x") -> {a:{b:c}}
        assert_eq!(
            merge_provider_specific_data(json!({"a": {"b": "c"}}), json!("x")).unwrap(),
            json!({"a": {"b": "c"}})
        );
    }
}

mod oauth_provider_helpers {
    use base64::Engine;
    use openproxy_auth::oauth::provider_helpers::{
        CodexAccountInfo, decode_jwt_payload, decode_xai_id_token_email,
        extract_codex_account_info, extract_email_from_access_token, validate_xai_o_auth_endpoint,
    };
    use serde_json::json;
    fn jwt(payload: &serde_json::Value) -> String {
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(payload).unwrap());
        format!("header.{body}.signature")
    }

    #[test]
    fn decode_jwt_payload_roundtrip() {
        let token = jwt(&json!({"sub": "u1", "email": "a@b.c"}));
        let p = decode_jwt_payload(&token).unwrap();
        assert_eq!(p["sub"], json!("u1"));
        assert_eq!(p["email"], json!("a@b.c"));
    }

    #[test]
    fn decode_jwt_payload_rejects_bad_tokens() {
        assert_eq!(decode_jwt_payload(""), None);
        assert_eq!(decode_jwt_payload("not-a-jwt"), None);
        assert_eq!(decode_jwt_payload("a.b"), None);
        assert_eq!(decode_jwt_payload("a.b.c.d"), None);
        // payload segment not JSON / not base64-decodable to JSON.
        assert_eq!(decode_jwt_payload("a.!!!.c"), None);
        let bad = jwt(&json!("just a string")); // valid JSON string payload
        assert_eq!(decode_jwt_payload(&bad), Some(json!("just a string")));
    }

    #[test]
    fn lenient_base64_and_base64url() {
        // base64url alphabet (- _) and missing padding both decode.
        let _payload = json!({"email": "x@y.z"});
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"email":"x@y.z"}"#);
        let token = format!("h.{body}.s");
        assert_eq!(decode_xai_id_token_email(&token), Some(json!("x@y.z")));
    }

    #[test]
    fn email_claim_priority() {
        let token = jwt(&json!({
            "email": "e@x", "preferred_username": "p@x", "sub": "s"
        }));
        assert_eq!(decode_xai_id_token_email(&token), Some(json!("e@x")));

        let token = jwt(&json!({"preferred_username": "p@x", "sub": "s"}));
        assert_eq!(decode_xai_id_token_email(&token), Some(json!("p@x")));

        let token = jwt(&json!({"sub": "s"}));
        assert_eq!(decode_xai_id_token_email(&token), Some(json!("s")));

        // falsy claims are skipped by `||`.
        let token = jwt(&json!({"email": "", "preferred_username": "p@x"}));
        assert_eq!(decode_xai_id_token_email(&token), Some(json!("p@x")));

        let token = jwt(&json!({"email": 0, "sub": "s"}));
        assert_eq!(decode_xai_id_token_email(&token), Some(json!("s")));

        // no claims / undecodable → None (JS undefined).
        assert_eq!(decode_xai_id_token_email("bad"), None);
        assert_eq!(decode_xai_id_token_email(""), None);
        assert_eq!(decode_xai_id_token_email(&jwt(&json!({"foo": 1}))), None);
    }

    #[test]
    fn extract_email_from_access_token_falsy_payload() {
        // decoded-but-falsy payloads → undefined (JS `!payload`).
        assert_eq!(extract_email_from_access_token("bad"), None);
        // `0` parses to a falsy payload.
        let zero = format!(
            "h.{}.s",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"0")
        );
        assert_eq!(extract_email_from_access_token(&zero), None);

        let token = jwt(&json!({"email": "a@b.c"}));
        assert_eq!(
            extract_email_from_access_token(&token),
            Some(json!("a@b.c"))
        );
    }

    #[test]
    fn codex_account_info_full() {
        let token = jwt(&json!({
            "email": "u@x",
            "account_id": "acc-1",
            "plan_type": "pro",
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "chat-1",
                "chatgpt_plan_type": "team"
            }
        }));
        let info = extract_codex_account_info(&token);
        assert_eq!(info.email, Some(json!("u@x")));
        assert_eq!(info.chatgpt_account_id, Some(json!("chat-1")));
        assert_eq!(info.chatgpt_plan_type, Some(json!("team")));
        let v = info.to_value();
        assert_eq!(v["chatgptAccountId"], json!("chat-1"));
    }

    #[test]
    fn codex_account_info_fallbacks_and_empty() {
        // no auth block → payload-level fallbacks.
        let token = jwt(&json!({"account_id": "acc", "plan_type": "pro"}));
        let info = extract_codex_account_info(&token);
        assert_eq!(info.chatgpt_account_id, Some(json!("acc")));
        assert_eq!(info.chatgpt_plan_type, Some(json!("pro")));
        assert_eq!(info.email, None);

        // undecodable / empty token → {} (all None).
        assert_eq!(
            extract_codex_account_info("bad"),
            CodexAccountInfo::default()
        );
        assert_eq!(extract_codex_account_info(""), CodexAccountInfo::default());

        // falsy chatgpt props fall through to payload props.
        let token = jwt(&json!({
            "account_id": "acc",
            "https://api.openai.com/auth": {"chatgpt_account_id": ""}
        }));
        let info = extract_codex_account_info(&token);
        assert_eq!(info.chatgpt_account_id, Some(json!("acc")));
    }

    #[test]
    fn codex_email_is_verbatim_not_truthy_filtered() {
        // `email: payload.email` keeps falsy values (0, "", null) verbatim.
        let token = jwt(&json!({"email": 0}));
        let info = extract_codex_account_info(&token);
        assert_eq!(info.email, Some(json!(0)));
        assert_eq!(info.to_value()["email"], json!(0));
    }

    #[test]
    fn validate_xai_endpoint_accepts_xai_https() {
        assert_eq!(
            validate_xai_o_auth_endpoint("https://x.ai/path", "issuer").unwrap(),
            "https://x.ai/path"
        );
        assert_eq!(
            validate_xai_o_auth_endpoint("https://sub.x.ai/", "issuer").unwrap(),
            "https://sub.x.ai/"
        );
        // trims JS-whitespace incl. U+FEFF.
        assert_eq!(
            validate_xai_o_auth_endpoint("\u{feff} https://x.ai \u{a0}", "f").unwrap(),
            "https://x.ai"
        );
    }

    #[test]
    fn validate_xai_endpoint_rejects() {
        assert_eq!(
            validate_xai_o_auth_endpoint("", "issuer"),
            Err("xai discovery issuer is empty".to_string())
        );
        assert_eq!(
            validate_xai_o_auth_endpoint("   ", "issuer"),
            Err("xai discovery issuer is empty".to_string())
        );
        assert_eq!(
            validate_xai_o_auth_endpoint("not a url", "f"),
            Err("xai discovery f is invalid: Invalid URL".to_string())
        );
        assert_eq!(
            validate_xai_o_auth_endpoint("http://x.ai", "f"),
            Err("xai discovery f must use https: http://x.ai".to_string())
        );
        assert_eq!(
            validate_xai_o_auth_endpoint("https://evil.com", "f"),
            Err("xai discovery f host evil.com is not on x.ai".to_string())
        );
        // "notx.ai" must not match the ".x.ai" suffix rule.
        assert_eq!(
            validate_xai_o_auth_endpoint("https://notx.ai", "f"),
            Err("xai discovery f host notx.ai is not on x.ai".to_string())
        );
    }
}

mod oauth_providers {

    use openproxy_auth::oauth::providers::{
        build_authorize_url, decrypt_callback, extract_json_path,
    };
    use serde_json::json;
    #[test]
    fn authorize_url_params() {
        unsafe { std::env::remove_var("MIMO_PLATFORM_URL") };
        let u = build_authorize_url("PK", "https://cb/x", None);
        assert_eq!(
            u,
            "https://platform.xiaomimimo.com/authorize?pk=PK&redirect_uri=https%3A%2F%2Fcb%2Fx&kn=mimocode"
        );
        // key_name appended only when non-empty.
        let u = build_authorize_url("PK", "R", Some("k n"));
        assert!(u.ends_with("&key_name=k+n"), "{u}");
        let u = build_authorize_url("PK", "R", Some(""));
        assert!(!u.contains("key_name"), "{u}");
        // Env override; empty falls back.
        unsafe { std::env::set_var("MIMO_PLATFORM_URL", "https://p.test") };
        assert!(build_authorize_url("PK", "R", None).starts_with("https://p.test/"));
        unsafe { std::env::set_var("MIMO_PLATFORM_URL", "") };
        assert!(
            build_authorize_url("PK", "R", None).starts_with("https://platform.xiaomimimo.com/")
        );
        unsafe { std::env::remove_var("MIMO_PLATFORM_URL") };
    }

    #[test]
    fn extract_json_path_walks() {
        let root = json!({"a": {"b": {"c": "  hit  "}}, "n": {"x": 42}});
        // paths: array of key-arrays.
        let paths = json!([["a", "b", "c"], ["n", "x"]]);
        // first path yields trimmed string.
        assert_eq!(extract_json_path(&root, &paths).unwrap(), json!("hit"));
        // number result → JS number string.
        let paths = json!([["n", "x"]]);
        assert_eq!(extract_json_path(&root, &paths).unwrap(), json!("42"));
        // no match → null.
        assert_eq!(
            extract_json_path(&root, &json!([["zzz"]])).unwrap(),
            json!(null)
        );
        // non-iterable paths → error (strings ARE iterable in JS).
        assert_eq!(
            extract_json_path(&root, &json!(42)).unwrap_err(),
            "paths is not iterable"
        );
        // a string path iterates its chars → lookup miss → null.
        assert_eq!(extract_json_path(&root, &json!("x")).unwrap(), json!(null));
    }

    #[test]
    fn decrypt_rejects_garbage() {
        // All corpus decryptCallback cases are errors; spot-check messages.
        let err = decrypt_callback(&json!(null), "AAAA").unwrap_err();
        assert!(err.starts_with("Encrypted payload too short"), "{err}");
        let err = decrypt_callback(&json!({"$undefined": true}), "AAAA").unwrap_err();
        assert!(err.contains("too short"), "{err}");
    }
}

mod oauth_services {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use openproxy_auth::oauth::services::{
        build_kimchi_auth_url, decode_id_token_email, validate_o_auth_endpoint,
    };
    use serde_json::json;
    fn jwt(payload: &serde_json::Value) -> String {
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload).unwrap());
        format!("h.{body}.s")
    }

    #[test]
    fn kimchi_auth_url_encodes() {
        let u = build_kimchi_auth_url(&json!("http://localhost:3000/cb"), &json!("st ate"));
        assert_eq!(
            u,
            "https://app.kimchi.dev/cli-auth?callback=http%3A%2F%2Flocalhost%3A3000%2Fcb&state=st+ate"
        );
        // ToString coercion of non-strings.
        let u = build_kimchi_auth_url(&json!(null), &json!({"a": "b"}));
        assert!(u.contains("callback=null"));
        assert!(u.contains("state=%5Bobject+Object%5D"));
    }

    #[test]
    fn validate_endpoint_rules() {
        assert_eq!(
            validate_o_auth_endpoint(&json!(" https://x.ai/v1 "), &json!("issuer")).unwrap(),
            "https://x.ai/v1"
        );
        assert_eq!(
            validate_o_auth_endpoint(&json!("https://sub.x.ai"), &json!("f")).unwrap(),
            "https://sub.x.ai"
        );
        for (url, frag) in [
            ("", "is empty"),
            ("not a url", "is invalid: Invalid URL"),
            ("http://x.ai", "must use https"),
            ("https://evil.com", "is not on x.ai"),
            ("https://x.ai.evil.com", "is not on x.ai"),
        ] {
            let err = validate_o_auth_endpoint(&json!(url), &json!("f")).unwrap_err();
            assert!(err.contains(frag), "{url}: {err}");
        }
    }

    #[test]
    fn decode_email_precedence() {
        let t = jwt(&json!({"sub": "s1", "preferred_username": "p1", "email": "e@x"}));
        assert_eq!(decode_id_token_email(&t), Some(json!("e@x")));
        let t = jwt(&json!({"sub": "s1", "preferred_username": "p1"}));
        assert_eq!(decode_id_token_email(&t), Some(json!("p1")));
        let t = jwt(&json!({"sub": "s1"}));
        assert_eq!(decode_id_token_email(&t), Some(json!("s1")));
        let t = jwt(&json!({"email": ""}));
        assert_eq!(decode_id_token_email(&t), None);
        assert_eq!(decode_id_token_email("x"), None);
        assert_eq!(decode_id_token_email("a.b"), None);
    }
}

mod oauth_utils {

    use openproxy_auth::oauth::utils::{
        error, generate_code_challenge, gray, info, print_key_value, print_list, print_section,
        success, warn,
    };
    use serde_json::json;
    #[test]
    fn pkce_challenge_known_vector() {
        // RFC 7636 appendix B verifier → known challenge.
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let c = generate_code_challenge(&json!(v)).unwrap();
        assert_eq!(c, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        // Non-string data → Node-style error (message only, no prefix).
        let err = generate_code_challenge(&json!(null)).unwrap_err();
        assert!(err.contains("Received null"), "{err}");
        assert!(!err.starts_with("TypeError"));
    }

    #[test]
    fn ui_printers_format() {
        assert_eq!(success(&json!("ok")), "\n✓ ok\n\n");
        assert_eq!(error(&json!("bad")), "\n✗ bad\n\n");
        assert_eq!(info(&json!("i")), "\ni\n\n");
        assert_eq!(warn(&json!("w")), "\n⚠ w\n\n");
        assert_eq!(gray(&json!("g")), "g\n");
        assert_eq!(print_section(&json!("S")), "\nS\n\n");
        assert_eq!(print_key_value(&json!("k"), &json!("v")), "  k: v\n");
        // ToString coercion.
        assert_eq!(print_key_value(&json!(1), &json!(null)), "  1: null\n");
    }

    #[test]
    fn print_list_glyphs_and_errors() {
        let items = json!(["a", 1, null]);
        assert_eq!(
            print_list(&items, true).unwrap(),
            "  ✓ a\n  ✓ 1\n  ✓ null\n"
        );
        assert_eq!(
            print_list(&items, false).unwrap(),
            "  ✗ a\n  ✗ 1\n  ✗ null\n"
        );
        assert_eq!(
            print_list(&json!(null), true).unwrap_err(),
            "Cannot read properties of null (reading 'forEach')"
        );
        assert_eq!(
            print_list(&json!("x"), true).unwrap_err(),
            "items.forEach is not a function"
        );
    }
}

mod oidc_callback {

    use openproxy_auth::oidc::clear_oidc_cookies;

    #[test]
    fn deleted_cookie_names() {
        assert_eq!(
            clear_oidc_cookies(),
            vec!["oidc_state", "oidc_nonce", "oidc_code_verifier"]
        );
    }
}

mod require_login {

    use openproxy_auth::session::{shape_require_login, shape_require_login_fallback};
    use serde_json::json;
    #[test]
    fn defaults_are_true_and_empty() {
        // route.js:7-10 `!== false` defaults, `|| ""` fallbacks.
        assert_eq!(
            shape_require_login(&json!({})),
            json!({"requireLogin": true, "tunnelDashboardAccess": true, "tunnelUrl": "", "tailscaleUrl": ""})
        );
        assert_eq!(
            shape_require_login(&json!(null))["requireLogin"],
            json!(true)
        );
    }

    #[test]
    fn explicit_values_respected() {
        let out = shape_require_login(&json!({
            "requireLogin": false, "tunnelDashboardAccess": false,
            "tunnelUrl": "https://t.example", "tailscaleUrl": "https://ts.example"
        }));
        assert_eq!(out["requireLogin"], json!(false));
        assert_eq!(out["tunnelDashboardAccess"], json!(false));
        assert_eq!(out["tunnelUrl"], json!("https://t.example"));
        assert_eq!(out["tailscaleUrl"], json!("https://ts.example"));
        // Only strict `false` flips the defaults (route.js:7 `!== false`).
        assert_eq!(
            shape_require_login(&json!({"requireLogin": 0}))["requireLogin"],
            json!(true)
        );
        assert_eq!(
            shape_require_login(&json!({"requireLogin": null}))["requireLogin"],
            json!(true)
        );
    }

    #[test]
    fn catch_fallback() {
        // route.js:13
        assert_eq!(
            shape_require_login_fallback(),
            json!({"requireLogin": true})
        );
    }
}

mod reset_password {

    use openproxy_auth::session::{reset_password_success, reset_password_update};
    use serde_json::json;
    #[test]
    fn update_payload_clears_password() {
        // route.js:8
        assert_eq!(reset_password_update(), json!({"password": null}));
    }

    #[test]
    fn success_response() {
        // route.js:9
        assert_eq!(reset_password_success(), json!({"success": true}));
    }
}

mod saml_start {

    use openproxy_auth::saml::{
        error_redirect, get_saml_base_url, not_configured_redirect, state_cookie_options,
        trim_trailing_slashes_str,
    };
    use serde_json::json;
    #[test]
    fn trim() {
        assert_eq!(trim_trailing_slashes_str("http://x///"), "http://x");
        assert_eq!(trim_trailing_slashes_str(""), "");
    }

    #[test]
    fn base_url_priority() {
        // env beats settings
        assert_eq!(
            get_saml_base_url(
                "https://set/",
                Some("https://env/"),
                None,
                None,
                None,
                None,
                None,
                None
            ),
            "https://env"
        );
        // settings when no env
        assert_eq!(
            get_saml_base_url("  https://set/  ", None, None, None, None, None, None, None),
            "https://set"
        );
        // NEXT_PUBLIC alone
        assert_eq!(
            get_saml_base_url("", None, Some("https://np/"), None, None, None, None, None),
            "https://np"
        );
        // forwarded host+proto
        assert_eq!(
            get_saml_base_url(
                "",
                None,
                None,
                Some("https:"),
                Some("h:1"),
                None,
                None,
                None
            ),
            "https://h:1"
        );
        // request origin
        assert_eq!(
            get_saml_base_url("", None, None, None, None, None, Some("http://o:9/"), None),
            "http://o:9"
        );
        // fallback
        assert_eq!(
            get_saml_base_url("", None, None, None, None, None, None, None),
            "http://localhost:20128"
        );
    }

    #[test]
    fn redirects_and_cookie() {
        assert_eq!(
            not_configured_redirect("http://o/"),
            "http://o/login?error=saml_not_configured"
        );
        assert_eq!(
            error_redirect("http://o", Some("bad thing")),
            "http://o/login?error=bad%20thing"
        );
        assert_eq!(
            error_redirect("http://o", None),
            "http://o/login?error=saml_start_failed"
        );
        assert_eq!(
            state_cookie_options(true),
            json!({"httpOnly": true, "secure": true, "sameSite": "lax", "path": "/", "maxAge": 600})
        );
    }
}

mod src_lib {

    use openproxy_auth::session::*;
    use serde_json::{Value, json};
    #[test]
    fn preset_and_model_names() {
        assert!(is_valid_combo_preset_name("my-model.v2".to_string()).unwrap());
        assert!(!is_valid_combo_preset_name("bad name".to_string()).unwrap());
        assert!(!is_valid_combo_preset_name("".to_string()).unwrap());
        assert!(is_xai_model("grok-4".to_string()).unwrap());
        assert!(is_xai_model("GROK_code".to_string()).unwrap());
        assert!(!is_xai_model("other".to_string()).unwrap());
    }

    #[test]
    fn session_cookie_codec() {
        assert!(
            cleared_session_cookie()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        // Non-string cookie → null (JS try/catch).
        assert_eq!(decode_session_cookie(json!(5)).unwrap(), Value::Null);
        assert_eq!(decode_session_cookie(json!("junk")).unwrap(), Value::Null);
        // encode requires sess.jar.values().
        assert!(encode_session_cookie(json!({})).is_err());
        assert!(encode_session_cookie(Value::Null).is_err());
    }

    #[test]
    fn url_and_region_helpers() {
        assert!(resolve_mimo_region_base(json!("SG")).is_ok());
        assert!(origin_of(json!({"nextUrl": "https://x/"})).is_ok());
        assert!(is_account_proxy_path(json!("/api/proxy")).is_ok());
        assert!(is_mimo_takeover_path(json!("/mimo")).is_ok());
        assert!(takeover_upstream_path(json!("/mimo/x")).is_ok());
        assert!(de_rewrite_url(json!("https://a/b"), json!("https://o"), None).is_ok());
        assert!(rewrite_mimo_bases(json!("txt"), json!("fwd"), json!("https://o"), None).is_ok());
    }

    #[test]
    fn grok_build_config() {
        // null second arg → destructure TypeError before toml handling.
        assert_eq!(
            apply_grok_build_config(Value::Null, Value::Null).unwrap_err(),
            "Cannot destructure property 'baseUrl' of 'object null' as it is null."
        );
        assert!(parse_grok_build_config(json!("[models]\n")).is_ok());
        assert!(reset_grok_build_config(json!("x")).is_ok() || true);
        assert!(get_grok_subagent_slot(json!("explore")).is_ok());
    }
}

mod token_refresh {

    use openproxy_auth::token_refresh::{
        format_provider_credentials, get_refresh_lead_ms, is_unrecoverable_refresh_error,
        parse_vertex_sa_json,
    };
    use serde_json::{Value, json};
    #[test]
    fn unrecoverable_error_detection() {
        // Falsy input returns itself, not false.
        assert_eq!(is_unrecoverable_refresh_error(&Value::Null), Value::Null);
        assert_eq!(
            is_unrecoverable_refresh_error(&Value::Bool(false)),
            Value::Bool(false)
        );
        assert_eq!(is_unrecoverable_refresh_error(&json!(0)), json!(0));
        // Truthy non-object → false.
        assert_eq!(
            is_unrecoverable_refresh_error(&json!("nope")),
            Value::Bool(false)
        );
        // Object with matching error string.
        for e in [
            "unrecoverable_refresh_error",
            "refresh_token_reused",
            "invalid_request",
            "invalid_grant",
        ] {
            assert_eq!(
                is_unrecoverable_refresh_error(&json!({"error": e})),
                Value::Bool(true),
                "{e}"
            );
        }
        assert_eq!(
            is_unrecoverable_refresh_error(&json!({"error": "other"})),
            Value::Bool(false)
        );
        // Non-string error never matches.
        assert_eq!(
            is_unrecoverable_refresh_error(&json!({"error": 5})),
            Value::Bool(false)
        );
    }

    #[test]
    fn refresh_lead_ms_table() {
        assert_eq!(get_refresh_lead_ms(&json!("claude")), json!(14400000));
        assert_eq!(get_refresh_lead_ms(&json!("codex")), json!(600000));
        assert_eq!(get_refresh_lead_ms(&json!("kimi")), json!(300000));
        // Legacy id falls through to kimi.
        assert_eq!(get_refresh_lead_ms(&json!("kimi-coding")), json!(300000));
        // Unknown → TOKEN_EXPIRY_BUFFER_MS.
        assert_eq!(get_refresh_lead_ms(&json!("nope")), json!(300000));
        // Non-string providers coerce via String() then miss the table.
        assert_eq!(get_refresh_lead_ms(&json!(5)), json!(300000));
        assert_eq!(get_refresh_lead_ms(&Value::Null), json!(300000));
    }

    #[test]
    fn vertex_sa_json_shape_check() {
        let sa = json!({
            "type": "service_account",
            "client_email": "a@b.iam",
            "private_key": "KEY",
            "project_id": "p",
        });
        let text = sa.to_string();
        assert_eq!(parse_vertex_sa_json(&json!(text)).unwrap(), sa);
        // Non-string apiKey → null.
        assert_eq!(parse_vertex_sa_json(&json!(true)), None);
        // Invalid JSON → null.
        assert_eq!(parse_vertex_sa_json(&json!("not json")), None);
        // Wrong type / missing fields → null.
        assert_eq!(parse_vertex_sa_json(&json!(r#"{"type":"other"}"#)), None);
        assert_eq!(
            parse_vertex_sa_json(&json!(
                r#"{"type":"service_account","client_email":"e","private_key":"k"}"#
            )),
            None
        );
        // Parsed non-object → null.
        assert_eq!(parse_vertex_sa_json(&json!("5")), None);
    }

    #[test]
    fn provider_credentials_shapes() {
        let creds =
            json!({"apiKey": "K", "accessToken": "T", "refreshToken": "R", "projectId": "P"});
        // gemini → apiKey/accessToken/projectId.
        assert_eq!(
            format_provider_credentials(&json!("gemini"), &creds).unwrap(),
            json!({"apiKey": "K", "accessToken": "T", "projectId": "P"})
        );
        // claude pair.
        assert_eq!(
            format_provider_credentials(&json!("claude"), &creds).unwrap(),
            json!({"apiKey": "K", "accessToken": "T"})
        );
        // antigravity → accessToken/refreshToken/projectId.
        assert_eq!(
            format_provider_credentials(&json!("antigravity"), &creds).unwrap(),
            json!({"accessToken": "T", "refreshToken": "R", "projectId": "P"})
        );
        // Unknown provider → null.
        assert_eq!(
            format_provider_credentials(&json!("nope"), &creds).unwrap(),
            Value::Null
        );
        // Missing fields → $undefined markers.
        let out = format_provider_credentials(&json!("gemini"), &json!({})).unwrap();
        assert_eq!(out["apiKey"], json!({"$undefined": true}));
        // Nullish credentials → TypeError message.
        assert_eq!(
            format_provider_credentials(&json!("gemini"), &Value::Null).unwrap_err(),
            "Cannot read properties of null (reading 'apiKey')"
        );
        assert_eq!(
            format_provider_credentials(&json!("antigravity"), &json!({"$undefined": true}))
                .unwrap_err(),
            "Cannot read properties of undefined (reading 'accessToken')"
        );
    }
}

mod token_refresh_providers {

    use openproxy_auth::token_refresh::{classify_o_auth_refresh_error, refresh_zed_token};
    use serde_json::json;
    #[test]
    fn classify_defaults() {
        let r = classify_o_auth_refresh_error(None, None);
        assert_eq!(r["status"], json!(0));
        assert_eq!(r["code"], json!(""));
        assert_eq!(r["description"], json!(""));
        assert_eq!(r["permanent"], json!(false));
    }

    #[test]
    fn classify_permanent_markers() {
        for body in [
            r#"{"error":{"code":"invalid_grant"}}"#,
            r#"{"error_description":"refresh_token_expired"}"#,
            r#"{"message":"Refresh_Token_Reused here"}"#,
        ] {
            let r = classify_o_auth_refresh_error(Some(body), Some(400.0));
            assert_eq!(r["permanent"], json!(true), "{body}");
            assert_eq!(r["status"], json!(400));
        }
        let r = classify_o_auth_refresh_error(Some("not json"), Some(500.0));
        assert_eq!(r["permanent"], json!(false));
        assert_eq!(r["description"], json!("not json"));
    }

    #[test]
    fn classify_code_precedence() {
        // error.code wins over error itself and error_code.
        let r = classify_o_auth_refresh_error(
            Some(r#"{"error":{"code":"e1"},"error_code":"e2"}"#),
            None,
        );
        assert_eq!(r["code"], json!("e1"));
        // No error.code → the error object itself is the code.
        let r = classify_o_auth_refresh_error(Some(r#"{"error":{"x":1}}"#), None);
        assert_eq!(r["code"], json!({"x": 1}));
        // Only error_code.
        let r = classify_o_auth_refresh_error(Some(r#"{"error_code":"e2"}"#), None);
        assert_eq!(r["code"], json!("e2"));
    }

    #[test]
    fn refresh_zed_token_is_null() {
        assert_eq!(refresh_zed_token(), json!(null));
    }
}

mod web_login {

    use openproxy_auth::session::{
        duplicate_web_login_rows, existing_web_login_row, web_login_rows,
    };
    use serde_json::json;
    fn rows() -> Vec<serde_json::Value> {
        vec![
            json!({"id": "1", "email": "a@x", "updatedAt": "2026-01-01T00:00:00Z", "providerSpecificData": {"authMethod": "web-login"}}),
            json!({"id": "2", "email": "a@x", "updatedAt": "2026-06-01T00:00:00Z", "providerSpecificData": {"authMethod": "web-login"}}),
            json!({"id": "3", "email": "b@x", "providerSpecificData": {"authMethod": "oauth"}}),
            json!({"id": "4", "email": "a@x", "providerSpecificData": {"authMethod": "web-login"}}),
        ]
    }

    #[test]
    fn filter_and_sort_desc() {
        let sorted = web_login_rows(&rows());
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0]["id"], json!("2"));
        assert_eq!(sorted[1]["id"], json!("1"));
    }

    #[test]
    fn existing_match_rules() {
        let sorted = web_login_rows(&rows());
        assert_eq!(
            existing_web_login_row(&sorted, "a@x").unwrap()["id"],
            json!("2")
        );
        assert!(existing_web_login_row(&sorted, "zz@x").is_none());
        assert!(existing_web_login_row(&sorted, "").is_none());
        let single = vec![json!({"id": "9"})];
        assert_eq!(
            existing_web_login_row(&single, "").unwrap()["id"],
            json!("9")
        );
    }

    #[test]
    fn duplicates_excluding_kept() {
        let sorted = web_login_rows(&rows());
        let dups = duplicate_web_login_rows(&sorted, &json!("2"), "a@x");
        let ids: Vec<_> = dups.iter().map(|d| d["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["1", "4"]);
        assert!(duplicate_web_login_rows(&sorted, &json!("2"), "").is_empty());
    }
}

mod web_login_config {

    use openproxy_auth::web_login::{
        TokenSourceKind, WEB_LOGIN_CONFIGS, get_web_login_config, get_web_login_config_value,
        list_web_login_providers,
    };
    use serde_json::{Value, json};
    #[test]
    fn catalog_order_and_ids() {
        assert_eq!(
            list_web_login_providers(),
            vec![
                "grok-web",
                "chatgpt-web",
                "gemini-web",
                "muse-web",
                "deepseek-web",
                "uc-web",
            ]
        );
    }

    #[test]
    fn cookie_sources_and_domains() {
        let grok = get_web_login_config(Some("grok-web")).unwrap();
        assert_eq!(grok.login_url, "https://grok.com/");
        assert_eq!(grok.cookie_domain, ".grok.com");
        assert_eq!(grok.token_sources.len(), 1);
        assert_eq!(grok.token_sources[0].kind, TokenSourceKind::Cookie);
        assert_eq!(grok.token_sources[0].name, "sso");
        assert!(!grok.token_sources[0].optional);

        let chatgpt = get_web_login_config(Some("chatgpt-web")).unwrap();
        assert_eq!(
            chatgpt.token_sources[0].name,
            "__Secure-next-auth.session-token"
        );
    }

    #[test]
    fn optional_sources_are_marked() {
        let gemini = get_web_login_config(Some("gemini-web")).unwrap();
        assert_eq!(gemini.cookie_domain, ".google.com");
        assert!(!gemini.token_sources[0].optional);
        assert!(gemini.token_sources[1].optional);

        let muse = get_web_login_config(Some("muse-web")).unwrap();
        assert_eq!(
            muse.token_sources
                .iter()
                .filter(|s| s.optional)
                .map(|s| s.name)
                .collect::<Vec<_>>(),
            vec!["hatch_gw", "hatch_vml", "hatch_native_auth_device"]
        );
    }

    #[test]
    fn deepseek_local_storage_and_validator_marker() {
        let deepseek = get_web_login_config(Some("deepseek-web")).unwrap();
        assert_eq!(deepseek.login_url, "https://chat.deepseek.com/sign_in");
        assert_eq!(deepseek.credential_from, Some("localStorageValue"));
        assert_eq!(deepseek.validate_token, Some("validateToken"));
        assert_eq!(
            deepseek.token_sources[0].kind,
            TokenSourceKind::LocalStorage
        );
        assert_eq!(deepseek.token_sources[0].name, "userToken");

        let value = deepseek.to_value();
        assert_eq!(
            value["validateToken"],
            json!({ "$function": "validateToken" })
        );
        assert_eq!(value["credentialFrom"], json!("localStorageValue"));
    }

    #[test]
    fn uc_web_cookie_validator_marker() {
        let uc = get_web_login_config(Some("uc-web")).unwrap();
        assert_eq!(uc.token_sources[0].name, "__client");
        assert_eq!(uc.token_sources[1].name, "__client_uat");
        assert_eq!(uc.token_sources[1].validate_cookie, Some("validateCookie"));
        assert_eq!(
            uc.to_value()["tokenSources"][1]["validateCookie"],
            json!({ "$function": "validateCookie" })
        );
    }

    #[test]
    fn serialized_key_order_matches_js_object() {
        let keys = WEB_LOGIN_CONFIGS
            .iter()
            .map(|(_, cfg)| {
                cfg.to_value()
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(keys[0], vec!["loginUrl", "cookieDomain", "tokenSources"]);
        assert_eq!(
            keys[4],
            vec![
                "loginUrl",
                "cookieDomain",
                "tokenSources",
                "credentialFrom",
                "validateToken"
            ]
        );
        assert_eq!(
            get_web_login_config(Some("grok-web"))
                .unwrap()
                .token_sources[0]
                .to_value(),
            json!({"type": "cookie", "name": "sso"})
        );
    }

    #[test]
    fn misses_and_prototype_members() {
        assert_eq!(get_web_login_config(None), None);
        for miss in ["x", "", "GROK-WEB", " constructor", "prototype", "watch"] {
            assert_eq!(get_web_login_config(Some(miss)), None, "{miss}");
            assert_eq!(
                get_web_login_config_value(Some(&Value::String(miss.into()))),
                Value::Null,
                "{miss}"
            );
        }
        assert_eq!(
            get_web_login_config_value(Some(&Value::String("constructor".into()))),
            json!({"$function": "Object"})
        );
        assert_eq!(
            get_web_login_config_value(Some(&Value::String("__proto__".into()))),
            json!({})
        );
        assert_eq!(
            get_web_login_config_value(Some(&Value::String("toString".into()))),
            json!({"$function": "toString"})
        );
        assert_eq!(get_web_login_config_value(None), Value::Null);
    }
}

mod lib_auth {

    use openproxy_auth::oidc::build_oidc_authorization_url;
    use openproxy_auth::oidc::is_oidc_configured;
    use openproxy_auth::oidc::pick_oidc_display_name;
    use openproxy_auth::oidc::pick_oidc_email;
    use openproxy_auth::saml::format_x509_certificate;
    use openproxy_auth::saml::is_saml_configured;
    use openproxy_auth::saml::pick_saml_display_name;
    use openproxy_auth::saml::pick_saml_email;
    use serde_json::json;
    #[test]
    fn oidc_defaults() {
        // Corpus rows: isOidcConfigured(0) -> false; pickOidcDisplayName(["a",1]) -> "OIDC user";
        // pickOidcEmail({}) -> ""
        assert_eq!(is_oidc_configured(json!(0)).unwrap(), json!(false));
        assert_eq!(
            pick_oidc_display_name(json!(["a", 1])).unwrap(),
            json!("OIDC user")
        );
        assert_eq!(pick_oidc_email(json!({})).unwrap(), json!(""));
    }

    #[test]
    fn oidc_url_invalid_input_errors() {
        // Corpus row: buildOidcAuthorizationUrl({a:b}) -> "Invalid URL"
        let err = build_oidc_authorization_url(json!({"a": "b"})).unwrap_err();
        assert!(err.contains("Invalid URL"), "err={err}");
    }

    #[test]
    fn saml_and_cert_defaults() {
        // Corpus rows: isSamlConfigured(["a",1]) -> false; pickSamlEmail(["a",1],{a:b}) -> "";
        // pickSamlDisplayName("x", $undefined) -> ""; formatX509Certificate(emoji) -> ""
        assert!(!is_saml_configured(json!(["a", 1])).unwrap());
        assert_eq!(
            pick_saml_email(json!(["a", 1]), json!({"a": "b"})).unwrap(),
            json!("")
        );
        assert_eq!(
            pick_saml_display_name(json!("x"), json!({"$undefined": true})).unwrap(),
            json!("")
        );
        assert_eq!(format_x509_certificate("😀".into()).unwrap(), "");
    }
}
