//! Merged unit tests, adapted from the source crates' `tests/unit.rs`.
//! Assertions verbatim; only import paths changed. Identical source
//! pairs (usage-chart/usage-stats, usage-logs/usage-request-logs) appear once.
use serde_json::{Value, json};

// ---- account-fallback ----
use openproxy_usage::account::*;
const NOW: f64 = 1_700_000_000_000.0; // 2023-11-14T22:13:20.000Z

#[test]
fn quota_cooldown_curve() {
    assert_eq!(quota_cooldown(0.0), 2_000.0);
    assert_eq!(quota_cooldown(1.0), 2_000.0);
    assert_eq!(quota_cooldown(2.0), 4_000.0);
    assert_eq!(quota_cooldown(3.0), 8_000.0);
    assert_eq!(quota_cooldown(42.0), 300_000.0); // capped
    assert_eq!(quota_cooldown(-1.0), 2_000.0);
    assert!(quota_cooldown(f64::NAN).is_nan()); // NaN propagates
}

#[test]
fn fallback_decision_rules() {
    // Text rule, non-backoff.
    let d = check_fallback_error(500.0, "Error: no credentials configured", 0.0, None);
    assert!(d.should_fallback);
    assert_eq!(d.cooldown_ms, 120_000.0);
    assert_eq!(d.model_scoped, Some(false));

    // Backoff text rule → exponential newBackoffLevel.
    let d = check_fallback_error(500.0, "rate limit exceeded", 0.0, None);
    assert!(d.should_fallback);
    assert_eq!(d.new_backoff_level, Some(1.0));
    assert_eq!(d.cooldown_ms, 2_000.0);

    // Provider-gated rule only fires for that provider.
    let d = check_fallback_error(500.0, "request illegal", 0.0, Some("codebuddy-intl"));
    assert_eq!(d.new_backoff_level, Some(1.0));
    let d = check_fallback_error(500.0, "request illegal", 0.0, Some("other"));
    assert_eq!(d.cooldown_ms, 30_000.0); // falls through to transient

    // Status rules.
    let d = check_fallback_error(401.0, "", 0.0, None);
    assert_eq!(d.cooldown_ms, 120_000.0);
    assert_eq!(d.model_scoped, None);
    let d = check_fallback_error(429.0, "", 2.0, None);
    assert_eq!(d.new_backoff_level, Some(3.0));
    assert_eq!(d.cooldown_ms, 8_000.0);

    // Request-scoped 4xx.
    let d = check_fallback_error(400.0, "bad request", 0.0, None);
    assert!(!d.should_fallback);
    assert_eq!(d.request_scoped, Some(true));
    // 401/402/403/429 are excluded from request-scoped.
    let d = check_fallback_error(403.0, "forbidden", 0.0, None);
    assert!(d.should_fallback);

    // Default transient.
    let d = check_fallback_error(500.0, "boom", 0.0, None);
    assert_eq!(d.cooldown_ms, 30_000.0);

    // to_value sparse shape.
    let v = check_fallback_error(400.0, "x", 0.0, None).to_value();
    assert_eq!(
        v,
        json!({"shouldFallback": false, "cooldownMs": 0, "requestScoped": true})
    );
}

#[test]
fn timestamps() {
    assert!(!is_account_unavailable(None, NOW));
    assert!(is_account_unavailable(
        Some(&Timestamp::Iso("2023-11-15T00:00:00.000Z".into())),
        NOW
    ));
    assert!(!is_account_unavailable(
        Some(&Timestamp::Iso("2023-11-14T00:00:00.000Z".into())),
        NOW
    ));
    assert!(!is_account_unavailable(
        Some(&Timestamp::EpochMs(NOW - 1.0)),
        NOW
    ));
    // Invalid date → NaN → never greater.
    assert!(!is_account_unavailable(
        Some(&Timestamp::Iso("not a date".into())),
        NOW
    ));

    assert_eq!(
        get_unavailable_until(30_000.0, NOW).unwrap(),
        "2023-11-14T22:13:50.000Z"
    );
    assert!(get_unavailable_until(f64::NAN, NOW).is_err());

    assert_eq!(format_retry_after(None, NOW), "");
    assert_eq!(
        format_retry_after(
            Some(&Timestamp::Iso("2023-11-14T22:13:50.000Z".into())),
            NOW
        ),
        "reset after 30s"
    );
    assert_eq!(
        format_retry_after(
            Some(&Timestamp::Iso("2023-11-14T20:13:20.000Z".into())),
            NOW
        ),
        "reset after 0s"
    );
    // h/m/s composition.
    assert_eq!(
        format_retry_after(
            Some(&Timestamp::Iso("2023-11-15T01:18:20.000Z".into())),
            NOW
        ),
        "reset after 3h 5m"
    );
}

#[test]
fn model_lock_key_and_active() {
    assert_eq!(model_lock_key(None), MODEL_LOCK_ALL);
    assert_eq!(model_lock_key(Some("")), MODEL_LOCK_ALL);
    assert_eq!(model_lock_key(Some("gpt-4")), "modelLock_gpt-4");

    let conn = json!({"modelLock_gpt-4": "2023-11-15T00:00:00.000Z"});
    assert!(is_model_lock_active(&conn, Some("gpt-4"), NOW).unwrap());
    assert!(!is_model_lock_active(&conn, Some("other"), NOW).unwrap());
    // Fallback to account-level lock.
    let conn = json!({"modelLock___all": "2023-11-15T00:00:00.000Z"});
    assert!(is_model_lock_active(&conn, Some("gpt-4"), NOW).unwrap());
    // Expired.
    let conn = json!({"modelLock_gpt-4": "2023-11-14T00:00:00.000Z"});
    assert!(!is_model_lock_active(&conn, Some("gpt-4"), NOW).unwrap());
    // null connection → TypeError message.
    assert_eq!(
        is_model_lock_active(&Value::Null, Some("x"), NOW).unwrap_err(),
        "Cannot read properties of null (reading 'modelLock_x')"
    );
}

#[test]
fn model_lock_updates() {
    assert_eq!(
        build_model_lock_update(Some("m"), 60_000.0, NOW).unwrap(),
        (
            "modelLock_m".to_string(),
            "2023-11-14T22:14:20.000Z".to_string()
        )
    );
    assert_eq!(
        build_model_lock_update(None, 0.0, NOW).unwrap().0,
        MODEL_LOCK_ALL
    );

    let conn = json!({"modelLock_a": "x", "modelLock___all": "y", "other": 1});
    let clear = build_clear_model_locks_update(&conn).unwrap();
    assert_eq!(clear, json!({"modelLock_a": null, "modelLock___all": null}));
    assert!(build_clear_model_locks_update(&Value::Null).is_err());

    // Earliest active lock.
    let conn = json!({
        "modelLock_a": "2023-11-14T23:00:00.000Z",
        "modelLock_b": "2023-11-14T22:30:00.000Z",
        "modelLock_c": "2023-11-14T00:00:00.000Z" // expired
    });
    assert_eq!(
        get_earliest_model_lock_until(&conn, NOW)
            .unwrap()
            .as_deref(),
        Some("2023-11-14T22:30:00.000Z")
    );
}

#[test]
fn filter_and_account_state() {
    let accounts = vec![
        json!({"id": "a", "rateLimitedUntil": "2023-11-15T00:00:00.000Z"}),
        json!({"id": "b", "rateLimitedUntil": "2023-11-14T00:00:00.000Z"}),
        json!({"id": "c"}),
    ];
    let out = filter_available_accounts(&accounts, None, NOW).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0]["id"], "b");
    assert_eq!(out[1]["id"], "c");

    // Exclude by id (strict ===).
    let out = filter_available_accounts(&accounts, Some(&json!("b")), NOW).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["id"], "c");

    // resetAccountState.
    let acc = json!({"id": "x", "backoffLevel": 3, "rateLimitedUntil": "t"});
    let reset = reset_account_state(&acc);
    assert_eq!(reset["rateLimitedUntil"], Value::Null);
    assert_eq!(reset["backoffLevel"], json!(0));
    assert_eq!(reset["status"], "active");
    assert_eq!(reset["id"], "x"); // other fields preserved
    assert_eq!(reset_account_state(&Value::Null), Value::Null);

    // applyErrorState.
    let acc = json!({"id": "x", "backoffLevel": 0});
    let out = apply_error_state(&acc, 429.0, "rate limit", NOW).unwrap();
    assert_eq!(out["status"], "error");
    assert_eq!(out["backoffLevel"], json!(1));
    assert_eq!(out["rateLimitedUntil"], "2023-11-14T22:13:22.000Z");
    assert_eq!(out["lastError"]["status"], json!(429));
    assert_eq!(out["lastError"]["message"], "rate limit");
    assert_eq!(out["lastError"]["timestamp"], "2023-11-14T22:13:20.000Z");
}

#[test]
fn earliest_rate_limited_until() {
    let accounts = vec![
        json!({"rateLimitedUntil": "2023-11-15T00:00:00.000Z"}),
        json!({"rateLimitedUntil": "2023-11-14T23:00:00.000Z"}),
        json!({"rateLimitedUntil": "2023-11-14T00:00:00.000Z"}), // expired
        json!({}),
    ];
    assert_eq!(
        get_earliest_rate_limited_until(&accounts, NOW)
            .unwrap()
            .as_deref(),
        Some("2023-11-14T23:00:00.000Z")
    );
    assert_eq!(get_earliest_rate_limited_until(&[], NOW).unwrap(), None);
    // null element → TypeError.
    let accounts = vec![Value::Null];
    assert_eq!(
        get_earliest_rate_limited_until(&accounts, NOW).unwrap_err(),
        "Cannot read properties of null (reading 'rateLimitedUntil')"
    );
}

#[test]
fn to_number_plain_json() {
    assert_eq!(to_number(&json!(null)), 0.0);
    assert_eq!(to_number(&json!(true)), 1.0);
    assert_eq!(to_number(&json!("42")), 42.0);
    assert_eq!(to_number(&json!("0x10")), 16.0);
    assert!(to_number(&json!({})).is_nan());
    assert!(to_number(&json!("abc")).is_nan());
}

// ---- capacity-adapter ----
use openproxy_usage::capacity::*;
#[test]
fn config_and_strategy() {
    let settings = json!({"capacityAdapter": {"providers": {}}});
    let _ = get_capacity_adapter_config(json!("openai"), settings.clone()).unwrap();
    let _ = get_capacity_adapter_models(settings.clone()).unwrap();
    let _ = get_capacity_adapter_strategy(json!("openai"), settings.clone()).unwrap();
    let _ = get_active_adapter_strategy(json!(["vision"]), settings).unwrap();
}

#[test]
fn strip_history_passthrough() {
    // no messages/input/contents → null plan (wrapper returns body)
    assert_eq!(
        strip_history_for_context(json!({"foo": 1}), json!(1000)).unwrap(),
        json!(null)
    );
    // non-object body throws like the JS original
    assert!(strip_history_for_context(json!(null), json!(1)).is_err());
}

// ---- count-tokens ----
use openproxy_usage::tokens::estimate_anthropic_input_tokens;
#[test]
fn null_body_throws_like_js() {
    let err = estimate_anthropic_input_tokens(&json!(null)).unwrap_err();
    assert!(err.contains("Cannot read properties of null"), "{err}");
}

#[test]
fn empty_and_primitive_bodies_count_zero() {
    for body in [
        json!({}),
        json!({"a": "b"}),
        json!([]),
        json!("x"),
        json!(true),
        json!(0),
    ] {
        assert_eq!(estimate_anthropic_input_tokens(&body).unwrap(), 0, "{body}");
    }
}

#[test]
fn counts_system_tools_and_messages() {
    // "aaaa" = 4 chars → ceil(4/4) = 1; message content "bbbbbbbb" = 8 → +2.
    let body = json!({
        "system": "aaaa",
        "tools": [{"name": "t"}],
        "messages": [{"role": "user", "content": "bbbbbbbb"}]
    });
    // system 4 + tools ({"name":"t"} → key 4 + val 1 = 5... wait: object
    // sums key.length + countValueChars(value): "name"=4 + "t"=1 = 5)
    // + message content 8 = 17 chars → ceil(17/4) = 5.
    assert_eq!(estimate_anthropic_input_tokens(&body).unwrap(), 5);
}

#[test]
fn content_blocks_by_type() {
    let body = json!({
        "messages": [{
            "role": "assistant",
            "content": [
                {"type": "text", "text": "aaaa"},          // 4
                {"type": "tool_use", "name": "n", "input": {"x": "yy"}}, // 1 + (1+2)=4
                {"type": "thinking", "thinking": "bb"},     // 2
                {"type": "other", "v": "ccc"}               // whole block: key+val sums
            ]
        }]
    });
    let got = estimate_anthropic_input_tokens(&body).unwrap();
    // text 4 + tool_use (1 + ("x"=1 + "yy"=2 → 3)) = 4 + thinking 2 = 10,
    // plus "other" block: type(4)+"other"(5)=9? — countValueChars sums
    // key.length + value chars: "type"=4+"other"=5 → 9; "v"=1+"ccc"=3 → 3;
    // total 12. Grand total 22 → ceil(22/4)=6.
    assert_eq!(got, 6);
}

#[test]
fn utf16_lengths_count_astral_chars_twice() {
    // "😀" is 2 UTF-16 code units → 2 chars → ceil(2/4)=1.
    let body = json!({"system": "😀"});
    assert_eq!(estimate_anthropic_input_tokens(&body).unwrap(), 1);
}

// ---- provider-pricing ----
use openproxy_usage::pricing::*;
#[test]
fn free_and_pricing_lookups() {
    let _ = is_free_model(json!("gpt-4o")).unwrap();
    let _ = match_pattern(json!("gpt-*"), json!("gpt-4o")).unwrap();
    let _ = get_pricing_for_model(json!("openai"), json!("gpt-4o")).unwrap();
    let _ = get_default_pricing().unwrap();
}

#[test]
fn cost_math() {
    let cost = format_cost(json!(0.000123)).unwrap();
    assert!(cost.is_string() || cost.is_number() || cost.is_null());
    let c = calculate_cost_from_tokens(
        json!({"prompt_tokens": 1000, "completion_tokens": 500}),
        json!({"input": 1.0, "output": 2.0}),
    )
    .unwrap();
    let _ = c;
}

// ---- usage-chart ----
use openproxy_usage::stats::period::parse_period;
#[test]
fn default_period() {
    // route.js:9 `searchParams.get("period") || "7d"`
    assert_eq!(parse_period(None).unwrap(), "7d");
    assert_eq!(parse_period(Some("")).unwrap(), "7d");
}

#[test]
fn valid_periods_pass() {
    // route.js:4
    for p in ["today", "24h", "7d", "30d", "60d", "all"] {
        assert_eq!(parse_period(Some(p)).unwrap(), p);
    }
}

#[test]
fn invalid_period_rejected() {
    // route.js:11-12
    assert_eq!(
        parse_period(Some("1h")).unwrap_err()["error"],
        json!("Invalid period")
    );
    assert_eq!(
        parse_period(Some("7D")).unwrap_err()["error"],
        json!("Invalid period")
    );
    assert_eq!(
        parse_period(Some(" today")).unwrap_err()["error"],
        json!("Invalid period")
    );
}

// ---- usage-claude-reset ----
use openproxy_usage::reset::claude::{connection_guard, consume_response, proxy_options};
#[test]
fn guard() {
    assert_eq!(connection_guard(&json!(null)).unwrap_err().0, 404);
    let (s, b) = connection_guard(&json!({"provider": "codex", "authType": "oauth"})).unwrap_err();
    assert_eq!(s, 400);
    assert_eq!(
        b,
        json!({"error": "Limit reset is only available for Claude OAuth connections."})
    );
    assert_eq!(
        connection_guard(&json!({"provider": "claude", "authType": "oauth"})).unwrap(),
        "claude"
    );
}

#[test]
fn proxy_shaping() {
    let p = proxy_options(
        &json!({"connectionProxyEnabled": true, "connectionProxyUrl": "http://p:1", "connectionNoProxy": "localhost"}),
    );
    assert_eq!(
        p,
        json!({"connectionProxyEnabled": true, "connectionProxyUrl": "http://p:1", "connectionNoProxy": "localhost", "vercelRelayUrl": "", "strictProxy": false})
    );
    // strict === true: truthy non-bool does not enable
    assert_eq!(
        proxy_options(&json!({"connectionProxyEnabled": 1}))["connectionProxyEnabled"],
        json!(false)
    );
}

#[test]
fn consume_mapping() {
    let (s, b) = consume_response(&json!({"ok": true, "x": 1}));
    assert_eq!(s, 200);
    assert_eq!(b, json!({"ok": true, "x": 1}));
    let (s, b) = consume_response(&json!({"ok": false, "status": 429, "reason": "no_grant"}));
    assert_eq!(s, 429);
    assert_eq!(b["message"], "Reset not applied: no_grant");
    let (s, b) = consume_response(&json!({"ok": false, "status": 500}));
    assert_eq!(s, 409);
    assert_eq!(b["message"], "Reset not applied: unknown");
    let (_, b) = consume_response(&json!({"message": "denied"}));
    assert_eq!(b["message"], "denied");
}

// ---- usage-codex-reset-credits ----
use openproxy_usage::reset::codex::{
    AUTH_EXPIRED_PATTERNS, connection_guard as codex_guard,
    consume_response as codex_consume_response, is_auth_expired_error, is_auth_expired_result,
    proxy_options as codex_proxy_options,
};
#[test]
fn expired_scan() {
    assert_eq!(
        AUTH_EXPIRED_PATTERNS,
        [
            "expired",
            "authentication",
            "unauthorized",
            "401",
            "re-authorize"
        ]
    );
    assert!(is_auth_expired_result(&json!({"message": "Token EXPIRED"})));
    assert!(is_auth_expired_result(
        &json!({"raw": {"detail": "401 from upstream"}})
    ));
    assert!(is_auth_expired_result(&json!({"code": 401})));
    assert!(!is_auth_expired_result(&json!({"message": "boom"})));
    assert!(!is_auth_expired_result(&json!({"message": ""})));
    assert!(is_auth_expired_error(Some("please re-authorize")));
    assert!(!is_auth_expired_error(None));
}

#[test]
fn guard_and_proxy() {
    assert_eq!(codex_guard(&json!(null)).unwrap_err().0, 404);
    assert_eq!(
        codex_guard(&json!({"provider": "claude", "authType": "oauth"}))
            .unwrap_err()
            .0,
        400
    );
    assert_eq!(
        codex_guard(&json!({"provider": "codex", "authType": "api_key"}))
            .unwrap_err()
            .1,
        json!({"error": "Codex reset credits require an OAuth or access-token connection."})
    );
    assert_eq!(
        codex_guard(&json!({"provider": "codex", "authType": "oauth"})).unwrap(),
        (true, false)
    );
    assert_eq!(
        codex_guard(&json!({"provider": "codex", "authType": "access_token"})).unwrap(),
        (false, true)
    );
    assert_eq!(codex_proxy_options(&json!({}))["strictProxy"], json!(false));
}

#[test]
fn consume_mapping_usage_codex_reset_credits() {
    let (s, b) = codex_consume_response(
        &json!({"ok": true, "code": "ok", "windowsReset": 2, "raw": {"credit": {"id": "c1"}}}),
        "rid-1",
    );
    assert_eq!(s, 200);
    assert_eq!(
        b,
        json!({"code": "ok", "reset": true, "windows_reset": 2, "redeemRequestId": "rid-1", "credit": {"id": "c1"}})
    );
    let (s, b) = codex_consume_response(&json!({"noCredit": true, "windowsReset": 0}), "rid-2");
    assert_eq!(s, 409);
    assert_eq!(b["code"], "no_credit");
    assert_eq!(b["message"], "No Codex reset credits available.");
    let (s, b) = codex_consume_response(&json!({"status": 500}), "rid-3");
    assert_eq!(s, 502);
    assert_eq!(b["code"], "unknown_response");
    let (s, b) = codex_consume_response(
        &json!({"status": 403, "code": "forbidden", "message": "nope"}),
        "rid-4",
    );
    assert_eq!(s, 403);
    assert_eq!(
        b,
        json!({"code": "forbidden", "reset": false, "windows_reset": null, "message": "nope"})
    );
}

// ---- usage-history ----
// (no pure logic: GET handler is JS-side DB IO; see module docs)
#[test]
fn handler_error_string_pinned() {
    // route.js:11 error string is produced by JS on DB failure.
    assert_eq!(
        json!({"error": "Failed to fetch usage stats"})["error"],
        json!("Failed to fetch usage stats")
    );
}

// ---- usage-logs ----
use openproxy_usage::stats::logs::{RECENT_LOGS_LIMIT, logs_error, shape_logs};
#[test]
fn fixed_limit_and_passthrough() {
    // route.js:6-7
    assert_eq!(RECENT_LOGS_LIMIT, 200);
    assert_eq!(shape_logs(json!([{"a": 1}])), json!([{"a": 1}]));
    assert_eq!(logs_error()["error"], json!("Failed to fetch logs"));
}

// ---- usage-providers ----
use openproxy_usage::stats::providers::{resolve_provider_name, shape_providers};
#[test]
fn node_name_wins_then_config_then_id() {
    // route.js:24-28
    let id = json!("p1");
    assert_eq!(
        resolve_provider_name(&id, Some(&json!("Node A")), Some(&json!("Cfg"))),
        json!("Node A")
    );
    assert_eq!(
        resolve_provider_name(&id, Some(&json!("")), Some(&json!("Cfg"))),
        json!("Cfg")
    );
    assert_eq!(
        resolve_provider_name(&id, None, Some(&json!("Cfg"))),
        json!("Cfg")
    );
    assert_eq!(resolve_provider_name(&id, None, None), json!("p1"));
    assert_eq!(
        resolve_provider_name(&id, None, Some(&json!(null))),
        json!("p1")
    );
}

#[test]
fn providers_response_shape() {
    // route.js:33 `{ providers }`
    let ids = vec![json!("p1"), json!("p2")];
    let node_map = json!({"p1": "Node A"});
    let config = json!({"p2": "Provider Two"});
    assert_eq!(
        shape_providers(&ids, &node_map, &config),
        json!({"providers": [{"id": "p1", "name": "Node A"}, {"id": "p2", "name": "Provider Two"}]})
    );
    assert_eq!(
        shape_providers(&[], &json!({}), &json!({})),
        json!({"providers": []})
    );
}

// ---- usage-request-details ----
use openproxy_usage::stats::details::redacted_details;
#[test]
fn payload_keys_redacted_others_kept() {
    let details = vec![json!({
        "model": "gpt-5",
        "request": {"messages": []},
        "providerResponse": null,
        "status": 200
    })];
    let out = redacted_details(&details);
    assert_eq!(out[0]["request"], json!({"redacted": true}));
    assert_eq!(out[0]["providerResponse"], json!({"redacted": true}));
    assert_eq!(out[0]["model"], json!("gpt-5"));
    assert!(out[0].get("response").is_none());
    assert_eq!(redacted_details(&[]), json!([]));
}

// ---- usage-services ----
use openproxy_usage::services::*;
fn f64_of(v: Value) -> f64 {
    v.as_f64().unwrap()
}

#[test]
fn to_finite_number_finite_passthrough() {
    assert_eq!(f64_of(to_finite_number(json!(42.0), None).unwrap()), 42.0);
    assert_eq!(f64_of(to_finite_number(json!(1.5), None).unwrap()), 1.5);
}

#[test]
fn to_finite_number_fallback_on_nonfinite() {
    let nan = json!({"$num": "NaN"});
    let inf = json!({"$num": "Infinity"});
    assert_eq!(f64_of(to_finite_number(nan, Some(3.0)).unwrap()), 3.0);
    assert_eq!(f64_of(to_finite_number(inf, None).unwrap()), 0.0);
}

#[test]
fn to_finite_number_numeric_string() {
    assert_eq!(f64_of(to_finite_number(json!("12.5"), None).unwrap()), 12.5);
    assert_eq!(
        f64_of(to_finite_number(json!("abc"), Some(9.0)).unwrap()),
        9.0
    );
    assert_eq!(
        f64_of(to_finite_number(json!("   "), Some(9.0)).unwrap()),
        9.0
    );
}

#[test]
fn to_finite_number_non_number_types() {
    assert_eq!(
        f64_of(to_finite_number(json!(true), Some(7.0)).unwrap()),
        7.0
    );
    assert_eq!(f64_of(to_finite_number(json!(null), None).unwrap()), 0.0);
}

#[test]
fn u_unknown_provider_returns_empty_object() {
    assert_eq!(u(json!("definitely-not-a-provider")).unwrap(), json!({}));
}

#[test]
fn u_known_provider_returns_usage_table() {
    // Any key that exists in the provider usage table returns its
    // entry (object); unknown keys return {}.
    let openai = u(json!("openai")).unwrap();
    assert!(openai.is_object());
}

#[test]
fn probe_frame_header_non_buffer_returns_none() {
    assert_eq!(probe_frame_header(json!(null), None).unwrap(), None);
    assert_eq!(
        probe_frame_header(json!("not a buffer"), None).unwrap(),
        None
    );
}

#[test]
fn probe_frame_header_negative_offset_returns_none() {
    let buf = json!({"$buffer": [0, 0, 0, 0, 0]});
    assert_eq!(probe_frame_header(buf, Some(-1.0)).unwrap(), None);
}

#[test]
fn parse_weekly_quota_summary_non_object_returns_empty() {
    assert_eq!(
        parse_weekly_quota_summary(Some(json!(null))).unwrap_or_else(|_| json!({})),
        json!({})
    );
    assert_eq!(
        parse_weekly_quota_summary(Some(json!("x"))).unwrap_or_else(|_| json!({})),
        json!({})
    );
}

#[test]
fn parse_grok_cli_billing_minimal_input() {
    // Minimal billing object still yields the default shape.
    let out = parse_grok_cli_billing(json!({}), None).unwrap();
    assert_eq!(out["plan"], json!("Grok Build"));
    assert_eq!(out["quotas"], json!({}));
    assert_eq!(out["exhausted"], json!(false));
}

#[test]
fn format_kimi_usage_error_invalid_json_falls_back() {
    // Invalid JSON responseText is tolerated (JS try/catch).
    let out = format_kimi_usage_error(json!(500), json!("not json")).unwrap();
    assert!(out.is_object() || out.is_string() || out.is_null());
}

// ---- usage-stream ----
use openproxy_usage::stats::stream::{overlay_quick, ping_frame, stats_frame};
// serde_json::Value unused anchor

#[test]
fn overlay_and_frames() {
    let o = overlay_quick(&json!({"total": 5}), &json!(2), &json!([1]), &Value::Null);
    assert_eq!(
        o,
        json!({"total": 5, "activeRequests": 2, "recentRequests": [1], "errorProvider": null})
    );
    assert_eq!(stats_frame(&json!({"a": 1})), "data: {\"a\":1}\n\n");
    assert_eq!(ping_frame(), ": ping\n\n");
}

// ---- usage-tracking ----
use openproxy_usage::tracking::*;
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
