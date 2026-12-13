//! Transform-engine tests: claude_cloaking, qoder_cosy machine ids,
//! qoder_context_tier parsing, qoder_queue delays, webtools_engine loose
//! JSON / range stripping / argument stringification, chatgpt_web_delta
//! ingest, and the minimal verified shapes of the kiro response converters.
//!
//! Expectations are taken from the current Rust sources (doc comments and
//! code). Two requested behaviors do not hold in the current code and are
//! asserted as-is instead: re-cloaking appends `_ide` again (only decloak
//! is idempotent), and prose around a JSON object is NOT extracted by
//! `parse_loose_json_object` (no substring search) — it yields `null`.

use openproxy_providers::chatgpt_web_delta::{
    ChatGptWebDeltaDecoder, parse_chatgpt_web_encoded_item,
};
use openproxy_providers::claude_cloaking::{
    ToolNameMap, cloak_claude_tools, decloak_stream_chunk, decloak_tool_names,
    extract_claude_session_id_from_user_id,
};
use openproxy_providers::kiro_to_claude_response::{
    kiro_to_claude_non_streaming, kiro_to_claude_response,
};
use openproxy_providers::kiro_to_openai::kiro_to_open_ai_response;
use openproxy_providers::qoder_context_tier::parse_tier_token_count;
use openproxy_providers::qoder_cosy::{derive_machine_id, generate_machine_id};
use openproxy_providers::qoder_queue::compute_qoder_queue_delay_ms;
use openproxy_providers::webtools_engine::{
    parse_loose_json_object, strip_ranges, to_arguments_string,
};
use serde_json::{Value, json};
use std::collections::HashMap;

// ---- claude_cloaking ---------------------------------------------------------

#[test]
fn session_id_extraction_table() {
    let cases: Vec<(&str, Option<&str>)> = vec![
        ("claude:abc", Some("abc")),
        ("CLAUDE:abc", Some("abc")),
        ("Claude:  abc  ", Some("abc")),
        ("abc", Some("abc")),
        ("  abc  ", Some("abc")),
        ("", None),
        ("claude:", None),
        ("claude:   ", None),
        ("   ", None),
        (r#"{"session_id":"xyz"}"#, Some("xyz")),
        (r#"{"session_id":"claude:xyz"}"#, Some("xyz")),
        (r#"{"session_id":"  xyz  "}"#, Some("xyz")),
        (r#"{"session_id":""}"#, None),
        (r#"{"session_id":123}"#, None),
        (r#"{"other":1}"#, None),
        ("{not json", None),
        // Does not start with '{' → treated as a plain (non-JSON) id.
        (r#" {"session_id":"x"}"#, Some(r#"{"session_id":"x"}"#)),
    ];
    for (input, expected) in cases {
        assert_eq!(
            extract_claude_session_id_from_user_id(input).as_deref(),
            expected,
            "input: {input:?}"
        );
    }
}

#[test]
fn cloak_suffixes_once_and_decloak_roundtrips() {
    let body = json!({
        "model": "claude-x",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [
            {"name": "ReadFile", "description": "reads"},
            {"name": "WriteFile", "type": "function", "function": {"name": "WriteFile"}}
        ]
    });
    let cloaked = cloak_claude_tools(&body).unwrap();
    let cloaked_body = &cloaked["body"];

    // Untyped tool gets exactly one suffix; typed tool passes through as-is.
    assert_eq!(cloaked_body["tools"][0]["name"], json!("ReadFile_ide"));
    assert_eq!(cloaked_body["tools"][1]["name"], json!("WriteFile"));
    // 2 client declarations + 20 CC decoy tools; messages untouched.
    assert_eq!(cloaked_body["tools"].as_array().unwrap().len(), 22);
    assert_eq!(cloaked_body["tools"][2]["name"], json!("Task"));
    assert_eq!(cloaked_body["messages"], body["messages"]);

    // Engine toolNameMap ($map marker) → typed map for the decloak API.
    let mut map: ToolNameMap = HashMap::new();
    for entry in cloaked["toolNameMap"]["$map"].as_array().unwrap() {
        map.insert(entry[0].as_str().unwrap().to_string(), entry[1].clone());
    }
    assert_eq!(map.get("ReadFile_ide"), Some(&json!("ReadFile")));

    let resp = json!({"content": [
        {"type": "tool_use", "id": "toolu_1", "name": "ReadFile_ide", "input": {}},
        {"type": "text", "text": "done"},
        {"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {}}
    ]});
    let expected = json!({"content": [
        {"type": "tool_use", "id": "toolu_1", "name": "ReadFile", "input": {}},
        {"type": "text", "text": "done"},
        {"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {}}
    ]});

    // Roundtrip with the map, and suffix-strip fallback without one.
    assert_eq!(
        decloak_tool_names(&resp, Some(&map)),
        Some(expected.clone())
    );
    assert_eq!(decloak_tool_names(&resp, None), Some(expected.clone()));

    // Decloak is idempotent: a second pass changes nothing.
    let once = decloak_tool_names(&resp, Some(&map)).unwrap();
    assert_eq!(decloak_tool_names(&once, Some(&map)), Some(once));

    // Non-array content → identity passthrough (None).
    assert_eq!(
        decloak_tool_names(&json!({"content": "x"}), Some(&map)),
        None
    );
    assert_eq!(decloak_tool_names(&json!({}), None), None);
}

#[test]
fn recloak_appends_suffix_again_actual_behavior() {
    // Current `suffix_name` appends unconditionally (no already-suffixed
    // guard), so cloaking is NOT idempotent — only decloak is. Asserted
    // here so a future guard change is a deliberate, visible update.
    let body = json!({"tools": [{"name": "ReadFile"}]});
    let once = cloak_claude_tools(&body).unwrap();
    let twice = cloak_claude_tools(&once["body"]).unwrap();
    assert_eq!(twice["body"]["tools"][0]["name"], json!("ReadFile_ide_ide"));
}

#[test]
fn decloak_stream_chunk_restores_and_passes_through() {
    let mut map: ToolNameMap = HashMap::new();
    map.insert("ReadFile_ide".to_string(), json!("ReadFile"));
    let chunk = json!({
        "type": "content_block_start",
        "content_block": {"type": "tool_use", "name": "ReadFile_ide"}
    });
    let out = decloak_stream_chunk(&chunk, Some(&map)).unwrap();
    assert_eq!(out["content_block"]["name"], json!("ReadFile"));
    // Suffix fallback without a map.
    let out = decloak_stream_chunk(&chunk, None).unwrap();
    assert_eq!(out["content_block"]["name"], json!("ReadFile"));
    // No suffix, no map hit → passthrough; unrelated chunk types too.
    let plain = json!({
        "type": "content_block_start",
        "content_block": {"type": "tool_use", "name": "Read"}
    });
    assert_eq!(decloak_stream_chunk(&plain, Some(&map)), None);
    assert_eq!(
        decloak_stream_chunk(&json!({"type": "ping"}), Some(&map)),
        None
    );
}

// ---- qoder_cosy machine ids --------------------------------------------------

fn entropy_with_uuid(uuid: &str) -> Option<Value> {
    Some(json!({"uuids": [uuid], "now": 1_700_000_000_000i64}))
}

#[test]
fn generate_machine_id_uses_injected_entropy_verbatim() {
    let ent = entropy_with_uuid("11111111-2222-4333-8444-555555555555");
    let a = generate_machine_id(ent.clone()).unwrap();
    let b = generate_machine_id(ent).unwrap();
    // Same injected entropy → same id (entropy is rebuilt per call).
    assert_eq!(a, json!("11111111-2222-4333-8444-555555555555"));
    assert_eq!(a, b);

    let other =
        generate_machine_id(entropy_with_uuid("99999999-8888-4777-a666-555555555555")).unwrap();
    assert_ne!(a, other);
}

#[test]
fn generate_machine_id_without_entropy_is_uuid_shaped() {
    let id = generate_machine_id(None).unwrap();
    let s = id.as_str().unwrap();
    assert_eq!(s.len(), 36);
    assert_eq!(s.split('-').count(), 5);
}

#[test]
fn derive_machine_id_deterministic_golden_and_seed_sensitive() {
    // Golden: sha256("qoder-machine\0seed-1") formatted as
    // h[0:8]-h[8:12]-"5"+h[13:16]-"a"+h[17:20]-h[20:32].
    let golden = json!("7d012204-7256-5c67-aebd-d6bab0d5d556");
    let a = derive_machine_id(json!("seed-1"), None).unwrap();
    let b = derive_machine_id(json!("seed-1"), entropy_with_uuid("ignored-uuid")).unwrap();
    assert_eq!(a, golden);
    assert_eq!(a, b, "same seed → same id, entropy unused when seed truthy");

    let other = derive_machine_id(json!("seed-2"), None).unwrap();
    assert_ne!(a, other, "different seed → different id");
    let s = other.as_str().unwrap();
    assert_eq!(s.len(), 36);
    assert_eq!(&s[14..15], "5");
    assert_eq!(&s[19..20], "a");

    // Non-string truthy seed is stringified deterministically.
    let n1 = derive_machine_id(json!(42), None).unwrap();
    let n2 = derive_machine_id(json!(42), None).unwrap();
    assert_eq!(n1, n2);
    assert_ne!(n1, a);
}

#[test]
fn derive_machine_id_falsy_seed_falls_back_to_generate() {
    let ent = entropy_with_uuid("fallback-uuid");
    assert_eq!(
        derive_machine_id(json!(""), ent.clone()).unwrap(),
        json!("fallback-uuid")
    );
    assert_eq!(
        derive_machine_id(json!(null), ent).unwrap(),
        json!("fallback-uuid")
    );
}

// ---- qoder_context_tier -------------------------------------------------------

#[test]
fn parse_tier_token_count_table() {
    let cases: Vec<(Value, f64)> = vec![
        (json!(128000), 128_000.0),
        (json!(128000.9), 128_000.0),
        (json!(0), 0.0),
        (json!(-5), 0.0),
        (json!("128K"), 128_000.0),
        (json!("256k"), 256_000.0),
        (json!("1M"), 1_000_000.0),
        (json!("1.5M"), 1_500_000.0),
        (json!("0.5K"), 500.0),
        (json!(" 64K "), 64_000.0),
        (json!("128 K"), 128_000.0),
        (json!("200000"), 200_000.0),
        (json!("200.9"), 200.0),
        (json!(""), 0.0),
        (json!("garbage"), 0.0),
        (json!("10G"), 0.0),
        (json!("K"), 0.0),
        (json!("1.5.2K"), 0.0),
        (json!(null), 0.0),
        (json!(true), 0.0),
        (json!([1]), 0.0),
        (json!({}), 0.0),
    ];
    for (input, expected) in cases {
        assert_eq!(parse_tier_token_count(&input), expected, "input: {input}");
    }
}

// ---- qoder_queue delays --------------------------------------------------------

/// `((retry_after_seconds, wait_time, from_status), expected_ms)`.
type QueueDelayCase = ((Option<f64>, Option<f64>, bool), f64);

#[test]
fn queue_delay_table_precedence_floor_and_cap() {
    // (retry_after_seconds, wait_time, from_status) → ms; clamp [15s, 60s].
    let cases: Vec<QueueDelayCase> = vec![
        ((None, None, false), 30_000.0),
        ((Some(10.0), None, false), 15_000.0),
        ((Some(45.0), None, false), 45_000.0),
        ((Some(120.0), None, false), 60_000.0),
        ((None, Some(20.0), false), 20_000.0),
        // retryAfterSeconds wins over waitTime when both present.
        ((Some(50.0), Some(20.0), false), 50_000.0),
        // from_status floors the hint at 30s before clamping.
        ((Some(10.0), None, true), 30_000.0),
        ((None, None, true), 30_000.0),
        ((None, Some(10.0), true), 30_000.0),
        ((Some(90.0), None, true), 60_000.0),
    ];
    for ((retry, wait, from_status), expected) in cases {
        assert_eq!(
            compute_qoder_queue_delay_ms(retry, wait, from_status),
            expected,
            "retry={retry:?} wait={wait:?} from_status={from_status}"
        );
    }
}

#[test]
fn queue_delay_monotonic_bounded_and_status_dominates() {
    let hints = [-5.0, 0.0, 5.0, 15.0, 20.0, 30.0, 45.0, 60.0, 61.0, 120.0];
    let mut prev = f64::NEG_INFINITY;
    for h in hints {
        let d = compute_qoder_queue_delay_ms(Some(h), None, false);
        assert!(
            (15_000.0..=60_000.0).contains(&d),
            "hint {h} → {d} out of bounds"
        );
        assert!(
            d >= prev,
            "delay must be non-decreasing in hint ({h}: {d} < {prev})"
        );
        prev = d;
        let d_status = compute_qoder_queue_delay_ms(Some(h), None, true);
        assert!(
            d_status >= d,
            "from_status must not lower the delay (hint {h})"
        );
        assert!((15_000.0..=60_000.0).contains(&d_status));
    }
}

// ---- webtools_engine ------------------------------------------------------------

#[test]
fn parse_loose_json_object_table() {
    let obj = json!({"a": 1});
    let ok_cases: Vec<Value> = vec![
        json!("{\"a\": 1}"),
        json!("```json\n{\"a\": 1}\n```"),
        json!("```\n{\"a\": 1}\n```"),
        json!("  {\"a\": 1}  "),
        json!("{a: 1}"),      // unquoted key normalised
        json!("{'a': 1}"),    // single quotes normalised
        json!("{\"a\": 1,}"), // trailing comma dropped
        json!("{a: 1,}"),     // both fixes together
    ];
    for input in &ok_cases {
        assert_eq!(
            parse_loose_json_object(input.clone()).unwrap(),
            obj,
            "input: {input}"
        );
    }
    assert_eq!(
        parse_loose_json_object(json!("{\"a\": True, \"b\": None}")).unwrap(),
        json!({"a": true, "b": null})
    );

    // Garbage / non-objects → null (first successful parse wins even when
    // it is not an object). Prose around an object is NOT extracted —
    // candidates are only the fence-stripped text and its normalisation.
    for input in [
        json!("not json at all"),
        json!(""),
        json!("42"),
        json!("[1, 2]"),
        json!("null"),
        json!("Here is the result: {\"a\": 1}"),
    ] {
        assert_eq!(
            parse_loose_json_object(input.clone()).unwrap(),
            Value::Null,
            "input: {input}"
        );
    }
}

#[test]
fn parse_loose_json_object_deeply_nested_rejected() {
    // Past MAX_JSON_DEPTH the web-tools parser rejects (null) instead
    // of recursing toward a stack-overflow abort; normal nesting ok.
    let deep = format!("{{\"a\":{}}}", "[".repeat(100_000) + &"]".repeat(100_000));
    assert_eq!(parse_loose_json_object(json!(deep)).unwrap(), Value::Null);
    let normal = format!("{{\"a\":{}}}", "[".repeat(32) + "1" + &"]".repeat(32));
    assert!(parse_loose_json_object(json!(normal)).unwrap().is_object());
}

#[test]
fn parse_loose_json_object_non_string_errors() {
    assert_eq!(
        parse_loose_json_object(json!(42)).unwrap_err(),
        "TypeError: value.trim is not a function"
    );
    assert_eq!(
        parse_loose_json_object(json!(null)).unwrap_err(),
        "TypeError: Cannot read properties of null (reading 'trim')"
    );
}

#[test]
fn strip_ranges_table() {
    // Whole-line removal (range covers the line's content exactly).
    assert_eq!(
        strip_ranges(
            json!("alpha\nbeta\ngamma"),
            json!([{"start": 6, "end": 10}])
        )
        .unwrap(),
        json!("alpha\ngamma")
    );
    // Partial-line removal keeps the rest of the line.
    assert_eq!(
        strip_ranges(json!("hello world foo"), json!([{"start": 6, "end": 11}])).unwrap(),
        json!("hello  foo")
    );
    // Whitespace-only line counts as removable whole line.
    assert_eq!(
        strip_ranges(json!("keep\n   \nkeep2"), json!([{"start": 5, "end": 8}])).unwrap(),
        json!("keep\nkeep2")
    );
    // Multiple ranges given ascending are applied descending by start.
    assert_eq!(
        strip_ranges(
            json!("one\ntwo\nthree\nfour"),
            json!([{"start": 4, "end": 7}, {"start": 14, "end": 18}])
        )
        .unwrap(),
        json!("one\nthree")
    );
    // Out-of-bounds ranges clip via slice semantics — no panic.
    assert_eq!(
        strip_ranges(json!("abc"), json!([{"start": 100, "end": 200}])).unwrap(),
        json!("abc")
    );
    assert_eq!(
        strip_ranges(json!("abc"), json!([{"start": -50, "end": 999999}])).unwrap(),
        json!("")
    );
    // Empty ranges: text is still trimmed / newline-collapsed.
    assert_eq!(
        strip_ranges(json!("  hi  "), json!([])).unwrap(),
        json!("hi")
    );
}

#[test]
fn strip_ranges_null_text_errors() {
    assert_eq!(
        strip_ranges(json!(null), json!([])).unwrap_err(),
        "TypeError: Cannot read properties of null (reading 'replace')"
    );
}

#[test]
fn to_arguments_string_table() {
    assert_eq!(
        to_arguments_string(json!({"a": 1})).unwrap(),
        json!("{\"a\":1}")
    );
    assert_eq!(to_arguments_string(json!([1, 2])).unwrap(), json!("[1,2]"));
    assert_eq!(to_arguments_string(json!(42)).unwrap(), json!("42"));
    // String inputs that loose-parse to an object are re-stringified compactly.
    assert_eq!(
        to_arguments_string(json!("{\"a\": 1}")).unwrap(),
        json!("{\"a\":1}")
    );
    assert_eq!(
        to_arguments_string(json!("{a: 1}")).unwrap(),
        json!("{\"a\":1}")
    );
    // String inputs that do not parse are returned verbatim.
    assert_eq!(to_arguments_string(json!("hello")).unwrap(), json!("hello"));
    // undefined → "{}".
    assert_eq!(
        to_arguments_string(json!({"$undefined": true})).unwrap(),
        json!("{}")
    );
}

// ---- chatgpt_web_delta -----------------------------------------------------------

#[test]
fn delta_parse_empty_garbage_and_done() {
    assert!(parse_chatgpt_web_encoded_item("").is_empty());
    assert!(parse_chatgpt_web_encoded_item("hello world").is_empty());

    let events = parse_chatgpt_web_encoded_item("data: notjson\n\n");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, "message");
    assert_eq!(events[0].data, "notjson");
    assert_eq!(events[0].json, None);
    assert!(!events[0].done);

    let events = parse_chatgpt_web_encoded_item("data: [DONE]\n\n");
    assert_eq!(events.len(), 1);
    assert!(events[0].done);
    assert_eq!(events[0].json, None);
}

#[test]
fn delta_ingest_empty_and_garbage_are_noops() {
    let mut dec = ChatGptWebDeltaDecoder::new();
    let ing = dec.ingest("").unwrap();
    assert!(!ing.changed);
    assert!(!ing.done);
    assert_eq!(dec.snapshot(), Value::Null);

    let ing = dec.ingest("garbage line").unwrap();
    assert!(!ing.changed);
    assert_eq!(dec.snapshot(), Value::Null);
}

#[test]
fn delta_ingest_two_items_concatenates_in_order() {
    let mut dec = ChatGptWebDeltaDecoder::new();
    let first = "event: delta_encoding\ndata: \"v1\"\n\nevent: delta\ndata: {\"p\":\"\",\"o\":\"add\",\"v\":\"Hel\"}\n\n";
    let ing = dec.ingest(first).unwrap();
    assert!(ing.changed);
    assert_eq!(ing.events.len(), 2);
    assert_eq!(ing.events[0].event, "delta_encoding");
    assert_eq!(ing.events[1].event, "delta");
    assert_eq!(dec.snapshot(), json!("Hel"));

    let ing = dec
        .ingest("event: delta\ndata: {\"p\":\"\",\"o\":\"append\",\"v\":\"lo\"}\n\n")
        .unwrap();
    assert!(ing.changed);
    assert_eq!(dec.snapshot(), json!("Hello"));
}

#[test]
fn delta_ingest_object_field_append() {
    let mut dec = ChatGptWebDeltaDecoder::new();
    dec.ingest("event: delta\ndata: {\"p\":\"\",\"o\":\"add\",\"v\":{\"text\":\"A\"}}\n\n")
        .unwrap();
    dec.ingest("event: delta\ndata: {\"p\":\"/text\",\"o\":\"append\",\"v\":\"B\"}\n\n")
        .unwrap();
    assert_eq!(dec.snapshot(), json!({"text": "AB"}));
}

#[test]
fn delta_ingest_unsupported_encoding_errors() {
    let mut dec = ChatGptWebDeltaDecoder::new();
    let err = dec
        .ingest("event: delta_encoding\ndata: \"v2\"\n\n")
        .unwrap_err();
    assert_eq!(err, "Unsupported ChatGPT Web delta encoding: v2");
}

// ---- kiro converters (only source-verified minimal shapes) ---------------------
//
// Omitted as unverifiable from source alone without golden vectors:
// kiro_to_openai reasoning/tool-use/usage/stop chunk shapes beyond the
// assistant-text event below, and kiro_to_claude_response streaming
// content-block event shapes. Null/empty handling and the Claude
// non-streaming shape are fully determined by the source paths cited in
// each test.

fn kiro_entropy() -> Value {
    json!({"now": 1_700_000_000_000i64})
}

#[test]
fn kiro_to_openai_null_and_empty_chunks_are_null_response() {
    for chunk in [json!(null), json!("")] {
        let out = kiro_to_open_ai_response(chunk, json!({}), kiro_entropy()).unwrap();
        assert_eq!(out["response"], Value::Null);
        assert_eq!(out["state"], json!({}));
    }
}

#[test]
fn kiro_to_openai_assistant_text_event_chunk_shape() {
    let out = kiro_to_open_ai_response(
        json!({"assistantResponseEvent": {"content": "Hi"}}),
        json!({}),
        kiro_entropy(),
    )
    .unwrap();
    let resp = &out["response"];
    assert_eq!(resp["id"], json!("chatcmpl-1700000000000"));
    assert_eq!(resp["object"], json!("chat.completion.chunk"));
    assert_eq!(resp["created"].as_f64(), Some(1_700_000_000.0));
    assert_eq!(resp["model"], json!("kiro"));
    assert_eq!(resp["choices"][0]["delta"]["role"], json!("assistant"));
    assert_eq!(resp["choices"][0]["delta"]["content"], json!("Hi"));
    assert!(resp["choices"][0]["finish_reason"].is_null());
    assert_eq!(out["state"]["responseId"], json!("chatcmpl-1700000000000"));
    assert_eq!(out["state"]["chunkIndex"].as_f64(), Some(1.0));

    // Second chunk on the carried state: no leading role field.
    let out2 = kiro_to_open_ai_response(
        json!({"assistantResponseEvent": {"content": "!"}}),
        out["state"].clone(),
        kiro_entropy(),
    )
    .unwrap();
    let delta = out2["response"]["choices"][0]["delta"].as_object().unwrap();
    assert_eq!(delta["content"], json!("!"));
    assert!(!delta.contains_key("role"));
}

#[test]
fn kiro_to_claude_streaming_null_chunk_is_null_response() {
    let out = kiro_to_claude_response(json!(null), json!({}), kiro_entropy()).unwrap();
    assert_eq!(out["response"], Value::Null);
    assert_eq!(out["state"], json!({}));
}

#[test]
fn kiro_to_claude_non_streaming_empty_inputs() {
    for data in [json!({}), json!(null)] {
        let out = kiro_to_claude_non_streaming(data, kiro_entropy()).unwrap();
        assert_eq!(out["id"], json!("msg_1700000000000"));
        assert_eq!(out["type"], json!("message"));
        assert_eq!(out["role"], json!("assistant"));
        assert_eq!(out["content"], json!([]));
        assert_eq!(out["model"], json!("kiro"));
        assert_eq!(out["stop_reason"], json!("end_turn"));
        assert_eq!(out["usage"]["input_tokens"].as_f64(), Some(0.0));
        assert_eq!(out["usage"]["output_tokens"].as_f64(), Some(0.0));
    }
}

#[test]
fn kiro_to_claude_non_streaming_text_and_usage() {
    let data = json!({
        "model": "m1",
        "choices": [{"message": {"content": "hello"}, "finish_reason": "length"}],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7}
    });
    let out = kiro_to_claude_non_streaming(data, kiro_entropy()).unwrap();
    assert_eq!(out["model"], json!("m1"));
    assert_eq!(out["stop_reason"], json!("max_tokens"));
    assert_eq!(out["content"], json!([{"type": "text", "text": "hello"}]));
    assert_eq!(out["usage"]["input_tokens"].as_f64(), Some(11.0));
    assert_eq!(out["usage"]["output_tokens"].as_f64(), Some(7.0));
}
