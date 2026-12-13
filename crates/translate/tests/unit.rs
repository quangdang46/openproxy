//! Adapted from rust/*/tests/unit.rs (one module per former micro-crate), deduped.
//! claude-format had no unit.rs; its engine is covered via the claude
//! passthrough paths exercised by claude_to_kiro/concerns tests.

mod antigravity_to_openai_request {
    // former micro-crate: antigravity-to-openai-request
    use openproxy_translate::antigravity::antigravity_to_openai_request::antigravity_to_openai_request;
    use serde_json::{Value, json};
    fn call(model: Value, body: Value, stream: Value) -> Result<Value, String> {
        antigravity_to_openai_request(model, body, stream)
    }

    #[test]
    fn null_body_throws_like_js() {
        // `body.request` on null → TypeError, surfaced as Err.
        assert!(call(json!("m"), Value::Null, json!(true)).is_err());
        // `undefined` (the {"$undefined":true} wire marker) likewise.
        assert!(call(json!("m"), json!({"$undefined": true}), json!(true)).is_err());
    }

    #[test]
    fn minimal_body_passthrough() {
        let out = call(json!("gemini-2.5-pro"), json!({}), json!(true)).unwrap();
        assert_eq!(
            out,
            json!({"model": "gemini-2.5-pro", "messages": [], "stream": true})
        );
    }

    #[test]
    fn body_without_request_wrapper_uses_body_directly() {
        // `const req = body.request || body` — a plain body is used as `req`.
        let out = call(
            json!("m"),
            json!({"generationConfig": {"temperature": 0.5}}),
            json!(false),
        )
        .unwrap();
        assert_eq!(out["temperature"], json!(0.5));
        assert_eq!(out["stream"], json!(false));
    }

    #[test]
    fn generation_config_maps_fields() {
        let out = call(
            json!("m"),
            json!({"request": {"generationConfig": {
                "maxOutputTokens": 100,
                "temperature": 0.7,
                "topP": 0.9,
                "topK": 40
            }}}),
            json!(null),
        )
        .unwrap();
        // adjustMaxTokens: 100, no tools → stays 100 (floor is 32000 only
        // when tools are present).
        assert_eq!(out["max_tokens"], json!(100));
        assert_eq!(out["temperature"], json!(0.7));
        assert_eq!(out["top_p"], json!(0.9));
        assert_eq!(out["top_k"], json!(40));
    }

    #[test]
    fn tools_raise_low_max_tokens_to_floor() {
        let out = call(
            json!("m"),
            json!({"request": {
                "generationConfig": {"maxOutputTokens": 100},
                "tools": [{"functionDeclarations": [{"name": "f"}]}]
            }}),
            json!(null),
        )
        .unwrap();
        assert_eq!(out["max_tokens"], json!(32000));
    }

    #[test]
    fn thinking_budget_maps_to_reasoning_effort() {
        // budgetToEffort: <=2048 low, <=16384 medium, else high.
        for (budget, effort) in [(1000, "low"), (5000, "medium"), (40000, "high")] {
            let out = call(
                json!("m"),
                json!({"request": {"generationConfig": {
                    "thinkingConfig": {"thinkingBudget": budget}
                }}}),
                json!(null),
            )
            .unwrap();
            assert_eq!(out["reasoning_effort"], json!(effort), "budget={budget}");
        }
        // Falsy/zero budget → no reasoning_effort.
        let out = call(
            json!("m"),
            json!({"request": {"generationConfig": {
                "thinkingConfig": {"thinkingBudget": 0}
            }}}),
            json!(null),
        )
        .unwrap();
        assert!(out.get("reasoning_effort").is_none());
    }

    #[test]
    fn system_instruction_becomes_system_message() {
        let out = call(
            json!("m"),
            json!({"request": {"systemInstruction": {"parts": [{"text": "be nice"}]}}}),
            json!(null),
        )
        .unwrap();
        assert_eq!(
            out["messages"][0],
            json!({"role": "system", "content": "be nice"})
        );
    }

    #[test]
    fn user_text_content_collapses_to_string() {
        // Single text part → collapseTextParts returns the raw `.text`.
        let out = call(
            json!("m"),
            json!({"request": {"contents": [
                {"role": "user", "parts": [{"text": "hello"}]}
            ]}}),
            json!(null),
        )
        .unwrap();
        assert_eq!(
            out["messages"],
            json!([{"role": "user", "content": "hello"}])
        );
    }

    #[test]
    fn model_role_maps_to_assistant() {
        let out = call(
            json!("m"),
            json!({"request": {"contents": [
                {"role": "model", "parts": [{"text": "hi there"}]}
            ]}}),
            json!(null),
        )
        .unwrap();
        assert_eq!(out["messages"][0]["role"], json!("assistant"));
    }

    #[test]
    fn function_call_becomes_tool_call() {
        let out = call(
            json!("m"),
            json!({"request": {"contents": [
                {"role": "model", "parts": [
                    {"functionCall": {"name": "get_weather", "args": {"city": "Hanoi"}}}
                ]}
            ]}}),
            json!(null),
        )
        .unwrap();
        let msg = &out["messages"][0];
        assert_eq!(msg["role"], json!("assistant"));
        assert_eq!(msg["tool_calls"][0]["id"], json!("call_get_weather"));
        assert_eq!(
            msg["tool_calls"][0]["function"]["name"],
            json!("get_weather")
        );
        assert_eq!(
            msg["tool_calls"][0]["function"]["arguments"],
            json!("{\"city\":\"Hanoi\"}")
        );
    }

    #[test]
    fn function_declarations_become_openai_tools() {
        let out = call(
            json!("m"),
            json!({"request": {"tools": [{"functionDeclarations": [
                {"name": "f", "description": "d",
                 "parameters": {"type": "OBJECT", "properties": {"A": {"type": "STRING"}}}}
            ]}]}}),
            json!(null),
        )
        .unwrap();
        assert_eq!(
            out["tools"],
            json!([{"type": "function", "function": {
                "name": "f",
                "description": "d",
                "parameters": {"type": "object", "properties": {"A": {"type": "string"}}}
            }}])
        );
    }

    #[test]
    fn inline_data_becomes_image_url_data_uri() {
        let out = call(
            json!("m"),
            json!({"request": {"contents": [
                {"role": "user", "parts": [
                    {"inlineData": {"mimeType": "image/png", "data": "aGk="}}
                ]}
            ]}}),
            json!(null),
        )
        .unwrap();
        // encodeDataUri(mime, data) → data:{mime};base64,{data};
        // a lone non-text part stays an array (collapseTextParts only
        // unwraps single *text* parts).
        assert_eq!(
            out["messages"][0]["content"][0]["image_url"]["url"],
            json!("data:image/png;base64,aGk=")
        );
    }
}

mod claude_to_kiro_request {
    // former micro-crate: claude-to-kiro-request
    use openproxy_translate::claude::claude_to_kiro_request::claude_to_kiro_request;
    use serde_json::json;
    #[test]
    fn null_body_errors_on_messages() {
        // Corpus row 1: claudeToKiroRequest("claude-sonnet-4.5", null, true, creds, {now})
        // -> "Cannot read properties of null (reading 'messages')"
        let err = claude_to_kiro_request(
            &json!("claude-sonnet-4.5"),
            &json!(null),
            &json!(true),
            &json!({"rawHeaders": {"x-session-id": "sid-1"}, "providerSpecificData": {}, "connectionId": "conn-sid-1"}),
            &json!({"now": 1767225600000i64}),
        ).unwrap_err();
        assert!(err.contains("messages"), "err={err}");
    }
}

mod claude_to_openai_request {
    // former micro-crate: claude-to-openai
    use openproxy_translate::claude::claude_to_openai_request::claude_to_open_ai_request;
    use serde_json::json;
    #[test]
    fn empty_object_skeleton() {
        // Corpus row 1: ({}, {a:{b:c}}, "x", 0, {a:b}) -> {model:{}, messages:[], stream:"x"}
        let out = claude_to_open_ai_request(
            &json!({}),
            &json!({"a": {"b": "c"}}),
            &json!("x"),
            &json!(0),
            &json!({"a": "b"}),
        )
        .unwrap();
        assert_eq!(out["model"], json!({}));
        assert_eq!(out["messages"], json!([]));
        assert_eq!(out["stream"], json!("x"));
    }
}

mod claude_to_openai_response {
    // former micro-crate: claude-to-openai-response
    use openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response;
    use serde_json::json;
    #[test]
    fn array_chunk_numeric_state_passthrough() {
        // Corpus row 1: claudeToOpenAIResponse(["a",1], 0, [])
        let out = claude_to_open_ai_response(&json!(["a", 1]), &json!(0), &json!([])).unwrap();
        assert_eq!(out["response"], serde_json::Value::Null);
        assert_eq!(out["state"], json!(0));
    }
}

mod gemini_format {
    // former micro-crate: gemini-format
    use openproxy_translate::gemini::gemini_format::{
        clean_json_schema_for_antigravity, convert_open_ai_content_to_parts, extract_text_content,
        normalize_gemini_contents, sanitize_function_response_payload, try_parse_json,
    };
    use serde_json::json;
    #[test]
    fn string_content_becomes_text_part() {
        // Corpus row: convertOpenAIContentToParts("x") -> [{"text": "x"}]
        assert_eq!(
            convert_open_ai_content_to_parts(&json!("x")).unwrap(),
            json!([{"text": "x"}])
        );
    }

    #[test]
    fn object_extract_and_parse() {
        // Corpus rows: extractTextContent({a:{b:c}}, "abc") -> ""; tryParseJSON(null) -> null
        assert_eq!(
            extract_text_content(&json!({"a": {"b": "c"}}), Some("abc".into())).unwrap(),
            json!("")
        );
        assert_eq!(
            try_parse_json(&json!(null)).unwrap(),
            serde_json::Value::Null
        );
    }

    #[test]
    fn schema_and_payload_passthrough() {
        // Corpus rows: cleanJSONSchemaForAntigravity("x") -> "x"; sanitize(["a",1]) -> ["a",1]
        assert_eq!(
            clean_json_schema_for_antigravity(&json!("x")).unwrap(),
            json!("x")
        );
        assert_eq!(
            sanitize_function_response_payload(&json!(["a", 1])).unwrap(),
            json!(["a", 1])
        );
    }

    #[test]
    fn non_iterable_contents_errors() {
        // Corpus row: normalizeGeminiContents({a:{b:c}}) -> "(contents || []) is not iterable"
        let err = normalize_gemini_contents(&json!({"a": {"b": "c"}}), None).unwrap_err();
        assert!(err.contains("not iterable"), "err={err}");
    }
}

mod gemini_to_openai_response {
    // former micro-crate: gemini-to-openai
    use openproxy_translate::gemini::gemini_to_openai_response::gemini_to_open_ai_response;
    use serde_json::json;
    #[test]
    fn string_chunk_array_state_passthrough() {
        // Corpus row 1: geminiToOpenAIResponse("x", [], {a:b})
        let out = gemini_to_open_ai_response(&json!("x"), &json!([]), &json!({"a": "b"})).unwrap();
        assert_eq!(out["response"], serde_json::Value::Null);
        assert_eq!(out["state"], json!([]));
    }
}

mod gemini_to_openai_request {
    // former micro-crate: gemini-to-openai-request
    use openproxy_translate::gemini::gemini_to_openai_request::gemini_to_open_ai_request;
    use serde_json::{Value, json};
    fn translate(model: Value, body: Value, stream: Value) -> Value {
        gemini_to_open_ai_request(&model, &body, &stream).expect("translation should succeed")
    }

    #[test]
    fn minimal_shape_passes_model_and_stream_through() {
        // Recorded: ("m", {}, true) -> {model:"m", messages:[], stream:true}.
        let out = translate(json!("gemini-2.5-pro"), json!({}), json!(true));
        assert_eq!(
            out,
            json!({"model": "gemini-2.5-pro", "messages": [], "stream": true})
        );
        // `stream` is any JS value, passed through verbatim.
        let out = translate(json!(["a", 1]), json!([]), json!(["a", 1]));
        assert_eq!(out["model"], json!(["a", 1]));
        assert_eq!(out["stream"], json!(["a", 1]));
    }

    #[test]
    fn null_body_throws_generation_config_read() {
        // Recorded 24x: body null -> "Cannot read properties of null
        // (reading 'generationConfig')" — the first body read.
        let err = gemini_to_open_ai_request(&json!("m"), &json!(null), &json!(true))
            .expect_err("null body must throw");
        assert!(
            err.contains("Cannot read properties of null (reading 'generationConfig')"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn generation_config_temperature_and_top_p_passthrough() {
        // `!== undefined` checks: null passes through, absent is omitted.
        let out = translate(
            json!("m"),
            json!({"generationConfig": {"temperature": null, "topP": 0.9}}),
            json!(false),
        );
        assert_eq!(out["temperature"], Value::Null);
        assert_eq!(out["top_p"], json!(0.9));
        assert!(out.get("max_tokens").is_none());

        let out = translate(json!("m"), json!({"generationConfig": {}}), json!(false));
        assert!(out.get("temperature").is_none());
        assert!(out.get("top_p").is_none());
    }

    #[test]
    fn max_tokens_adjust_rules() {
        // Ceiling 64000 (default), applied when maxOutputTokens is truthy.
        let out = translate(
            json!("m"),
            json!({"generationConfig": {"maxOutputTokens": 100000}}),
            json!(true),
        );
        assert_eq!(out["max_tokens"], json!(64000));

        // Non-empty tools raise the floor to 32000.
        let out = translate(
            json!("m"),
            json!({
                "generationConfig": {"maxOutputTokens": 100},
                "tools": [{"functionDeclarations": []}]
            }),
            json!(true),
        );
        assert_eq!(out["max_tokens"], json!(32000));

        // Falsy maxOutputTokens -> no max_tokens at all.
        let out = translate(
            json!("m"),
            json!({"generationConfig": {"maxOutputTokens": 0}}),
            json!(true),
        );
        assert!(out.get("max_tokens").is_none());
    }

    #[test]
    fn system_instruction_extraction() {
        // String form passes through; parts form joins `p.text` values.
        let out = translate(
            json!("m"),
            json!({"systemInstruction": "Be terse."}),
            json!(true),
        );
        assert_eq!(
            out["messages"],
            json!([{"role": "system", "content": "Be terse."}])
        );

        let out = translate(
            json!("m"),
            json!({"systemInstruction": {"parts": [{"text": "A"}, {}, {"text": "B"}]}}),
            json!(true),
        );
        assert_eq!(out["messages"][0]["content"], json!("AB"));

        // Empty extracted text -> no system message.
        let out = translate(
            json!("m"),
            json!({"systemInstruction": {"parts": []}}),
            json!(true),
        );
        assert_eq!(out["messages"], json!([]));
    }

    #[test]
    fn text_content_user_and_assistant_roles() {
        let out = translate(
            json!("m"),
            json!({"contents": [
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]},
                {"parts": [{"text": "no role"}]}
            ]}),
            json!(true),
        );
        // Single text part collapses to its string; any role !== "user"
        // (including absent) converts to "assistant".
        assert_eq!(
            out["messages"],
            json!([
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello"},
                {"role": "assistant", "content": "no role"}
            ])
        );
    }

    #[test]
    fn multi_part_content_stays_array_and_inline_data_encodes() {
        let out = translate(
            json!("m"),
            json!({"contents": [{"role": "user", "parts": [
                {"text": "look"},
                {"inlineData": {"mimeType": "image/png", "data": "aGk="}}
            ]}]}),
            json!(true),
        );
        assert_eq!(
            out["messages"],
            json!([{"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}}
            ]}])
        );
    }

    #[test]
    fn function_call_and_response_pairing() {
        // `functionResponse` results precede any co-located message; the
        // deterministic `call_<name>` id pairs request and response.
        let out = translate(
            json!("m"),
            json!({"contents": [
                {"role": "model", "parts": [
                    {"functionCall": {"name": "get_weather", "args": {"city": "SF"}}}
                ]},
                {"role": "user", "parts": [
                    {"functionResponse": {"name": "get_weather", "response": {"result": {"temp": 70}}}},
                    {"text": "thanks"}
                ]}
            ]}),
            json!(true),
        );
        assert_eq!(
            out["messages"],
            json!([
                {"role": "assistant", "tool_calls": [{
                    "id": "call_get_weather",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{\"city\":\"SF\"}"}
                }]},
                {"role": "tool", "tool_call_id": "call_get_weather", "content": "{\"temp\":70}"},
                {"role": "user", "content": "thanks"}
            ])
        );
    }

    #[test]
    fn tools_conversion_defaults() {
        let out = translate(
            json!("m"),
            json!({"tools": [{"functionDeclarations": [
                {"name": "f", "description": "does f", "parameters": {"type": "object"}},
                {"name": "g"}
            ]}, {"other": true}]}),
            json!(true),
        );
        assert_eq!(
            out["tools"],
            json!([
                {"type": "function", "function": {
                    "name": "f", "description": "does f",
                    "parameters": {"type": "object"}}},
                {"type": "function", "function": {
                    "name": "g", "description": "",
                    "parameters": {"type": "object", "properties": {}}}}
            ])
        );
        // Non-array tools are skipped silently (Array.isArray guard).
        let out = translate(json!("m"), json!({"tools": "nope"}), json!(true));
        assert!(out.get("tools").is_none());
    }

    #[test]
    fn non_iterable_function_declarations_throws() {
        // The one unguarded iterable: a truthy non-iterable
        // `functionDeclarations` throws the V8 source-text TypeError.
        let err = gemini_to_open_ai_request(
            &json!("m"),
            &json!({"tools": [{"functionDeclarations": {"a": 1}}]}),
            &json!(true),
        )
        .expect_err("non-iterable functionDeclarations must throw");
        assert!(
            err.contains("tool.functionDeclarations is not iterable"),
            "unexpected error: {err}"
        );
    }
}

mod openai_responses_request {
    // former micro-crate: openai-responses-request
    use openproxy_translate::responses::openai_responses_request::{
        openai_responses_to_open_ai_request, openai_to_open_ai_responses_request,
    };
    use serde_json::json;
    #[test]
    fn responses_to_openai_passthrough_scalars() {
        // Recorded: [0, 0, null, 0] (+ undefined entropy) -> 0.
        let u = js_values::js::undefined();
        let out =
            openai_responses_to_open_ai_request(&json!(0), &json!(0), &json!(null), &json!(0), &u)
                .unwrap();
        assert_eq!(out, json!(0));
    }

    #[test]
    fn responses_to_openai_object_body() {
        // Recorded: args [["a",1], {}, {"a":{"b":"c"}}, {"a":"b"}] -> {}.
        let u = js_values::js::undefined();
        let out = openai_responses_to_open_ai_request(
            &json!(["a", 1]),
            &json!({}),
            &json!({"a": {"b": "c"}}),
            &json!({"a": "b"}),
            &u,
        )
        .unwrap();
        assert_eq!(out, json!({}));
    }

    #[test]
    fn openai_to_responses_minimal() {
        // Recorded: [{"a":{"b":"c"}}, {}, {"a":{"b":"c"}}, {}] ->
        // {"model":{"a":{"b":"c"}},"input":[],"stream":true,"store":false,"instructions":""}.
        let u = js_values::js::undefined();
        let out = openai_to_open_ai_responses_request(
            &json!({"a": {"b": "c"}}),
            &json!({}),
            &json!({"a": {"b": "c"}}),
            &json!({}),
            &u,
        )
        .unwrap();
        assert_eq!(
            out,
            json!({
                "model": {"a": {"b": "c"}},
                "input": [],
                "stream": true,
                "store": false,
                "instructions": ""
            })
        );
    }
}

mod openai_responses_response {
    // former micro-crate: openai-responses-response
    use openproxy_translate::responses::openai_responses_response::{
        openai_responses_to_open_ai_response, openai_to_open_ai_responses_response,
    };
    use serde_json::json;
    #[test]
    fn to_responses_state_passthrough() {
        // Recorded: openaiToOpenAIResponsesResponse(["a",1], "x") ->
        // {"response":[],"state":"x"}.
        let out = openai_to_open_ai_responses_response(&json!(["a", 1]), &json!("x")).unwrap();
        assert_eq!(out, json!({"response": [], "state": "x"}));
    }

    #[test]
    fn from_responses_falsy_chunk() {
        // Recorded: openaiResponsesToOpenAIResponse(0, "x") (+ undefined
        // entropy) -> {"response":null,"state":"x"}.
        let u = js_values::js::undefined();
        let out = openai_responses_to_open_ai_response(&json!(0), &json!("x"), &u).unwrap();
        assert_eq!(out, json!({"response": null, "state": "x"}));
    }

    #[test]
    fn state_object_returned_intact() {
        let out = openai_to_open_ai_responses_response(&json!(null), &json!({"k": 1})).unwrap();
        // Port preserves caller state object and may attach internal bookkeeping fields.
        assert_eq!(out["state"]["k"], json!(1));
    }
}

mod openai_to_antigravity_response {
    // former micro-crate: openai-to-antigravity
    use openproxy_translate::antigravity::openai_to_antigravity_response::openai_to_antigravity_response;
    use serde_json::json;
    #[test]
    fn falsy_chunk_returns_null_response() {
        // Recorded: (null, {"a":"b"}, []) -> {"response":null,"state":{"a":"b"}}.
        let out =
            openai_to_antigravity_response(&json!(null), &json!({"a": "b"}), &json!([])).unwrap();
        assert_eq!(out, json!({"response": null, "state": {"a": "b"}}));
    }

    #[test]
    fn null_entropy_throws_on_now() {
        // The oracle evaluates `entropy.now` eagerly — null entropy throws
        // even for falsy chunks.
        let out = openai_to_antigravity_response(&json!(null), &json!(null), &json!(null));
        assert!(out.is_err());
    }
}

mod openai_to_claude_request {
    // former micro-crate: openai-to-claude-request
    use openproxy_translate::openai::openai_to_claude_request::{
        openai_to_claude_request, openai_to_claude_request_for_antigravity,
    };
    use serde_json::json;
    fn undef() -> serde_json::Value {
        js_values::js::undefined()
    }

    #[test]
    fn minimal_request_gets_claude_code_system() {
        // Recorded: ([], {}, ["a",1]) + undefined env ->
        // {"model":[],"max_tokens":64000,"stream":["a",1],"messages":[],
        //  "system":[{"type":"text","text":"You are Claude Code, ..."}]}.
        let u = undef();
        let out = openai_to_claude_request(&json!([]), &json!({}), &json!(["a", 1]), &u).unwrap();
        assert_eq!(out["model"], json!([]));
        assert_eq!(out["max_tokens"], json!(64000));
        assert_eq!(out["stream"], json!(["a", 1]));
        assert_eq!(out["messages"], json!([]));
        assert_eq!(
            out["system"][0]["type"],
            json!("text"),
            "default Claude Code system prompt is injected"
        );
    }

    #[test]
    fn null_body_throws_for_antigravity_variant() {
        // Recorded: ("x", null, null) -> "Cannot read properties of null
        // (reading 'max_tokens')".
        let out = openai_to_claude_request_for_antigravity(
            &json!("x"),
            &json!(null),
            &json!(null),
            &json!(null),
        );
        assert!(out.is_err());
    }
}

mod openai_to_claude_response {
    // former micro-crate: openai-to-claude-response
    use openproxy_translate::openai::openai_to_claude_response::openai_to_claude_response;
    use serde_json::json;
    #[test]
    fn null_entropy_throws_on_now() {
        // Recorded: ({"a":{"b":"c"}}, null, null) -> "Cannot read
        // properties of null (reading 'now')".
        let out = openai_to_claude_response(&json!({"a": {"b": "c"}}), &json!(null), &json!(null));
        assert!(out.is_err());
    }

    #[test]
    fn does_not_panic_on_edge_inputs() {
        let u = js_values::js::undefined();
        // Smoke: falsy chunk + undefined entropy must return, not panic.
        let _ = openai_to_claude_response(&json!(null), &json!(null), &u);
        let _ = openai_to_claude_response(&json!(0), &json!("x"), &u);
    }
}

mod openai_to_commandcode {
    // former micro-crate: openai-to-commandcode
    use openproxy_translate::openai::openai_to_commandcode::openai_to_command_code_request;
    use serde_json::json;
    #[test]
    fn minimal_request_shape() {
        // Recorded smallest ok:
        // ("m", {"messages":[]}, true, null,
        //  {"now":0,"uuid":"u","cwd":"/x","platform":"linux"})
        let out = openai_to_command_code_request(
            &json!("m"),
            &json!({"messages": []}),
            &json!(true),
            &json!(null),
            &json!({"now": 0, "uuid": "u", "cwd": "/x", "platform": "linux"}),
        )
        .unwrap();
        assert_eq!(out["threadId"], json!("u"));
        assert_eq!(out["config"]["workingDir"], json!("/x"));
        assert_eq!(out["config"]["environment"], json!("linux"));
        assert_eq!(out["params"]["model"], json!("m"));
    }

    #[test]
    fn invalid_time_value_errors() {
        // Recorded: ({}, "x", 0, {"a":"b"}, {"a":"b"}) -> "Invalid time value".
        let out = openai_to_command_code_request(
            &json!({}),
            &json!("x"),
            &json!(0),
            &json!({"a": "b"}),
            &json!({"a": "b"}),
        );
        assert!(out.is_err());
    }
}

mod openai_to_cursor_request {
    // former micro-crate: openai-to-cursor-request
    use openproxy_translate::openai::openai_to_cursor_request::openai_to_cursor_request;
    use serde_json::json;
    #[test]
    fn minimal_request_defaults() {
        // Recorded: ({}, 0, {"a":"b"}, null) -> {"messages":[],"max_tokens":32000}.
        let out = openai_to_cursor_request(&json!({}), &json!(0), &json!({"a": "b"}), &json!(null))
            .unwrap();
        assert_eq!(out, json!({"messages": [], "max_tokens": 32000}));
    }
}

mod openai_to_gemini_request {
    // former micro-crate: openai-to-gemini-request
    use openproxy_translate::gemini::openai_to_gemini_request::{
        openai_to_antigravity_request, openai_to_gemini_cli_request, openai_to_gemini_request,
    };
    use serde_json::{Value, json};
    type Translate = fn(&Value, &Value, &Value, &Value, &Value) -> Result<Value, String>;

    const VARIANTS: [(&str, Translate); 3] = [
        ("openaiToGeminiRequest", openai_to_gemini_request),
        ("openaiToGeminiCLIRequest", openai_to_gemini_cli_request),
        ("openaiToAntigravityRequest", openai_to_antigravity_request),
    ];

    #[test]
    fn gemini_request_minimal_shape() {
        // Recorded ok for openaiToGeminiRequest:
        // ("gemini-2.5-pro", 5, true, null, entropy) ->
        // {"model":"gemini-2.5-pro","contents":[],"generationConfig":{},
        //  "safetySettings":[…5 OFF thresholds…]}.
        let out = openai_to_gemini_request(
            &json!("gemini-2.5-pro"),
            &json!(5),
            &json!(true),
            &json!(null),
            &json!({"now": 1767225600000_i64, "uuids": [], "rands": [], "thoughtSigs": {}}),
        )
        .unwrap();
        assert_eq!(out["model"], json!("gemini-2.5-pro"));
        assert!(out.get("contents").is_some());
        assert!(out.get("safetySettings").is_some());
    }

    #[test]
    fn null_body_throws_for_all_variants() {
        // Recorded: body null -> "Cannot read properties of null
        // (reading 'temperature')" for all three variants.
        for (name, f) in VARIANTS {
            let out = f(
                &json!("m"),
                &json!(null),
                &json!(true),
                &json!(null),
                &json!({"now": 0}),
            );
            assert!(out.is_err(), "{name}: expected Err for null body");
        }
    }
}

mod openai_to_kiro_request {
    // former micro-crate: openai-to-kiro-request
    use openproxy_translate::kiro::openai_to_kiro_request::openai_to_kiro_request;
    use serde_json::json;
    #[test]
    fn minimal_request_shape() {
        // Recorded ok:
        // ("m", {"messages":[{"role":"user","content":"hi"}]}, true,
        //  {"rawHeaders":{"x-session-id":"sess-168"},"connectionId":"conn-168",
        //   "providerSpecificData":{"authMethod":"api_key"}},
        //  {"now":1767225600000_i64,"uuid":"123e4567-e89b-42d3-a456-426614174000"})
        let out = openai_to_kiro_request(
            &json!("m"),
            &json!({"messages": [{"role": "user", "content": "hi"}]}),
            &json!(true),
            &json!({
                "rawHeaders": {"x-session-id": "sess-168"},
                "connectionId": "conn-168",
                "providerSpecificData": {"authMethod": "api_key"},
            }),
            &json!({"now": 1767225600000_i64, "uuid": "123e4567-e89b-42d3-a456-426614174000"}),
        )
        .unwrap();
        assert_eq!(out["__kiroUpstreamModel"], json!("m"));
        assert_eq!(out["inferenceConfig"]["maxTokens"], json!(32000));
        let content = out["conversationState"]["currentMessage"]["userInputMessage"]["content"]
            .as_str()
            .unwrap();
        assert!(
            content.contains("hi"),
            "user text carried through: {content}"
        );
        assert!(
            content.contains("2026-01-01"),
            "entropy.now pins the clock: {content}"
        );
    }

    #[test]
    fn null_body_throws_messages_read() {
        // Recorded: body null -> "Cannot read properties of null
        // (reading 'messages')".
        let out = openai_to_kiro_request(
            &json!("m"),
            &json!(null),
            &json!(true),
            &json!({}),
            &json!({"now": 0}),
        );
        assert!(out.is_err());
    }
}

mod openai_to_ollama {
    // former micro-crate: openai-to-ollama
    use openproxy_translate::openai::openai_to_ollama::openai_to_ollama_request;
    use serde_json::json;
    #[test]
    fn recorded_minimal_case() {
        // Recorded: ({"a":{"b":"c"}}, {}, {}) ->
        // {"model":{"a":{"b":"c"}},"messages":{"$undefined":true},"stream":{}}.
        let out =
            openai_to_ollama_request(&json!({"a": {"b": "c"}}), &json!({}), &json!({})).unwrap();
        assert_eq!(out["model"], json!({"a": {"b": "c"}}));
        assert_eq!(out["stream"], json!({}));
        // messages absent on the body surfaces as the undefined marker.
        assert_eq!(out["messages"], json!({"$undefined": true}));
    }
}

mod openai_to_vertex_request {
    // former micro-crate: openai-to-vertex
    use openproxy_translate::vertex::openai_to_vertex_request::openai_to_vertex_request;
    use serde_json::{Value, json};
    fn translate(model: Value, body: Value) -> Result<Value, String> {
        openai_to_vertex_request(&model, &body, &Value::Null, &Value::Null, &Value::Null)
    }

    #[test]
    fn minimal_body_produces_vertex_shape() {
        let out = translate(json!("gemini-2.5-pro"), json!({"messages": []})).unwrap();
        assert!(out.get("contents").is_some());
        assert!(out.get("generationConfig").is_some());
        assert!(out.get("safetySettings").is_some());
    }

    #[test]
    fn null_body_throws_like_js() {
        // Recorded corpus: `body: null` → JS TypeError reading
        // `body.temperature` inside the gemini translation.
        let err = translate(Value::Null, Value::Null).unwrap_err();
        assert!(
            err.contains("temperature") || err.contains("null"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn translation_is_deterministic_with_staged_entropy() {
        // The staged `entropy` contract ({now, uuids, rands, thoughtSigs})
        // makes every draw deterministic; the same input + entropy must
        // produce identical output across calls. (Entropy shape per
        // `openai-to-gemini-request` port module docs; values taken from
        // the recorded corpus.)
        let entropy = json!({
            "now": 1767225600000i64,
            "uuids": [
                "11111111-2222-4333-8444-555555555555",
                "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                "01234567-89ab-4cde-8f01-23456789abcd",
                "fedcba98-7654-4210-8fed-cba987654321",
                "99999999-8888-4777-8666-555544443333",
                "12345678-1234-4234-8234-123456789012",
                "abcdef01-2345-4678-89ab-cdef01234567",
                "0f1e2d3c-4b5a-4978-8a9b-0c1d2e3f4a5b"
            ],
            "rands": [0.1, 0.9, 0.5, 0.3, 0.7, 0.2, 0.8, 0.4],
            "thoughtSigs": {}
        });
        let body = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello"}
            ]
        });
        let t = |b: &Value| {
            openai_to_vertex_request(
                &json!("gemini-2.5-pro"),
                b,
                &Value::Null,
                &Value::Null,
                &entropy,
            )
        };
        let a = t(&body).unwrap();
        let b = t(&body).unwrap();
        assert_eq!(a, b);
    }
}

mod responses_compact {
    // former micro-crate: responses-compact
    use openproxy_translate::responses::responses_compact::{
        ChatPipeline, cors_headers, flag_compact, post_with_pipeline,
    };
    use serde_json::{Value, json};
    #[test]
    fn flag() {
        assert_eq!(
            flag_compact(&json!({"model": "m"})),
            json!({"model": "m", "_compact": true})
        );
        assert_eq!(flag_compact(&json!([1])), json!([1]));
        assert_eq!(flag_compact(&json!("s")), json!("s"));
    }

    #[test]
    fn cors() {
        assert_eq!(
            cors_headers()["Access-Control-Allow-Methods"],
            "GET, POST, OPTIONS"
        );
    }

    struct EchoPipeline;
    impl ChatPipeline for EchoPipeline {
        fn handle_chat(&self, body: &Value) -> Result<Value, String> {
            Ok(json!({"echoed": body}))
        }
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut f = Box::pin(f);
        loop {
            match f.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(v) => return v,
                std::task::Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn post_flags_compact_and_delegates() {
        let out = block_on(post_with_pipeline(json!({"model": "m"}), &EchoPipeline)).unwrap();
        assert_eq!(out["echoed"]["_compact"], json!(true));
        assert_eq!(out["echoed"]["model"], json!("m"));
    }
}

mod responses_stream_helpers {
    // former micro-crate: responses-stream-helpers
    use openproxy_translate::responses::responses_stream_helpers::{
        is_openai_responses_terminal_event as terminal, openai_responses_event_name as event_name,
    };
    use serde_json::{Value, json};
    #[test]
    fn truthy_event_name_is_echoed_verbatim() {
        // Any truthy JSON value is returned unchanged — including non-strings.
        for name in [
            json!("response.created"),
            json!(true),
            json!(["a", 1]),
            json!({"a": "b"}),
            json!(1),
        ] {
            assert_eq!(event_name(&name, &Value::Null), Some(name.clone()));
        }
    }

    #[test]
    fn falsy_event_name_falls_back_to_chunk_type() {
        let chunk = json!({"type": "response.output_text.delta", "delta": "hi"});
        for name in [Value::Null, json!(false), json!(0), json!("")] {
            assert_eq!(
                event_name(&name, &chunk),
                Some(json!("response.output_text.delta"))
            );
        }
    }

    #[test]
    fn no_name_and_no_string_type_yields_none() {
        assert_eq!(event_name(&Value::Null, &Value::Null), None);
        assert_eq!(event_name(&json!(0), &json!("x")), None); // primitive chunk
        assert_eq!(event_name(&json!(""), &json!({"type": 5})), None); // non-string type
        assert_eq!(event_name(&json!(""), &json!({})), None);
    }

    #[test]
    fn terminal_names_are_detected() {
        for name in [
            "response.completed",
            "response.done",
            "response.failed",
            "error",
        ] {
            assert!(terminal(&json!(name), &Value::Null), "name {name}");
        }
        // Same names arriving via chunk.type.
        let chunk = json!({"type": "response.completed"});
        assert!(terminal(&Value::Null, &chunk));
        // Non-terminal name.
        assert!(!terminal(&json!("response.created"), &Value::Null));
    }

    #[test]
    fn terminal_status_in_chunk_response_is_detected() {
        for status in ["completed", "failed"] {
            let chunk =
                json!({"type": "response.output_text.delta", "response": {"status": status}});
            assert!(terminal(&Value::Null, &chunk), "status {status}");
        }
        // Other statuses / missing response are not terminal.
        assert!(!terminal(
            &Value::Null,
            &json!({"response": {"status": "in_progress"}})
        ));
        assert!(!terminal(&Value::Null, &json!({"response": {}})));
        assert!(!terminal(&Value::Null, &json!({"response": "completed"})));
        // A terminal name wins even when status says otherwise.
        assert!(terminal(
            &json!("error"),
            &json!({"response": {"status": "in_progress"}})
        ));
    }

    #[test]
    fn non_string_event_name_falls_through_to_status() {
        // Truthy non-string event_name → name resolves to it (not a string),
        // so the name check misses and only the status check can fire.
        let chunk = json!({"response": {"status": "completed"}});
        assert!(terminal(&json!(true), &chunk));
        assert!(!terminal(&json!(true), &Value::Null));
    }
}

mod concerns {
    // former micro-crate: translator-concerns
    use openproxy_translate::shared::concerns::{
        DataUri, Entropy, ThinkingOverride, apply_thinking, budget_to_effort, budget_to_level,
        canonicalize_kiro_conversation, collapse_text_parts, default_claude_tool_type,
        effort_to_budget, effort_to_thinking_level, encode_data_uri, ensure_tool_call_ids,
        extract_reasoning_text, extract_thinking, fallback_tool_call_id,
        fix_missing_tool_responses, generate_tool_call_id, get_tool_call_ids, has_tool_results,
        kiro_empty_user_content, lift_reasoning_aliases, normalize_kiro_tool_specs,
        open_ai_completion_to_claude_message, parse_data_uri, parse_suffix, reasoning_delta,
        safe_parse_json, should_default_claude_tool_type, strip_thinking_suffix, to_open_ai_finish,
        validate_kiro_conversation,
    };
    use serde_json::{Value, json};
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
            should_default_claude_tool_type(
                &json!("p"),
                &json!("claude"),
                &json!([{}]),
                &providers,
            )
            .unwrap()
        );
        assert!(
            !should_default_claude_tool_type(
                &json!("p"),
                &json!("openai"),
                &json!([{}]),
                &providers,
            )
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
}

mod translator_console_logs {
    // former micro-crate: translator-console-logs
    use openproxy_translate::shared::translator_console_logs::{
        ConsoleLogBuffer, delete_envelope, delete_from, get_envelope, get_from,
    };
    use serde_json::json;
    #[test]
    fn envelopes() {
        assert_eq!(
            get_envelope(&json!(["a"])),
            json!({"success": true, "logs": ["a"]})
        );
        assert_eq!(delete_envelope(), json!({"success": true}));
    }

    #[test]
    fn buffer_get_and_delete() {
        let buffer = ConsoleLogBuffer::new();
        buffer.push(json!({"level": "log", "args": ["hi"]}));
        buffer.push(json!({"level": "error", "args": ["boom"]}));
        assert_eq!(
            get_from(&buffer),
            json!({"success": true, "logs": [{"level": "log", "args": ["hi"]}, {"level": "error", "args": ["boom"]}]})
        );
        assert_eq!(delete_from(&buffer), json!({"success": true}));
        assert_eq!(get_from(&buffer), json!({"success": true, "logs": []}));
    }
}

mod formats {
    // former micro-crate: translator-formats
    use openproxy_translate::shared::formats::{DetectedFormat, detect_format_by_endpoint};
    use serde_json::json;
    #[test]
    fn responses_endpoint_wins_first() {
        assert_eq!(
            detect_format_by_endpoint("/v1/responses", &json!({})),
            Some(DetectedFormat::OpenaiResponses)
        );
        // Even with an array `input`, responses is checked before chat.
        assert_eq!(
            detect_format_by_endpoint("/v1/responses", &json!({"input": []})),
            Some(DetectedFormat::OpenaiResponses)
        );
        // Substring match, not segment match.
        assert_eq!(
            detect_format_by_endpoint("/api/v1/responses/abc", &json!(null)),
            Some(DetectedFormat::OpenaiResponses)
        );
    }

    #[test]
    fn messages_endpoint_is_claude() {
        assert_eq!(
            detect_format_by_endpoint("/v1/messages", &json!({})),
            Some(DetectedFormat::Claude)
        );
        assert_eq!(
            detect_format_by_endpoint("/v1/messages/count_tokens", &json!(null)),
            Some(DetectedFormat::Claude)
        );
    }

    #[test]
    fn chat_completions_requires_array_input() {
        assert_eq!(
            detect_format_by_endpoint("/v1/chat/completions", &json!({"input": [1, 2]})),
            Some(DetectedFormat::Openai)
        );
        // Non-array / missing input → null fall-through.
        assert_eq!(
            detect_format_by_endpoint("/v1/chat/completions", &json!({"input": "x"})),
            None
        );
        assert_eq!(
            detect_format_by_endpoint("/v1/chat/completions", &json!({})),
            None
        );
        assert_eq!(
            detect_format_by_endpoint("/v1/chat/completions", &json!(null)),
            None
        );
    }

    #[test]
    fn unmatched_paths_return_none() {
        for p in ["/v1/models", "/", "/v1/embeddings", ""] {
            assert_eq!(detect_format_by_endpoint(p, &json!({})), None, "{p}");
        }
    }

    #[test]
    fn format_strings_match_js_values() {
        assert_eq!(DetectedFormat::Openai.as_str(), "openai");
        assert_eq!(DetectedFormat::OpenaiResponses.as_str(), "openai-responses");
        assert_eq!(DetectedFormat::Claude.as_str(), "claude");
    }
}

mod translator_load {
    // former micro-crate: translator-load
    use openproxy_translate::shared::translator_load::{get_from, load_precheck};
    use serde_json::json;
    #[test]
    fn precheck_rules() {
        assert_eq!(
            load_precheck(None).unwrap()["error"],
            json!("File parameter required")
        );
        assert_eq!(
            load_precheck(Some("")).unwrap()["error"],
            json!("File parameter required")
        );
        assert_eq!(
            load_precheck(Some("../etc/passwd")).unwrap()["error"],
            json!("Invalid file name")
        );
        assert_eq!(load_precheck(Some("7_res_client.json")), None);
        assert_eq!(load_precheck(Some("1_req_client.json")), None);
    }

    #[test]
    fn get_from_reads_missing_and_invalid() {
        let dir =
            std::env::temp_dir().join(format!("openproxy-translator-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1_req_client.json"), "{\"a\":1}").unwrap();
        assert_eq!(
            get_from(&dir, "1_req_client.json").unwrap(),
            json!({"success": true, "content": "{\"a\":1}"})
        );
        assert_eq!(
            get_from(&dir, "2_req_source.json").unwrap(),
            json!({"success": false, "error": "File not found"})
        );
        assert_eq!(
            get_from(&dir, "../evil").unwrap(),
            json!({"success": false, "error": "Invalid file name"})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod translator_save {
    // former micro-crate: translator-save
    use openproxy_translate::shared::translator_save::{post_to, save_precheck};
    use serde_json::json;
    #[test]
    fn precheck_rules() {
        assert_eq!(
            save_precheck(&json!({"file": "1_req_client.json"})).unwrap()["error"],
            json!("File and content required")
        );
        assert_eq!(
            save_precheck(&json!({"content": "x"})).unwrap()["error"],
            json!("File and content required")
        );
        assert_eq!(
            save_precheck(&json!({"file": "evil", "content": "x"})).unwrap()["error"],
            json!("Invalid file name")
        );
        // Empty-string content is writable in JS (only undefined fails).
        assert_eq!(
            save_precheck(&json!({"file": "5_res_provider.txt", "content": ""})),
            None
        );
        assert_eq!(
            save_precheck(&json!({"file": "5_res_provider.txt", "content": null})),
            None
        );
    }

    #[test]
    fn post_to_writes_and_rejects() {
        let dir =
            std::env::temp_dir().join(format!("openproxy-translator-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = post_to(
            &dir,
            &json!({"file": "5_res_provider.txt", "content": "hello"}),
        )
        .unwrap();
        assert_eq!(out, json!({"success": true}));
        assert_eq!(
            std::fs::read_to_string(dir.join("5_res_provider.txt")).unwrap(),
            "hello"
        );
        // Non-string content is stringified (server behaviour).
        post_to(
            &dir,
            &json!({"file": "7_res_client.json", "content": {"a": 1}}),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("7_res_client.json")).unwrap(),
            "{\"a\":1}"
        );
        assert_eq!(
            post_to(&dir, &json!({"file": "evil", "content": "x"})).unwrap(),
            json!({"success": false, "error": "Invalid file name"})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod translator_send {
    // former micro-crate: translator-send
    use openproxy_translate::shared::translator_send::{
        ChatExecutor, ExecutorResponse, first_active_connection, post_with_executor,
        project_credentials, refreshed_update_data, send_precheck,
    };
    use serde_json::{Value, json};
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut f = Box::pin(f);
        loop {
            match f.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(v) => return v,
                std::task::Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    struct FakeExecutor {
        calls: Mutex<Vec<String>>,
        fail_first_with: Option<u16>,
        refreshed: Value,
    }

    impl ChatExecutor for FakeExecutor {
        fn execute(
            &self,
            _provider: &str,
            _model: &str,
            _body: &Value,
            _stream: bool,
            _credentials: &Value,
        ) -> Result<ExecutorResponse, String> {
            let mut calls = self.calls.lock().unwrap();
            calls.push("execute".to_string());
            let n = calls.len();
            if self.fail_first_with.is_some_and(|s| s > 0) && n == 1 {
                return Ok(ExecutorResponse {
                    status: self.fail_first_with.unwrap(),
                    body: "unauthorized".to_string(),
                });
            }
            Ok(ExecutorResponse {
                status: 200,
                body: "data: ok\n\n".to_string(),
            })
        }

        fn refresh_credentials(
            &self,
            _provider: &str,
            _credentials: &Value,
        ) -> Result<Value, String> {
            self.calls.lock().unwrap().push("refresh".to_string());
            Ok(self.refreshed.clone())
        }
    }

    fn store_with_connection() -> openproxy_db::sqlite_store::SqliteStore {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        store
            .create_provider_connection(
                &json!({"provider": "openai", "apiKey": "k1", "isActive": true}),
            )
            .unwrap();
        store
    }

    #[test]
    fn refresh_shaping() {
        let conn = json!({"id": "c1", "providerSpecificData": {"keep": 1}});
        let fresh = json!({"accessToken": "at", "expiresIn": 3600, "copilotToken": "ct"});
        let upd = refreshed_update_data(&conn, &fresh, 1700000000000);
        assert_eq!(upd["accessToken"], json!("at"));
        assert_eq!(upd["expiresAt"], json!("2023-11-14T23:13:20.000Z"));
        assert_eq!(upd["providerSpecificData"]["keep"], json!(1));
        assert_eq!(upd["providerSpecificData"]["copilotToken"], json!("ct"));
        // Falsy fields are dropped; explicit expiresAt passes through.
        let upd2 = refreshed_update_data(
            &conn,
            &json!({"accessToken": "", "expiresAt": "2027-01-01T00:00:00.000Z"}),
            0,
        );
        assert!(upd2.get("accessToken").is_none());
        assert_eq!(upd2["expiresAt"], json!("2027-01-01T00:00:00.000Z"));
    }

    #[test]
    fn precheck_projection_active() {
        assert_eq!(
            send_precheck(&json!({"provider": "p"})).unwrap()["error"],
            json!("provider, model, and body required")
        );
        assert_eq!(
            send_precheck(&json!({"provider": "p", "model": "m", "body": {}})),
            None
        );
        let conns = vec![json!({"id": "0", "isActive": false}), json!({"id": "1"})];
        assert_eq!(first_active_connection(&conns).unwrap()["id"], json!("1"));
        let creds = project_credentials(
            &json!({"id": "c9", "apiKey": "k", "providerSpecificData": {"copilotToken": "ct", "copilotTokenExpiresAt": 5}}),
        );
        assert_eq!(creds["connectionId"], json!("c9"));
        assert_eq!(creds["copilotToken"], json!("ct"));
        assert_eq!(creds["copilotTokenExpiresAt"], json!(5));
    }

    #[test]
    fn post_executes_and_returns_sse_body() {
        let store = store_with_connection();
        let executor = FakeExecutor {
            calls: Mutex::new(Vec::new()),
            fail_first_with: None,
            refreshed: json!({}),
        };
        let out = block_on(post_with_executor(
            json!({"provider": "openai", "model": "gpt-4o", "body": {"messages": []}}),
            &store,
            &executor,
        ))
        .unwrap();
        assert_eq!(out["success"], json!(true));
        assert_eq!(out["status"], json!(200));
        assert_eq!(out["body"], json!("data: ok\n\n"));
        assert_eq!(out["headers"]["Content-Type"], json!("text/event-stream"));
    }

    #[test]
    fn post_refreshes_on_401_and_retries_once() {
        let store = store_with_connection();
        let executor = FakeExecutor {
            calls: Mutex::new(Vec::new()),
            fail_first_with: Some(401),
            refreshed: json!({"accessToken": "fresh"}),
        };
        let out = block_on(post_with_executor(
            json!({"provider": "openai", "model": "gpt-4o", "body": {"messages": []}}),
            &store,
            &executor,
        ))
        .unwrap();
        assert_eq!(out["success"], json!(true));
        assert_eq!(
            executor.calls.lock().unwrap().as_slice(),
            ["execute", "refresh", "execute"]
        );
        // Refreshed token was persisted to the connection.
        let conns = store
            .get_provider_connections(Some("openai"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], json!("fresh"));
    }

    #[test]
    fn post_no_active_connection_errors() {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        let executor = FakeExecutor {
            calls: Mutex::new(Vec::new()),
            fail_first_with: None,
            refreshed: json!({}),
        };
        let out = block_on(post_with_executor(
            json!({"provider": "openai", "model": "gpt-4o", "body": {"messages": []}}),
            &store,
            &executor,
        ))
        .unwrap();
        assert_eq!(out["success"], json!(false));
        assert!(
            out["error"]
                .as_str()
                .unwrap()
                .contains("No active connection")
        );
        assert!(executor.calls.lock().unwrap().is_empty());
    }
}

mod translator_translate {
    // former micro-crate: translator-translate
    use openproxy_translate::shared::translator_translate::{
        BuiltRequest, RequestBuilder, first_active_connection, outer_precheck, post_with,
        project_credentials, step3_precheck, stream_flag, unwrap_body,
    };
    use serde_json::{Value, json};

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut f = Box::pin(f);
        loop {
            match f.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(v) => return v,
                std::task::Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    struct FakeBuilder;
    impl RequestBuilder for FakeBuilder {
        fn build_request(
            &self,
            provider: &str,
            model: &str,
            body: &Value,
            _stream: bool,
            credentials: &Value,
        ) -> Result<BuiltRequest, String> {
            Ok(BuiltRequest {
                url: format!("https://example.test/{provider}/chat"),
                headers: json!({"Authorization": format!("Bearer {}", credentials.get("apiKey").and_then(Value::as_str).unwrap_or(""))}),
                body: json!({"model": model, "echo": body}),
            })
        }
    }

    fn store_with_connection() -> openproxy_db::sqlite_store::SqliteStore {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        store
            .create_provider_connection(
                &json!({"provider": "openai", "apiKey": "k1", "isActive": true}),
            )
            .unwrap();
        store
    }
    #[test]
    fn prechecks_and_unwrap() {
        assert_eq!(
            outer_precheck(&json!({})).unwrap()["error"],
            json!("Step and body required")
        );
        assert_eq!(outer_precheck(&json!({"step": 2, "body": {}})), None);
        assert_eq!(
            unwrap_body(&json!({"body": {"a": 1}, "x": 2})),
            json!({"a": 1})
        );
        assert_eq!(unwrap_body(&json!({"x": 2})), json!({"x": 2}));
        assert_eq!(
            unwrap_body(&json!({"body": null, "x": 2})),
            json!({"body": null, "x": 2})
        );
        assert!(stream_flag(&json!({})));
        assert!(!stream_flag(&json!({"stream": false})));
        assert!(stream_flag(&json!({"stream": 0})));
        assert_eq!(
            step3_precheck(&json!({"provider": "p"})).unwrap()["error"],
            json!("provider and model required")
        );
        assert_eq!(
            step3_precheck(&json!({"provider": "p", "model": "m"})),
            None
        );
    }

    #[test]
    fn active_connection_and_projection() {
        let conns = vec![
            json!({"id": "1", "isActive": false}),
            json!({"id": "2", "apiKey": "k"}),
        ];
        assert_eq!(first_active_connection(&conns).unwrap()["id"], json!("2"));
        let creds = project_credentials(&json!({"apiKey": "k", "projectId": "p1"}));
        assert_eq!(creds["apiKey"], json!("k"));
        assert_eq!(creds["projectId"], json!("p1"));
        assert_eq!(creds["accessToken"], json!(null));
    }

    #[test]
    fn step1_detects_openai_formats() {
        let store = store_with_connection();
        let out = block_on(post_with(
            json!({"step": 1, "body": {"model": "openai/gpt-4o", "messages": [{"role": "user", "content": "hi"}]}}),
            &store,
            None,
        ))
        .unwrap();
        assert_eq!(out["success"], json!(true));
        assert_eq!(out["result"]["provider"], json!("openai"));
        assert_eq!(out["result"]["model"], json!("gpt-4o"));
        assert_eq!(out["result"]["sourceFormat"], json!("openai"));
        assert_eq!(out["result"]["targetFormat"], json!("openai"));
    }

    #[test]
    fn step2_openai_is_identity_and_invalid_step_errors() {
        let store = store_with_connection();
        let out = block_on(post_with(
            json!({"step": 2, "body": {"model": "openai/gpt-4o", "messages": [{"role": "user", "content": "hi"}], "stream": false}}),
            &store,
            None,
        ))
        .unwrap();
        assert_eq!(out["success"], json!(true));
        assert_eq!(out["result"]["body"]["messages"][0]["content"], json!("hi"));
        // Oracle step 2 result is exactly {body} (no provider/model/
        // sourceFormat extras; those are step 1's result).
        let keys: Vec<&str> = out["result"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["body"]);
        let bad = block_on(post_with(json!({"step": 9, "body": {}}), &store, None)).unwrap();
        assert_eq!(
            bad,
            json!({"success": false, "error": "Invalid step (1-3)"})
        );
    }

    #[test]
    fn step3_builds_request_via_builder() {
        let store = store_with_connection();
        let out = block_on(post_with(
            json!({"step": 3, "body": {"provider": "openai", "model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}], "stream": false}}),
            &store,
            Some(&FakeBuilder),
        ))
        .unwrap();
        assert_eq!(out["success"], json!(true));
        assert_eq!(
            out["result"]["url"],
            json!("https://example.test/openai/chat")
        );
        assert_eq!(
            out["result"]["headers"]["Authorization"],
            json!("Bearer k1")
        );
        // Oracle step 3 result is exactly {url,headers,body}.
        let mut keys: Vec<&str> = out["result"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["body", "headers", "url"]);
        // Step 3 without a builder errors naming the missing injection.
        let err = block_on(post_with(
            json!({"step": 3, "body": {"provider": "openai", "model": "gpt-4o", "messages": []}}),
            &store,
            None,
        ));
        assert!(err.is_err());
    }
}
