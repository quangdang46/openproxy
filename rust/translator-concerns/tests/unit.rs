//! Typed-API unit tests for `translator-concerns` — domain semantics the
//! recorded corpus under-covers (typed narrowing, decoded results, entropy).

use serde_json::{Value, json};

use concerns_rs::{
    DataUri, Entropy, ThinkingOverride, apply_thinking, budget_to_effort, budget_to_level,
    canonicalize_kiro_conversation, collapse_text_parts, default_claude_tool_type,
    effort_to_budget, effort_to_thinking_level, encode_data_uri, ensure_tool_call_ids,
    extract_reasoning_text, extract_thinking, fallback_tool_call_id, fix_missing_tool_responses,
    generate_tool_call_id, get_tool_call_ids, has_tool_results, kiro_empty_user_content,
    lift_reasoning_aliases, normalize_kiro_tool_specs, open_ai_completion_to_claude_message,
    parse_data_uri, parse_suffix, reasoning_delta, safe_parse_json,
    should_default_claude_tool_type, strip_thinking_suffix, to_open_ai_finish,
    validate_kiro_conversation,
};

#[test]
fn finish_reason_mapping() {
    assert_eq!(
        to_open_ai_finish(&json!("end_turn"), "claude").unwrap(),
        json!("stop")
    );
    assert_eq!(
        to_open_ai_finish(&json!("max_tokens"), "claude").unwrap(),
        json!("length")
    );
    assert_eq!(
        to_open_ai_finish(&json!("tool_use"), "claude").unwrap(),
        json!("tool_calls")
    );
    // Unknown format echoes a truthy reason, "stop" for falsy.
    assert_eq!(
        to_open_ai_finish(&json!("weird"), "openai").unwrap(),
        json!("weird")
    );
    assert_eq!(
        to_open_ai_finish(&Value::Null, "openai").unwrap(),
        json!("stop")
    );
}

#[test]
fn data_uri_roundtrip() {
    assert_eq!(
        encode_data_uri("image/png", "aGk=").unwrap(),
        "data:image/png;base64,aGk="
    );
    assert_eq!(
        parse_data_uri("data:text/plain;base64,aGk=").unwrap(),
        Some(DataUri {
            mime_type: "text/plain".into(),
            base64: "aGk=".into(),
        })
    );
    assert_eq!(parse_data_uri("not a uri").unwrap(), None);
    assert_eq!(parse_data_uri("data:x;base64,").unwrap(), None);
}

#[test]
fn safe_parse_json_fallback_and_overflow() {
    assert_eq!(
        safe_parse_json("{\"a\":1}", &json!(null)).unwrap(),
        json!({"a":1})
    );
    assert_eq!(safe_parse_json("nope", &json!("fb")).unwrap(), json!("fb"));
    // JSON.parse accepts f64-overflow literals -> Infinity ($num marker).
    let v = safe_parse_json("1e999", &json!(null)).unwrap();
    assert_eq!(v, json!({"$num": "Infinity"}));
}

#[test]
fn reasoning_helpers() {
    let d = reasoning_delta(&json!("thinking…"), Some(true)).unwrap();
    assert_eq!(d["role"], json!("assistant"));
    assert_eq!(d["reasoning_content"], json!("thinking…"));

    let delta = json!({"reasoning": "deep"});
    assert_eq!(
        lift_reasoning_aliases(&delta).unwrap()["reasoning_content"],
        json!("deep")
    );
    assert_eq!(extract_reasoning_text(&delta).unwrap(), "deep");
    assert_eq!(extract_reasoning_text(&json!("x")).unwrap(), "");
}

#[test]
fn thinking_level_budget_mapping() {
    assert_eq!(effort_to_budget("high").unwrap(), Some(24576.0));
    assert_eq!(effort_to_budget("bogus").unwrap(), None);
    assert_eq!(effort_to_thinking_level("xhigh").unwrap(), "high");
    assert_eq!(effort_to_thinking_level("off").unwrap(), "minimal");

    assert_eq!(budget_to_level(Some(100.0)).as_deref(), Some("minimal"));
    assert_eq!(budget_to_level(Some(10000.0)).as_deref(), Some("medium"));
    assert_eq!(budget_to_level(Some(20000.0)).as_deref(), Some("high"));
    assert_eq!(budget_to_level(Some(0.0)), None);
    assert_eq!(budget_to_level(None), None);
    assert_eq!(budget_to_effort(Some(5000.0)).as_deref(), Some("medium"));
    assert_eq!(budget_to_effort(Some(-1.0)), None);
}

#[test]
fn suffix_parsing() {
    assert_eq!(strip_thinking_suffix("claude-x(high)").unwrap(), "claude-x");
    assert_eq!(strip_thinking_suffix("plain").unwrap(), "plain");

    let p = parse_suffix("claude-x(high)").unwrap();
    assert_eq!(p.clean_model, "claude-x");
    assert_eq!(p.override_, Some(ThinkingOverride::Level("high".into())));

    let p = parse_suffix("m(4096)").unwrap();
    assert_eq!(p.override_, Some(ThinkingOverride::Budget(4096.0)));
    let p = parse_suffix("m(none)").unwrap();
    assert_eq!(p.override_, Some(ThinkingOverride::Disabled));
    let p = parse_suffix("m").unwrap();
    assert_eq!(p.clean_model, "m");
    assert_eq!(p.override_, None);
}

#[test]
fn thinking_extraction_shapes() {
    // Claude output_config.effort
    let claude = json!({"output_config": {"effort": "high"}});
    let t = extract_thinking(&claude).unwrap().unwrap();
    assert_eq!(t["mode"], json!("level"));
    // Gemini thinkingConfig.thinkingBudget < 0 -> auto
    let gemini = json!({"thinkingConfig": {"thinkingBudget": -1}});
    assert_eq!(
        extract_thinking(&gemini).unwrap().unwrap()["mode"],
        json!("auto")
    );
    // Qwen enable_thinking false -> none
    let qwen = json!({"enable_thinking": false});
    assert_eq!(
        extract_thinking(&qwen).unwrap().unwrap()["mode"],
        json!("none")
    );
    assert_eq!(extract_thinking(&json!({})).unwrap(), None);
}

#[test]
fn tool_call_ids() {
    assert_eq!(
        generate_tool_call_id(Some(3.0), Some(1.0), Some("get.weather")).unwrap(),
        "call_msg3_tc1_getweather"
    );
    assert_eq!(
        generate_tool_call_id(None, None, None).unwrap(),
        "call_msg0_tc0"
    );

    let msg = json!({
        "role": "assistant",
        "tool_calls": [{"id": "call_1"}, {"id": ""}, {"id": "call_2"}],
        "content": [{"type": "tool_use", "id": "tu_1"}, {"type": "text"}]
    });
    let ids = get_tool_call_ids(&msg).unwrap();
    assert_eq!(ids, vec![json!("call_1"), json!("call_2"), json!("tu_1")]);
    assert!(
        get_tool_call_ids(&json!({"role": "user"}))
            .unwrap()
            .is_empty()
    );

    assert!(
        has_tool_results(
            &json!({"role": "tool", "tool_call_id": "call_1"}),
            &json!(["call_1"]),
        )
        .unwrap()
    );
    assert!(
        !has_tool_results(
            &json!({"role": "tool", "tool_call_id": "call_9"}),
            &json!(["call_1"]),
        )
        .unwrap()
    );
}

#[test]
fn claude_tool_type_default() {
    let tools =
        json!([{"function": {"name": "a"}}, {"type": "function", "function": {"name": "b"}}]);
    let out = default_claude_tool_type(&tools).unwrap();
    assert_eq!(out[0]["type"], json!("custom"));
    assert_eq!(out[1]["type"], json!("function"));

    let providers = json!({"p": {"quirks": {"requireClaudeToolType": true}}});
    assert!(
        should_default_claude_tool_type(&json!("p"), &json!("claude"), &json!([{}]), &providers,)
            .unwrap()
    );
    assert!(
        !should_default_claude_tool_type(&json!("p"), &json!("openai"), &json!([{}]), &providers,)
            .unwrap()
    );
}

#[test]
fn kiro_helpers() {
    assert_eq!(kiro_empty_user_content(false).unwrap(), "continue");
    assert_eq!(
        kiro_empty_user_content(true).unwrap(),
        "Tool results provided."
    );

    let specs = json!([{"toolSpecification": {"name": "get_weather", "inputSchema": {"json": {"type": "object"}}}}]);
    let norm = normalize_kiro_tool_specs(&specs).unwrap();
    assert!(norm["specs"].is_array());

    let v = validate_kiro_conversation(
        &json!([]),
        &json!({"userInputMessage": {"content": "hi"}}),
        Some(&specs),
    )
    .unwrap();
    assert!(v.valid, "errors: {:?}", v.errors);
    // tool_specs: None models JS undefined -> [] (no TypeError).
    let v2 = validate_kiro_conversation(
        &json!([]),
        &json!({"userInputMessage": {"content": "hi"}}),
        None,
    )
    .unwrap();
    assert!(v2.valid);
    // Some(Null) preserves the JS TypeError.
    assert!(validate_kiro_conversation(&json!([]), &json!({}), Some(&Value::Null)).is_err());

    let canon = canonicalize_kiro_conversation(None).unwrap();
    assert!(canon["history"].is_array());
}

#[test]
fn collapse_text_parts_opts() {
    let parts = json!([{"type": "text", "text": "hello"}]);
    assert_eq!(collapse_text_parts(&parts, None).unwrap(), json!("hello"));
    // preserveCacheControl keeps the part array.
    let cc = json!([{"type": "text", "text": "hi", "cache_control": {"type": "ephemeral"}}]);
    let opts = json!({"preserveCacheControl": true});
    assert_eq!(collapse_text_parts(&cc, Some(&opts)).unwrap(), cc);
    // null opts -> JS TypeError preserved via Some(&Value::Null).
    assert!(collapse_text_parts(&parts, Some(&Value::Null)).is_err());
}

#[test]
fn clock_dependent_ids_use_entropy() {
    let ent = Entropy::new(Some(1_700_000_000_000.0));
    assert_eq!(
        fallback_tool_call_id(Some(&json!("a,1")), Some(&ent)).unwrap(),
        "call_a,1_1700000000000"
    );
    assert_eq!(
        fallback_tool_call_id(None, Some(&ent)).unwrap(),
        "call_1700000000000"
    );

    // openAICompletionToClaudeMessage embeds msg_/toolu_ ids with the clock.
    let body = json!({
        "id": "chatcmpl-1",
        "choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "", "type": "function",
                "function": {"name": "f", "arguments": "{}"}}]}}]
    });
    let out = open_ai_completion_to_claude_message(&body, Some(&ent)).unwrap();
    let s = serde_json::to_string(&out).unwrap();
    assert!(s.contains("1700000000000"), "expected pinned ts in {s}");
}

#[test]
fn body_repair_and_strip_passes() {
    // Non-object bodies echo through.
    assert_eq!(ensure_tool_call_ids(&json!(0)).unwrap(), json!(0));
    assert_eq!(
        fix_missing_tool_responses(&json!({"a": "b"})).unwrap(),
        json!({"a": "b"})
    );

    // stripUnsupportedParams returns the (possibly mutated) body.
    let body = json!({"model": "x", "temperature": 0.5});
    let out = apply_thinking("openai", "gpt-4o", &body, None, None, &json!({})).unwrap();
    assert!(out.is_object());
}
