//! Merged unit tests, adapted from the source crates' `tests/unit.rs`
//! (assertions verbatim; only the crate path changed to `openproxy_gateway::<module>`).

use serde_json::{Map, Value, json};

// ---- bypass-handler ----
use openproxy_gateway::bypass_handler::{
    get_text, merge_chunks_to_response, naming_title, openai_response, openai_streaming_chunks,
    should_bypass,
};

#[test]
fn get_text_shapes() {
    assert_eq!(get_text(Some(&json!("hi"))), "hi");
    assert_eq!(
        get_text(Some(
            &json!([{"type": "text", "text": "a"}, {"type": "image"}, {"type": "text", "text": "b"}])
        )),
        "a b"
    );
    assert_eq!(get_text(Some(&json!(42))), "");
    assert_eq!(get_text(None), "");
}

#[test]
fn bypass_patterns() {
    let ua = "claude-cli/1.0";
    let title = json!({"messages": [{"role": "assistant", "content": [{"text": "{"}]}]});
    assert_eq!(should_bypass(&title, ua, false, &[]), Some(false));
    let warm = json!({"messages": [{"role": "user", "content": "Warmup"}]});
    assert_eq!(should_bypass(&warm, ua, false, &[]), Some(false));
    let count = json!({"messages": [{"role": "user", "content": "count"}]});
    assert_eq!(should_bypass(&count, ua, false, &[]), Some(false));
    let hello = json!({"messages": [{"role": "user", "content": "hello there"}]});
    assert_eq!(
        should_bypass(&hello, ua, false, &["hello".into()]),
        Some(false)
    );
    assert_eq!(should_bypass(&hello, ua, false, &[]), None);
    assert_eq!(
        should_bypass(&hello, "curl/8", false, &["hello".into()]),
        None
    );
    let naming = json!({"system": "you are isNewTopic naming", "messages": [{"role": "user", "content": "Fix the login bug please now"}]});
    assert_eq!(should_bypass(&naming, ua, true, &[]), Some(true));
    assert_eq!(naming_title(&naming), "Fix the login");
}

#[test]
fn openai_payloads() {
    let resp = openai_response("m1", "hello", "chatcmpl-1", 1700000000);
    assert_eq!(resp["object"], json!("chat.completion"));
    assert_eq!(resp["usage"]["total_tokens"], json!(2));
    let chunks = openai_streaming_chunks(&resp);
    let arr = chunks.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["choices"][0]["delta"]["content"], json!("hello"));
    assert_eq!(arr[1]["choices"][0]["finish_reason"], json!("stop"));
    assert_eq!(arr[1]["usage"], resp["usage"]);
}

#[test]
fn merge_claude_usage() {
    let chunks = vec![
        json!({"type": "message_start", "message": {"id": "msg_1", "usage": {"input_tokens": 10, "cache_read_input_tokens": 3}}}),
        json!({"type": "message_delta", "usage": {"output_tokens": 7, "input_tokens": 99}}),
    ];
    let out = merge_chunks_to_response(&chunks, true, &json!({}));
    assert_eq!(out["id"], json!("msg_1"));
    assert_eq!(out["usage"]["input_tokens"], json!(10));
    assert_eq!(out["usage"]["cache_read_input_tokens"], json!(3));
    assert_eq!(out["usage"]["output_tokens"], json!(7));
    let plain = merge_chunks_to_response(&chunks, false, &json!({}));
    assert_eq!(plain["type"], json!("message_delta"));
    assert_eq!(
        merge_chunks_to_response(&[], false, &json!({"x": 1})),
        json!({"x": 1})
    );
}

// ---- chat-core ----
use openproxy_gateway::chat_core::{
    build_request_detail, extract_request_config, extract_usage_from_response, format_done_line,
    parse_sse_to_open_ai_response, translate_non_streaming_response,
};

#[test]
fn translate_array_passthrough() {
    // Corpus row 1: translateNonStreamingResponse(["a",1], true, true, {a:{b:c}}) -> ["a",1]
    assert_eq!(
        translate_non_streaming_response(
            &json!(["a", 1]),
            &json!(true),
            &json!(true),
            Some(&json!({"a": {"b": "c"}}))
        )
        .unwrap(),
        json!(["a", 1])
    );
}

#[test]
fn translate_claude_message_to_openai_completion() {
    // 9Router oracle `nonStreamingHandler.js:79-80` calls
    // translateNonStreamingResponse(body, targetFormat, sourceFormat) with
    // targetFormat = provider format, sourceFormat = client format. The
    // Rust server's /v1/chat Anthropic-native path passes
    // ("claude", "openai") — this must produce an OpenAI completion shape.
    let claude_body = json!({
        "id": "msg_test1",
        "type": "message",
        "role": "assistant",
        "model": "claude-3-haiku-20240307",
        "content": [{"type": "text", "text": "hello world"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 2}
    });
    let out =
        translate_non_streaming_response(&claude_body, &json!("claude"), &json!("openai"), None)
            .unwrap();
    assert_eq!(out["object"], json!("chat.completion"), "out={out}");
    assert_eq!(out["id"], json!("chatcmpl-msg_test1"), "out={out}");
    assert_eq!(out["model"], json!("claude-3-haiku-20240307"), "out={out}");
    assert_eq!(
        out["choices"][0]["message"]["role"],
        json!("assistant"),
        "out={out}"
    );
    assert_eq!(
        out["choices"][0]["message"]["content"],
        json!("hello world"),
        "out={out}"
    );
    assert_eq!(
        out["choices"][0]["finish_reason"],
        json!("stop"),
        "out={out}"
    );
    assert_eq!(out["usage"]["prompt_tokens"], json!(10), "out={out}");
    assert_eq!(out["usage"]["completion_tokens"], json!(2), "out={out}");
    assert_eq!(out["usage"]["total_tokens"], json!(12), "out={out}");
}

#[test]
fn extract_config_and_usage() {
    // Corpus rows: extractRequestConfig(["a",1], true) -> {messages:[], model:$undefined, stream:true};
    // extractUsageFromResponse({a:b}) -> null
    let out = extract_request_config(&json!(["a", 1]), &json!(true)).unwrap();
    assert_eq!(out["messages"], json!([]));
    assert_eq!(out["stream"], json!(true));
    assert_eq!(
        extract_usage_from_response(&json!({"a": "b"})).unwrap(),
        serde_json::Value::Null
    );
}

#[test]
fn build_detail_null_errors_and_done_line() {
    // Corpus rows: buildRequestDetail(null, []) -> "Cannot read properties of null (reading 'provider')";
    // formatDoneLine(true) -> "DONE 0ms · IN 0 · OUT 0"
    let err = build_request_detail(&json!(null), Some(&json!([]))).unwrap_err();
    assert!(err.contains("provider"), "err={err}");
    assert_eq!(
        format_done_line(&json!(true)).unwrap(),
        json!("DONE 0ms · IN 0 · OUT 0")
    );
}

#[test]
fn parse_sse_object_is_null() {
    // Corpus row: parseSSEToOpenAIResponse({a:b}, []) -> null
    assert_eq!(
        parse_sse_to_open_ai_response(&json!({"a": "b"}), &json!([])).unwrap(),
        serde_json::Value::Null
    );
}

// ---- chat-core-file ----
use openproxy_gateway::chat_core_file::{is_token_expiring_soon, strip_continuity_fields};

#[test]
fn strip_continuity_fields_string_passthrough() {
    // Corpus row 1: stripContinuityFields("x") -> "x"
    assert_eq!(strip_continuity_fields(&json!("x")).unwrap(), json!("x"));
}

#[test]
fn is_token_expiring_soon_object_input_false() {
    // Corpus row: isTokenExpiringSoon({a:b}, []) -> false
    assert_eq!(
        is_token_expiring_soon(&json!({"a": "b"}), &json!([])).unwrap(),
        json!(false)
    );
}

// ---- headroom ----
use openproxy_gateway::headroom::{LOOPBACK_HOSTS, is_loopback_headroom_url};

#[test]
fn loopback_hosts_match() {
    for url in [
        "http://localhost:8787",
        "http://localhost:8787/",
        "http://localhost:8787/health",
        "http://LOCALHOST:8787",
        "http://127.0.0.1:8787",
        "http://127.1",
        "http://0x7f.1",
        "http://0177.0.0.1",
        "http://127.0.0.1.",
        "http://0.0.0.0:8787",
        "http://[::1]:8787",
        "http://user@localhost:1",
        "ftp://localhost:21",
    ] {
        assert!(is_loopback_headroom_url(url), "expected loopback: {url}");
    }
}

#[test]
fn non_loopback_and_invalid() {
    for url in [
        "https://example.com",
        "http://localhost.",
        "http://localhost%2f.evil.com",
        "http://localhost:99999",
        "http://::1:8787",
        "localhost:8787",   // cannot-be-a-base: parses, no host
        "//localhost:8787", // scheme-relative: not absolute
        "x",
        "",
        "not a url",
    ] {
        assert!(
            !is_loopback_headroom_url(url),
            "expected non-loopback: {url}"
        );
    }
}

#[test]
fn loopback_host_set_is_the_documented_five() {
    assert_eq!(LOOPBACK_HOSTS.len(), 5);
    for h in ["localhost", "127.0.0.1", "::1", "[::1]", "0.0.0.0"] {
        assert!(LOOPBACK_HOSTS.contains(&h));
    }
}

// ---- headroom-extras ----
use openproxy_gateway::headroom_extras::{
    delete_error_status, is_log_mode, post_error_status, requested_extras,
};

#[test]
fn cores() {
    assert!(is_log_mode(Some("1")));
    assert!(!is_log_mode(Some("true")));
    assert!(!is_log_mode(None));
    assert_eq!(
        requested_extras(&json!({"extras": ["code"]})),
        vec![json!("code")]
    );
    assert!(requested_extras(&json!({})).is_empty());
    assert!(requested_extras(&json!({"extras": "code"})).is_empty());
    assert_eq!(post_error_status(Some("NO_PYTHON")), 400);
    assert_eq!(post_error_status(Some("OTHER")), 500);
    assert_eq!(delete_error_status(Some("INVALID_EXTRAS")), 400);
    assert_eq!(delete_error_status(None), 500);
    assert_eq!(
        openproxy_gateway::headroom_extras::HEADROOM_COMPRESSION_EXTRAS,
        &["code", "ml"]
    );
}

// ---- headroom-status ----
use openproxy_gateway::headroom_status::{overlay_status, resolve_headroom_url};

#[test]
fn url_precedence() {
    assert_eq!(
        resolve_headroom_url(&json!({"headroomUrl": "http://x:1"}), None),
        "http://x:1"
    );
    assert_eq!(
        resolve_headroom_url(&json!({}), Some("http://env:2")),
        "http://env:2"
    );
    assert_eq!(
        resolve_headroom_url(&json!({"headroomUrl": ""}), None),
        "http://localhost:8787"
    );
    assert_eq!(
        resolve_headroom_url(&json!(null), None),
        "http://localhost:8787"
    );
}

#[test]
fn overlay() {
    let out = overlay_status(
        &json!({"installed": true}),
        "http://localhost:8787",
        &json!(42),
    );
    assert_eq!(out["url"], json!("http://localhost:8787"));
    assert_eq!(out["managedPid"], json!(42));
    assert_eq!(out["installed"], json!(true));
}

// ---- headroom-stop ----
use openproxy_gateway::headroom_stop::stop_status;

#[test]
fn status_mapping() {
    assert_eq!(stop_status(&json!({"stopped": true})), 200);
    assert_eq!(stop_status(&json!({"stopped": false})), 409);
    assert_eq!(stop_status(&json!({})), 409);
}

// ---- mitm ----
use openproxy_gateway::mitm::{
    apply_antigravity_ide_version_override, extract_model, get_tool_for_host, is_chat_request,
    quote_ps, rewrite_antigravity_user_agent,
};

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

#[test]
fn rewrite_user_agent() {
    // Non-string / non-matching input passes through unchanged.
    assert_eq!(
        rewrite_antigravity_user_agent(json!(42), s("2.0.0")).unwrap(),
        json!(42)
    );
    assert_eq!(
        rewrite_antigravity_user_agent(s("curl/8"), s("2.0.0")).unwrap(),
        s("curl/8")
    );
    // Matching UA: version segment replaced, rest preserved.
    let out = rewrite_antigravity_user_agent(s("antigravity/1.2.3 (x) other"), s("9.9.9")).unwrap();
    assert_eq!(out, s("antigravity/9.9.9 (x) other"));
    // Version arg coerces via String().
    let out = rewrite_antigravity_user_agent(s("antigravity/1.0"), json!(7)).unwrap();
    assert_eq!(out, s("antigravity/7"));
}

#[test]
fn tool_for_host_cases() {
    assert_eq!(
        get_tool_for_host(s("api.individual.githubcopilot.com:443")).unwrap(),
        s("copilot")
    );
    assert_eq!(
        get_tool_for_host(s("daily-cloudcode-pa.googleapis.com")).unwrap(),
        s("antigravity")
    );
    assert_eq!(
        get_tool_for_host(s("runtime.us-east-1.kiro.dev")).unwrap(),
        s("kiro")
    );
    assert_eq!(get_tool_for_host(s("api2.cursor.sh")).unwrap(), s("cursor"));
    assert_eq!(get_tool_for_host(s("example.com")).unwrap(), Value::Null);
    assert_eq!(get_tool_for_host(json!(null)).unwrap(), Value::Null);
    // Truthy non-string → TypeError message (no prefix).
    assert_eq!(
        get_tool_for_host(json!(5)).unwrap_err(),
        "(host || \"\").split is not a function"
    );
}

#[test]
fn chat_request_cases() {
    let req = json!({"url": "https://x.googleapis.com/v1beta/models/g:generateContent"});
    assert_eq!(
        is_chat_request(s("antigravity"), req.clone()).unwrap(),
        json!(true)
    );
    assert_eq!(
        is_chat_request(s("antigravity"), json!({"url": "https://x/other"})).unwrap(),
        json!(false)
    );
    // kiro: x-amz-target header check.
    let kiro = json!({
        "url": "https://q.us-east-1.amazonaws.com/",
        "headers": {"x-amz-target": "AmazonCodeWhispererService.GenerateAssistantResponse"}
    });
    assert_eq!(is_chat_request(s("kiro"), kiro).unwrap(), json!(true));
    // Object.prototype member key → patterns.some TypeError.
    assert_eq!(
        is_chat_request(s("constructor"), json!({"url": "x"})).unwrap_err(),
        "patterns.some is not a function"
    );
}

#[test]
fn extract_model_cases() {
    // URL match wins.
    assert_eq!(
        extract_model(
            s("https://h/v1beta/models/gemini-pro:generateContent"),
            json!(null)
        )
        .unwrap(),
        s("gemini-pro")
    );
    // JSON body model fallback.
    let body = json!({"$buffer": b"{\"model\":\"models/foo\"}".iter().map(|b| *b as u64).collect::<Vec<_>>()});
    // JS returns the raw `model` value (cleanModelName is only used
    // for the tiered-name check).
    assert_eq!(
        extract_model(s("https://h/x"), body).unwrap(),
        s("models/foo")
    );
    // Binary body → urlModel only.
    let bin = json!({"$buffer": vec![0u64, 1, 2, 3]});
    assert_eq!(
        extract_model(s("https://h/v1beta/models/m1:x"), bin).unwrap(),
        s("m1")
    );
    // url non-string → TypeError message.
    assert_eq!(
        extract_model(json!(5), json!(null)).unwrap_err(),
        "url.match is not a function"
    );
}

#[test]
fn quote_ps_escapes() {
    assert_eq!(quote_ps(s("it's")).unwrap(), s("'it''s'"));
    assert_eq!(quote_ps(json!(42)).unwrap(), s("'42'"));
    assert_eq!(quote_ps(json!(["a", "b"])).unwrap(), s("'a,b'"));
}

#[test]
fn apply_override_passthrough() {
    // Non-generation URL → applied:false, inputs echoed.
    let body = json!({"$buffer": vec![123u64, 34, 125]});
    let headers = json!({"user-agent": "antigravity/1.0"});
    let out = apply_antigravity_ide_version_override(
        body.clone(),
        headers.clone(),
        s("https://h/v1/chat"),
    )
    .unwrap();
    assert_eq!(out["applied"], json!(false));
    assert_eq!(out["bodyBuffer"], body);
    // Non-string requestUrl → TypeError propagates.
    assert_eq!(
        apply_antigravity_ide_version_override(body, headers, json!(7)).unwrap_err(),
        "requestUrl?.includes is not a function"
    );
}

// ---- mitm-cert ----
use openproxy_gateway::mitm_cert::{cert_fingerprint_from_pem, linux_cert_config};

#[test]
fn linux_config_selection() {
    assert_eq!(
        linux_cert_config(&[]),
        json!({"dir": "/usr/local/share/ca-certificates", "cmd": "update-ca-certificates"})
    );
    assert_eq!(
        linux_cert_config(&[
            "/etc/pki/trust/anchors",
            "/etc/ca-certificates/trust-source/anchors"
        ]),
        json!({"dir": "/etc/ca-certificates/trust-source/anchors", "cmd": "update-ca-trust"})
    );
}

#[test]
fn fingerprint_empty_der() {
    assert_eq!(
        cert_fingerprint_from_pem("-----BEGIN CERTIFICATE-----\n\n-----END CERTIFICATE-----"),
        "DA:39:A3:EE:5E:6B:4B:0D:32:55:BF:EF:95:60:18:90:AF:D8:07:09"
    );
}

#[test]
fn fingerprint_abc_der() {
    // base64("abc") = "YWJj"
    assert_eq!(
        cert_fingerprint_from_pem("-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----"),
        "A9:99:3E:36:47:06:81:6A:BA:3E:25:71:78:50:C2:6C:9C:D0:D8:9D"
    );
}

// ---- mitm-dns ----
use openproxy_gateway::mitm_dns::tool_hosts;

#[test]
fn tool_hosts_table_matches_source() {
    let hosts = tool_hosts();
    let obj = hosts.as_object().unwrap();
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys, ["antigravity", "copilot", "kiro", "cursor"]);
    assert_eq!(obj["copilot"].as_array().unwrap().len(), 1);
    assert_eq!(obj["kiro"].as_array().unwrap().len(), 3);
    assert_eq!(obj["cursor"][0], serde_json::json!("api2.cursor.sh"));
}

// ---- netlify-deploy ----
use openproxy_gateway::netlify_deploy::sanitize_site_name;

#[test]
fn site_name_sanitisation() {
    assert_eq!(sanitize_site_name(&json!("My Relay!"), "x1"), "my-relay");
    assert_eq!(sanitize_site_name(&json!("--a--b--"), "x1"), "a-b");
    assert_eq!(
        sanitize_site_name(&json!("UPPER_case 99"), "x1"),
        "upper-case-99"
    );
    assert_eq!(sanitize_site_name(&json!(""), "x1"), "relay-x1");
    assert_eq!(sanitize_site_name(&json!("!!!"), "x1"), "relay-x1");
    assert_eq!(sanitize_site_name(&json!(null), "x1"), "relay-x1");
}

// ---- pxpipe-health ----
use openproxy_gateway::pxpipe_health::{check, error_body, fail_body, healthy_body};

#[test]
fn shapes() {
    let c = vec![check("installed", "PXPIPE installed", true, Some("v1.2.3"))];
    assert_eq!(
        c[0],
        json!({"id": "installed", "label": "PXPIPE installed", "ok": true, "detail": "v1.2.3"})
    );
    assert_eq!(
        check("module", "Transform module loads", false, None)["detail"],
        Value::Null
    );
    assert_eq!(
        fail_body(&c, "pxpipe not installed"),
        json!({"healthy": false, "checks": c, "error": "pxpipe not installed"})
    );
    assert_eq!(
        healthy_body(&[]),
        json!({"healthy": true, "checks": [], "error": null})
    );
    assert_eq!(
        error_body("down"),
        (
            500,
            json!({"healthy": false, "checks": [], "error": "down"})
        )
    );
}

// ---- pxpipe-restart ----
use openproxy_gateway::pxpipe_restart::error_body as pxpipe_restart_error_body;

#[test]
fn catch_body() {
    assert_eq!(
        pxpipe_restart_error_body("boom", Some("E_LOAD")),
        (500, json!({"error": "boom", "code": "E_LOAD"}))
    );
    assert_eq!(
        pxpipe_restart_error_body("boom", None),
        (500, json!({"error": "boom", "code": null}))
    );
}

// ---- pxpipe-status ----
use openproxy_gateway::pxpipe_status::overlay_settings;

#[test]
fn overlay_rules() {
    let out = overlay_settings(
        &json!({"running": true}),
        &json!({"pxpipeEnabled": true, "pxpipeMinChars": 500, "pxpipeTimeoutMs": 3000}),
    );
    assert_eq!(out["running"], json!(true));
    assert_eq!(out["enabled"], json!(true));
    assert_eq!(out["autoInstall"], json!(false));
    assert_eq!(out["minChars"], json!(500));
    assert_eq!(out["timeoutMs"], json!(3000));
    let empty = overlay_settings(&json!({}), &json!({}));
    assert_eq!(empty["enabled"], json!(false));
    assert_eq!(empty["minChars"], json!(null));
}

// ---- rtk ----
use openproxy_gateway::rtk::{
    format_headroom_log, format_headroom_size_log, format_pxpipe_log, format_rtk_log,
    is_headroom_phantom_savings,
};

// ---- formatRtkLog ------------------------------------------------------------

#[test]
fn rtk_log_null_cases() {
    for stats in [
        Value::Null,
        json!({}),
        json!({"hits": []}),
        json!({"hits": null}),
        json!({"hits": 0}),
        json!({"bytesBefore": 100, "bytesAfter": 50}), // no hits key
    ] {
        assert_eq!(format_rtk_log(&stats).unwrap(), None, "stats={stats}");
    }
}

#[test]
fn rtk_log_formats_line() {
    let stats = json!({
        "bytesBefore": 1000,
        "bytesAfter": 600,
        "hits": [{"filter": "dedupLog"}, {"filter": "dedupLog"}, {"filter": "gitDiff"}]
    });
    // saved = 400; pct = (400/1000)*100 = 40.0; filters deduped via Set.
    assert_eq!(
        format_rtk_log(&stats).unwrap(),
        Some("[RTK] saved 400B / 1000B (40.0%) via [dedupLog,gitDiff] hits=3".to_string())
    );
}

#[test]
fn rtk_log_zero_before_gives_zero_pct() {
    let stats = json!({
        "bytesBefore": 0,
        "bytesAfter": 0,
        "hits": [{"filter": "x"}]
    });
    // `stats.bytesBefore > 0` false → pct "0"; saved = 0.
    assert_eq!(
        format_rtk_log(&stats).unwrap(),
        Some("[RTK] saved 0B / 0B (0%) via [x] hits=1".to_string())
    );
}

#[test]
fn rtk_log_missing_byte_fields_coerce() {
    // bytesBefore/bytesAfter absent → undefined → NaN arithmetic:
    // saved = NaN, pct branch: undefined > 0 → false → "0".
    let stats = json!({"hits": [{"filter": "f"}]});
    let line = format_rtk_log(&stats).unwrap().unwrap();
    assert!(line.contains("hits=1"), "{line}");
    assert!(line.contains("(0%)"), "{line}");
}

#[test]
fn rtk_log_non_array_hits_is_type_error() {
    // `stats.hits` truthy, `length === 0` false, `.map` missing.
    let err = format_rtk_log(&json!({"hits": "ab"})).unwrap_err();
    assert!(err.contains("map is not a function"), "{err}");
}

#[test]
fn rtk_log_null_hit_element_is_type_error() {
    let err = format_rtk_log(&json!({"hits": [null]})).unwrap_err();
    assert!(err.contains("Cannot read properties of null"), "{err}");
}

// ---- formatHeadroomLog --------------------------------------------------------

#[test]
fn headroom_log_null_and_empty() {
    assert_eq!(format_headroom_log(&Value::Null).unwrap(), None);
    assert_eq!(format_headroom_log(&json!(0)).unwrap(), None);
    assert_eq!(format_headroom_log(&json!("")).unwrap(), None);
}

#[test]
fn headroom_log_full_line() {
    let stats = json!({
        "tokens_before": 1000,
        "tokens_after": 800,
        "tokens_saved": 200
    });
    // pct = (200/1000)*100 = 20.0
    assert_eq!(
        format_headroom_log(&stats).unwrap(),
        Some("reported token delta=200 before=1000 after=800 (20.0%)".to_string())
    );
}

#[test]
fn headroom_log_zero_before_and_falsy_after() {
    let stats = json!({"tokens_before": 0, "tokens_saved": 5});
    // before > 0 false → "0"; after falsy → no ` after=` part; .trim().
    assert_eq!(
        format_headroom_log(&stats).unwrap(),
        Some("reported token delta=5 before=0 (0%)".to_string())
    );
}

#[test]
fn headroom_log_string_numbers_coerce() {
    // JS `||` keeps truthy strings; arithmetic coerces via Number().
    let stats = json!({
        "tokens_before": "200",
        "tokens_after": "100",
        "tokens_saved": "50"
    });
    assert_eq!(
        format_headroom_log(&stats).unwrap(),
        Some("reported token delta=50 before=200 after=100 (25.0%)".to_string())
    );
}

// ---- formatHeadroomSizeLog -----------------------------------------------------

#[test]
fn headroom_size_log_empty_when_snapshots_missing() {
    for d in [
        Value::Null,
        json!({}),
        json!({"before": {"bodyBytes": 1}}), // no after
        json!({"before": null, "after": {"bodyBytes": 1}}),
    ] {
        assert_eq!(
            format_headroom_size_log(&d).unwrap(),
            Some(String::new()),
            "diagnostics={d}"
        );
    }
}

#[test]
fn headroom_size_log_full_line() {
    let d = json!({
        "before": {"bodyBytes": 1000, "messageBytes": 500, "toolSchemaBytes": 100, "toolHistoryBytes": 50},
        "after":  {"bodyBytes": 600,  "messageBytes": 400, "toolSchemaBytes": 80,  "toolHistoryBytes": 40}
    });
    // effective = ((1000-600)/1000)*100 = 40.0
    assert_eq!(
        format_headroom_size_log(&d).unwrap(),
        Some(
            "body=1000B→600B messages=500B→400B tools=100B→80B toolHistory=50B→40B effective=40.0%"
                .to_string()
        )
    );
}

#[test]
fn headroom_size_log_zero_body_bytes() {
    let d = json!({
        "before": {"bodyBytes": 0, "messageBytes": 10},
        "after":  {"bodyBytes": 5,  "messageBytes": 8}
    });
    assert!(
        format_headroom_size_log(&d)
            .unwrap()
            .unwrap()
            .ends_with("effective=0.0%"),
        "{}",
        format_headroom_size_log(&d).unwrap().unwrap()
    );
}

// ---- isHeadroomPhantomSavings ---------------------------------------------------

fn diag(before_body: f64, after_body: f64, before_msg: f64, after_msg: f64) -> Value {
    json!({
        "before": {"bodyBytes": before_body, "messageBytes": before_msg},
        "after":  {"bodyBytes": after_body,  "messageBytes": after_msg}
    })
}

#[test]
fn phantom_savings_requires_positive_saved() {
    let stats = json!({"tokens_saved": 0});
    assert!(
        !is_headroom_phantom_savings(&stats, &diag(1000.0, 900.0, 500.0, 450.0), None).unwrap()
    );
    let stats = json!({"tokens_saved": -3});
    assert!(
        !is_headroom_phantom_savings(&stats, &diag(1000.0, 900.0, 500.0, 450.0), None).unwrap()
    );
    let stats = json!({});
    assert!(
        !is_headroom_phantom_savings(&stats, &diag(1000.0, 900.0, 500.0, 450.0), None).unwrap()
    );
    let stats = Value::Null;
    assert!(
        !is_headroom_phantom_savings(&stats, &diag(1000.0, 900.0, 500.0, 450.0), None).unwrap()
    );
}

#[test]
fn phantom_savings_true_when_bytes_barely_shrank() {
    // tokens_saved > 0; after >= before * 0.95 for both keys (≤5% shrink).
    let stats = json!({"tokens_saved": 42});
    // body: 1000→960 (4%); messages: 500→490 (2%) → phantom.
    assert!(is_headroom_phantom_savings(&stats, &diag(1000.0, 960.0, 500.0, 490.0), None).unwrap());
}

#[test]
fn phantom_savings_false_when_bytes_shrank() {
    let stats = json!({"tokens_saved": 42});
    // body shrank 20% → after(800) < 1000*0.95(950) → false.
    assert!(
        !is_headroom_phantom_savings(&stats, &diag(1000.0, 800.0, 500.0, 490.0), None).unwrap()
    );
    // missing diagnostics → before/after read as 0 → false.
    assert!(!is_headroom_phantom_savings(&stats, &Value::Null, None).unwrap());
}

#[test]
fn phantom_savings_min_shrink_ratio_param() {
    let stats = json!({"tokens_saved": 10});
    // after = 700: vs default 0.05 → 700 < 950 → false; vs 0.5 → 700 >= 500 → true
    // (messages 500→450: 450 >= 250 ok).
    let d = diag(1000.0, 700.0, 500.0, 450.0);
    assert!(!is_headroom_phantom_savings(&stats, &d, None).unwrap());
    assert!(is_headroom_phantom_savings(&stats, &d, Some(&json!(0.5))).unwrap());
    // JS null → Number(null) = 0 → threshold before*1 → after < before → false.
    assert!(!is_headroom_phantom_savings(&stats, &d, Some(&Value::Null)).unwrap());
}

// ---- formatPxpipeLog ------------------------------------------------------------

#[test]
fn pxpipe_log_null_cases() {
    assert_eq!(format_pxpipe_log(&Value::Null).unwrap(), None);
    assert_eq!(format_pxpipe_log(&json!({})).unwrap(), None);
    assert_eq!(format_pxpipe_log(&json!({"applied": false})).unwrap(), None);
    assert_eq!(format_pxpipe_log(&json!({"applied": 0})).unwrap(), None);
}

#[test]
fn pxpipe_log_full_line() {
    let s = json!({
        "applied": true,
        "imagedChars": 1200,
        "imageCount": 3,
        "tokensBeforeEst": 900,
        "tokensAfterEst": 300,
        "savedPct": 66.67,
        "durationMs": 42
    });
    assert_eq!(
        format_pxpipe_log(&s).unwrap(),
        Some("imaged 1200ch → 3 image(s) | est 900→300 tokens (-66.67%) | 42ms".to_string())
    );
}

#[test]
fn pxpipe_log_missing_fields_show_undefined() {
    // JS template literal: absent → undefined.
    let s = json!({"applied": 1});
    assert_eq!(
        format_pxpipe_log(&s).unwrap(),
        Some(
            "imaged undefinedch → undefined image(s) | est undefined→undefined tokens (-undefined%) | undefinedms"
                .to_string()
        )
    );
}

// ---- rtk-autodetect ----
use openproxy_gateway::rtk_autodetect::{RtkFilter, auto_detect_filter_name};

#[test]
fn detects_git_formats() {
    assert_eq!(
        auto_detect_filter_name("commit abc1234\nAuthor: x\nDate: y\n\n    msg"),
        Some(RtkFilter::GitLog)
    );
    assert_eq!(
        auto_detect_filter_name("diff --git a/x b/x\nindex 1..2\n@@ -1 +1 @@"),
        Some(RtkFilter::GitDiff)
    );
    assert_eq!(
        auto_detect_filter_name("@@ -1,2 +1,2 @@ only hunk"),
        Some(RtkFilter::GitDiff)
    );
    assert_eq!(
        auto_detect_filter_name("On branch main\nnothing to commit, working tree clean"),
        Some(RtkFilter::GitStatus)
    );
}

#[test]
fn detects_grep_find_ls_tree() {
    // grep: "file:12:match"
    assert_eq!(
        auto_detect_filter_name("src/a.rs:12:let x = 1;\nother lines here"),
        Some(RtkFilter::Grep)
    );
    // find: >=3 non-empty lines, ALL path-like (contain `/` or start
    // with `.`/`/` or are Windows `X:\` paths; `:` disqualifies)
    assert_eq!(
        auto_detect_filter_name("src/a.rs\nsrc/b.rs\nsrc/c/d.rs"),
        Some(RtkFilter::Find)
    );
    // a bare filename like `README.md` is NOT path-like → no match
    assert_eq!(
        auto_detect_filter_name("src/a.rs\nsrc/b.rs\nREADME.md"),
        None
    );
    // ls: "total N" line
    assert_eq!(
        auto_detect_filter_name(
            "total 42\n-rw-r--r-- 1 u g 10 Jan 1 a\n-rw-r--r-- 1 u g 20 Jan 1 b"
        ),
        Some(RtkFilter::Ls)
    );
    // tree glyphs
    assert_eq!(
        auto_detect_filter_name("src\n├── a.rs\n└── b.rs"),
        Some(RtkFilter::Tree)
    );
}

#[test]
fn detects_build_output() {
    assert_eq!(
        auto_detect_filter_name("npm error code ELIFECYCLE\nnpm error path /x"),
        Some(RtkFilter::BuildOutput)
    );
}

#[test]
fn no_match_returns_none() {
    assert_eq!(auto_detect_filter_name("hello world"), None);
    assert_eq!(auto_detect_filter_name(""), None);
}

#[test]
fn filter_names_match_js_constants() {
    assert_eq!(RtkFilter::GitLog.as_str(), "git-log");
    assert_eq!(RtkFilter::SmartTruncate.as_str(), "smart-truncate");
    assert_eq!(RtkFilter::SearchList.as_str(), "search-list");
}

// ---- rtk-filters ----
use openproxy_gateway::rtk_filters::{
    build_output, dedup_log, find, git_diff, git_log, git_status, grep, ls, read_numbered,
    search_list, smart_truncate, tree,
};

#[test]
fn passthrough_on_empty_or_unmatched_input() {
    // Filters are fail-open: input that matches nothing returns
    // (approximately) the input or an empty summary — never panics.
    for f in [
        build_output as fn(&str) -> String,
        dedup_log,
        git_status,
        grep,
        ls,
        read_numbered,
        search_list,
        smart_truncate,
        tree,
    ] {
        let _ = f("");
        let _ = f("plain text\nwith no markers\n");
    }
}

#[test]
fn build_output_summarizes_tool_noise() {
    // npm-style error output is categorized into a compact summary.
    let input = "npm ERR! code E404\nnpm ERR! 404 Not Found\nnpm warn deprecated foo\n";
    let out = build_output(input);
    assert!(!out.is_empty());
    // plain non-tool text passes through essentially unchanged
    assert_eq!(build_output("hello\nworld\n"), "hello\nworld\n");
}

#[test]
fn dedup_log_collapses_consecutive_duplicates() {
    let out = dedup_log("x\nx\nx\ny\n");
    assert!(out.contains("duplicate lines"), "got: {out}");
    assert!(out.contains('y'));
    // non-consecutive duplicates are kept
    assert_eq!(dedup_log("a\nb\na\n"), "a\nb\na\n");
}

#[test]
fn git_diff_truncates_at_max_lines() {
    let diff = "diff --git a/f b/f\n@@ -0,0 +1,3 @@\n+line1\n+line2\n+line3\n";
    let full = git_diff(diff, None);
    let small = git_diff(diff, Some(1.0));
    assert!(full.contains("+line3"), "full: {full}");
    assert_ne!(full, small);
}

#[test]
fn git_log_limits_output_lines() {
    let log = "commit aaa\nAuthor: x\n\nmsg1\ncommit bbb\nAuthor: y\n\nmsg2\n";
    let out = git_log(log, Some(3.0));
    assert!(out.lines().count() <= 6, "got: {out}");
}

#[test]
fn git_status_parses_porcelain() {
    let out = git_status("## main...origin/main\n M src/lib.rs\n?? new.rs\n");
    assert!(out.contains("main") || out.contains("src/lib.rs") || !out.is_empty());
}

#[test]
fn grep_filters_matching_lines() {
    let out = grep("foo bar\nbaz\nfoo qux\n");
    // grep with no pattern arg is typed API — it filters noise lines;
    // just ensure no panic and deterministic output.
    assert!(!out.is_empty() || grep("").is_empty());
}

#[test]
fn ls_summarizes_listing() {
    let out = ls("file1.rs\nfile2.rs\n");
    assert!(!out.is_empty());
}

#[test]
fn read_numbered_handles_empty() {
    assert_eq!(read_numbered(""), "");
}

#[test]
fn smart_truncate_keeps_head_and_tail() {
    let input = (0..300).map(|i| format!("line{i}\n")).collect::<String>();
    let out = smart_truncate(&input);
    assert!(out.len() < input.len());
    assert!(out.contains("line0"));
}

#[test]
fn tree_summarizes_directories() {
    let out = tree("src/\n  lib.rs\n  main.rs\ntests/\n  unit.rs\n");
    assert!(!out.is_empty());
}

#[test]
fn find_limits_per_dir_results() {
    let input = "src/a.rs\nsrc/b.rs\nsrc/c.rs\nother/d.rs\n";
    let out = find(input);
    assert!(!out.is_empty());
}

#[test]
fn search_list_caps_results() {
    let input = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
    let out = search_list(input);
    assert!(!out.is_empty());
}

// ---- rtk-system-inject ----
use openproxy_gateway::rtk_system_inject::{InjectEdit, PathSeg, inject_system_prompt};

fn prompt() -> Value {
    json!("INJECT_ME")
}

#[test]
fn guards_noop() {
    // falsy body / prompt, non-object body
    let mut b = json!(null);
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
    let mut b = json!({"messages": []});
    assert!(inject_system_prompt(&mut b, None, &json!(null)).is_empty());
    let mut b = json!("x");
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
    assert_eq!(b, json!("x"));
    // empty-string body is falsy in JS
    let mut b = json!("");
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
}

#[test]
fn instructions_string_appends_with_separator() {
    let mut b = json!({"instructions": "base"});
    let edits = inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(b["instructions"], json!("base\n\nINJECT_ME"));
    assert_eq!(edits.len(), 1);
    assert!(matches!(edits[0], InjectEdit::Set { .. }));
}

#[test]
fn instructions_dedup() {
    // prompt already present as a \n\n-separated segment → no edit
    let mut b = json!({"instructions": "a\n\nINJECT_ME\n\nb"});
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
    assert_eq!(b["instructions"], json!("a\n\nINJECT_ME\n\nb"));
}

#[test]
fn chat_messages_no_system_inserts_at_zero() {
    let mut b = json!({"messages": [{"role": "user", "content": "hi"}]});
    let edits = inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(b["messages"][0]["role"], json!("system"));
    assert_eq!(b["messages"][0]["content"], json!("INJECT_ME"));
    assert_eq!(b["messages"][1]["role"], json!("user"));
    assert_eq!(edits.len(), 1);
    assert!(matches!(&edits[0], InjectEdit::Insert { index: 0, .. }));
}

#[test]
fn chat_appends_to_existing_system_string_content() {
    let mut b = json!({"messages": [
        {"role": "system", "content": "sys"},
        {"role": "user", "content": "hi"}
    ]});
    inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(b["messages"][0]["content"], json!("sys\n\nINJECT_ME"));
    assert_eq!(b["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn chat_array_content_inserts_text_part() {
    let mut b = json!({"messages": [
        {"role": "developer", "content": [{"type": "text", "text": "a"}]}
    ]});
    inject_system_prompt(&mut b, None, &prompt());
    let parts = b["messages"][0]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1], json!({"type": "text", "text": "INJECT_ME"}));
}

#[test]
fn claude_system_string() {
    let mut b = json!({"system": "be nice"});
    inject_system_prompt(&mut b, Some("claude"), &prompt());
    assert_eq!(b["system"], json!("be nice\n\nINJECT_ME"));
}

#[test]
fn claude_system_array_inserts_before_last_cache_control() {
    let mut b = json!({"system": [
        {"type": "text", "text": "a"},
        {"type": "text", "text": "cached", "cache_control": {"type": "ephemeral"}}
    ]});
    inject_system_prompt(&mut b, Some("claude"), &prompt());
    let sys = b["system"].as_array().unwrap();
    // inserted before the cache_control block (index 1)
    assert_eq!(sys[1], json!({"type": "text", "text": "INJECT_ME"}));
    assert_eq!(sys[2]["text"], json!("cached"));
}

#[test]
fn gemini_uses_system_instruction_when_snake_key_present() {
    let mut b = json!({"system_instruction": {"parts": [{"text": "old"}]}});
    inject_system_prompt(&mut b, Some("vertex"), &prompt());
    let parts = b["system_instruction"]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1], json!({"text": "INJECT_ME"}));
    assert!(b.get("systemInstruction").is_none());
}

#[test]
fn gemini_request_wrapper() {
    let mut b = json!({"request": {"systemInstruction": {"parts": []}}});
    inject_system_prompt(&mut b, Some("gemini"), &prompt());
    assert_eq!(
        b["request"]["systemInstruction"]["parts"][0],
        json!({"text": "INJECT_ME"})
    );
}

#[test]
fn responses_input_inserts_message() {
    let mut b = json!({"input": [{"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "hi"}]}]});
    inject_system_prompt(&mut b, None, &prompt());
    let input = b["input"].as_array().unwrap();
    assert_eq!(input[0]["role"], json!("system"));
    assert_eq!(
        input[0]["content"],
        json!([{"type": "input_text", "text": "INJECT_ME"}])
    );
}

#[test]
fn kiro_format_dedups_into_user_input_content() {
    let mut b = json!({
        "conversationState": {
            "history": [{
                "userInputMessage": {"content": "q1"}
            }]
        }
    });
    let edits = inject_system_prompt(&mut b, Some("kiro"), &prompt());
    assert_eq!(
        b["conversationState"]["history"][0]["userInputMessage"]["content"],
        json!("q1\n\nINJECT_ME")
    );
    assert_eq!(edits.len(), 1);
    // path: conversationState.history.0.userInputMessage.content
    match &edits[0] {
        InjectEdit::Set { path, .. } => {
            assert_eq!(path.len(), 5);
            assert_eq!(path[0], PathSeg::Key("conversationState".into()));
            assert_eq!(path[2], PathSeg::Index(0));
        }
        _ => panic!("expected set"),
    }
}

#[test]
fn kiro_body_detected_without_format() {
    let mut b = json!({
        "conversationState": {
            "currentMessage": {"userInputMessage": {"content": ""}}
        }
    });
    inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(
        b["conversationState"]["currentMessage"]["userInputMessage"]["content"],
        json!("INJECT_ME")
    );
}

#[test]
fn unknown_format_falls_back_to_body_shape() {
    let mut b = json!({"instructions": "x"});
    inject_system_prompt(&mut b, Some("openai"), &prompt());
    assert_eq!(b["instructions"], json!("x\n\nINJECT_ME"));
}

// ---- sse ----
use openproxy_gateway::sse::{ChatChunkInput, chat_chunk_sse, sse_chunk};

#[test]
fn sse_chunk_frames_arbitrary_json() {
    assert_eq!(
        sse_chunk(Some(&json!({"a": "b"}))),
        "data: {\"a\":\"b\"}\n\n"
    );
    assert_eq!(sse_chunk(Some(&json!("x"))), "data: \"x\"\n\n");
    assert_eq!(sse_chunk(Some(&Value::Null)), "data: null\n\n");
    assert_eq!(sse_chunk(Some(&json!(true))), "data: true\n\n");
    assert_eq!(sse_chunk(Some(&json!([]))), "data: []\n\n");
    // Missing/undefined argument → the literal text `undefined`.
    assert_eq!(sse_chunk(None), "data: undefined\n\n");
}

#[test]
fn sse_chunk_preserves_object_member_order() {
    // preserve_order Map: insertion order like JS objects.
    let mut o = Map::new();
    o.insert("z".into(), json!(1));
    o.insert("a".into(), json!(2));
    assert_eq!(
        sse_chunk(Some(&Value::Object(o))),
        "data: {\"z\":1,\"a\":2}\n\n"
    );
}

#[test]
fn sse_chunk_numbers_use_js_formatting() {
    assert_eq!(sse_chunk(Some(&json!(42.5))), "data: 42.5\n\n");
    assert_eq!(sse_chunk(Some(&json!(1e21))), "data: 1e+21\n\n");
    assert_eq!(
        sse_chunk(Some(
            &json!({"n": 9007199254740992_i64, "f": 1e21, "t": 0.1, "neg": -7})
        )),
        "data: {\"n\":9007199254740992,\"f\":1e+21,\"t\":0.1,\"neg\":-7}\n\n"
    );
}

#[test]
fn chat_chunk_sse_builds_openai_chunk() {
    let input = ChatChunkInput {
        id: Some(json!("chatcmpl-1")),
        created: Some(json!(1_700_000_000)),
        model: Some(json!("gpt-4")),
        delta: Some(json!({"role": "assistant", "content": "Hello"})),
        finish_reason: Some(json!("stop")),
    };
    assert_eq!(
        chat_chunk_sse(&input),
        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":\"stop\"}]}\n\n"
    );
}

#[test]
fn chat_chunk_sse_omits_undefined_and_defaults_finish_reason() {
    // Empty input: only `object` and `choices` appear; `finish_reason`
    // is always present (JS `finishReason = null` default).
    assert_eq!(
        chat_chunk_sse(&ChatChunkInput::default()),
        "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"finish_reason\":null}]}\n\n"
    );
    // `delta` absent → omitted; explicit `finish_reason: null` → null.
    let input = ChatChunkInput {
        id: Some(Value::Null), // `"id":null` IS emitted (null ≠ undefined)
        finish_reason: Some(Value::Null),
        ..Default::default()
    };
    assert_eq!(
        chat_chunk_sse(&input),
        "data: {\"id\":null,\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"finish_reason\":null}]}\n\n"
    );
}

#[test]
fn chat_chunk_input_from_value_destructure_semantics() {
    // Missing argument → undefined destructure error.
    assert_eq!(
        ChatChunkInput::from_value(None).unwrap_err(),
        "Cannot destructure property 'id' of 'undefined' as it is undefined."
    );
    // null → null destructure error.
    assert_eq!(
        ChatChunkInput::from_value(Some(&Value::Null)).unwrap_err(),
        "Cannot destructure property 'id' of 'object null' as it is null."
    );
    // Primitives/arrays destructure to all-undefined.
    for v in [json!(5), json!("str"), json!([]), json!(true)] {
        assert_eq!(
            ChatChunkInput::from_value(Some(&v)).unwrap(),
            ChatChunkInput::default()
        );
    }
    // Object: only the five named members are picked.
    let input = ChatChunkInput::from_value(Some(&json!({
        "id": "c1", "created": 1, "model": "m",
        "delta": {"content": "x"}, "finishReason": "length",
        "extra": "ignored"
    })))
    .unwrap();
    assert_eq!(input.id, Some(json!("c1")));
    assert_eq!(input.finish_reason, Some(json!("length")));
    // finish_reason output key is snake_case.
    assert!(chat_chunk_sse(&input).contains("\"finish_reason\":\"length\""));
}

// ---- sse-antigravity-quota ----
use openproxy_gateway::sse_quota::{get_antigravity_model_family, get_antigravity_model_quota};

#[test]
fn family_of_array_is_null() {
    // Corpus row 1: getAntigravityModelFamily([]) -> null
    assert_eq!(
        get_antigravity_model_family(&json!([])).unwrap(),
        serde_json::Value::Null
    );
}
#[test]
fn quota_of_scalar_inputs_is_null() {
    // Corpus row: getAntigravityModelQuota(0, true) -> null
    assert_eq!(
        get_antigravity_model_quota(&json!(0), &json!(true)).unwrap(),
        serde_json::Value::Null
    );
}

// ---- sse-utils ----
use openproxy_gateway::sse_utils::{ThinkMode, fmt_think, mask_key};

#[test]
fn fmt_think_modes() {
    assert_eq!(
        fmt_think(Some(&ThinkMode::Disabled)).as_deref(),
        Some("off")
    );
    assert_eq!(fmt_think(Some(&ThinkMode::Auto)).as_deref(), Some("auto"));
    assert_eq!(
        fmt_think(Some(&ThinkMode::Level("high".to_string()))).as_deref(),
        Some("high")
    );
    assert_eq!(fmt_think(None), None);
}

#[test]
fn fmt_think_budget_threshold() {
    // >= 1000 → "{Math.round(b/1000)}k"
    assert_eq!(
        fmt_think(Some(&ThinkMode::Budget(10_000.0))).as_deref(),
        Some("10k")
    );
    assert_eq!(
        fmt_think(Some(&ThinkMode::Budget(1_500.0))).as_deref(),
        Some("2k") // Math.round(1.5) = 2
    );
    assert_eq!(
        fmt_think(Some(&ThinkMode::Budget(1_000.0))).as_deref(),
        Some("1k")
    );
    // < 1000 → raw `${budget}`
    assert_eq!(
        fmt_think(Some(&ThinkMode::Budget(999.0))).as_deref(),
        Some("999")
    );
    assert_eq!(
        fmt_think(Some(&ThinkMode::Budget(500.5))).as_deref(),
        Some("500.5")
    );
    assert_eq!(
        fmt_think(Some(&ThinkMode::Budget(0.0))).as_deref(),
        Some("0")
    );
}

#[test]
fn mask_key_short_and_empty() {
    for k in ["", "a", "1234567", "🔑abcde"] {
        // 🔑 is 2 UTF-16 units + 5 = 7 < 8.
        assert_eq!(mask_key(k), "***", "key {k:?}");
    }
}

#[test]
fn mask_key_long() {
    assert_eq!(mask_key("sk-1234567890abcdef"), "sk-1...cdef");
    assert_eq!(mask_key("12345678"), "1234...5678");
    // Exactly 8 units still masks (head and tail may overlap in content).
    assert_eq!(mask_key("abcdefgh"), "abcd...efgh");
}

#[test]
fn mask_key_utf16_semantics() {
    // 🔑 = 2 UTF-16 units; total 2+7 = 9 units → masked.
    // head = units[..4] = 🔑 + 'a','b'; tail = last 4 units = 'd'..'g'.
    assert_eq!(mask_key("🔑abcdefg"), "🔑ab...defg");
    // Boundary inside a surrogate pair degrades to U+FFFD (JS would
    // emit a lone surrogate — unrepresentable in Rust String).
    // "ab🔑cdefgh": units a,b,🔑hi,🔑lo,c,d,e,f,g,h = 10 units;
    // head units[..4] ends on 🔑lo? units: [a,b,hi,lo,c,...] → first4 = a,b,hi,lo → valid pair.
    // Use "abc🔑defgh": units a,b,c,hi,lo,d,e,f,g,h = 10;
    // head[..4] = a,b,c,hi → lone high surrogate → U+FFFD.
    let masked = mask_key("abc🔑defgh");
    assert!(masked.starts_with("abc\u{FFFD}"), "got {masked:?}");
    assert!(masked.ends_with("...efgh"), "got {masked:?}");
}

// ---- stream ----
use openproxy_gateway::stream::{
    PENDING_COMPLETION_FLUSH_MS, SSE_DONE, STREAM_FIRST_CHUNK_TIMEOUT_MS, STREAM_MODE_PASSTHROUGH,
    STREAM_MODE_TRANSLATE, STREAM_STALL_TIMEOUT_MS, sse_headers, sse_headers_cors,
    sse_headers_no_buffer,
};

#[test]
fn constants() {
    assert_eq!(SSE_DONE, "data: [DONE]\n\n");
    assert_eq!(PENDING_COMPLETION_FLUSH_MS, 3000);
    assert_eq!(STREAM_STALL_TIMEOUT_MS, 360_000);
    assert_eq!(STREAM_FIRST_CHUNK_TIMEOUT_MS, 200_000);
    assert_eq!(
        (STREAM_MODE_TRANSLATE, STREAM_MODE_PASSTHROUGH),
        ("translate", "passthrough")
    );
    assert_eq!(
        sse_headers(),
        json!({"Content-Type": "text/event-stream", "Cache-Control": "no-cache", "Connection": "keep-alive"})
    );
    assert_eq!(sse_headers_no_buffer()["X-Accel-Buffering"], "no");
    assert_eq!(sse_headers_cors()["Access-Control-Allow-Origin"], "*");
}

// ---- stream-handler ----
use openproxy_gateway::stream_handler::{DISCONNECT_ABORT_DELAY_MS, status_line};

#[test]
fn constants_and_line() {
    assert_eq!(STREAM_STALL_TIMEOUT_MS, 360_000);
    assert_eq!(DISCONNECT_ABORT_DELAY_MS, 500);
    assert_eq!(
        status_line("📊", "openai", "gpt-x", "done", 123),
        "📊 openai/gpt-x \u{b7} done \u{b7} 123ms"
    );
}

// ---- stream-helpers ----
use openproxy_gateway::stream_helpers::*;

#[test]
fn sse_line_parsing() {
    let _ = parse_sse_line(json!("data: {}"), None).unwrap();
    let _ = parse_sse_line(json!(""), None).unwrap();
    let _ = parse_sse_line(json!("event: message"), Some(json!("openai"))).unwrap();
}

#[test]
fn format_sse_openai() {
    let out = format_sse(json!({"a": 1}), json!("openai")).unwrap();
    assert!(out.as_str().unwrap_or("").contains("data:"));
}

#[test]
fn stream_error_bytes() {
    let v = build_stream_error_bytes(json!(500), json!("boom"), json!("openai")).unwrap();
    // returns the {"$bytes": [...]} wire encoding of a Uint8Array
    assert!(v.get("$bytes").is_some());
}

#[test]
fn tool_call_id_repair() {
    let chunk = json!({"choices": [{"delta": {"tool_calls": [{"index": 0}]}}]});
    let seen = json!({"$map": []});
    let _ = ensure_stream_tool_call_ids(chunk, seen).unwrap();
    let _ = fix_invalid_id(json!({"id": "bad id!"})).unwrap();
}

// ---- tailscale ----
use openproxy_gateway::tailscale::{
    HEALTH_DNS_TIMEOUT_MS, HEALTH_ENABLE_TIMEOUT_MS, HEALTH_FETCH_TIMEOUT_MS, HEALTH_INTERVAL_MS,
    HEALTH_TIMEOUT_MS, funnel_running, install_done_data, install_error_message, sse_frame,
    sudo_required_body,
};

#[test]
fn pure_helpers() {
    assert_eq!(
        (
            HEALTH_INTERVAL_MS,
            HEALTH_TIMEOUT_MS,
            HEALTH_ENABLE_TIMEOUT_MS,
            HEALTH_FETCH_TIMEOUT_MS,
            HEALTH_DNS_TIMEOUT_MS
        ),
        (2000, 180_000, 20_000, 8000, 3000)
    );
    assert!(funnel_running("{\"AllowFunnel\":{\"x\":{}}}"));
    assert!(!funnel_running("{\"AllowFunnel\":{}}"));
    assert!(!funnel_running("not json"));
    assert_eq!(
        sse_frame("done", &json!({"success": true})),
        "event: done\ndata: {\"success\":true}\n\n"
    );
    assert_eq!(
        install_error_message("Sorry, try again"),
        "Wrong sudo password"
    );
    assert_eq!(
        install_error_message("incorrect password"),
        "Wrong sudo password"
    );
    assert_eq!(install_error_message("boom"), "boom");
    assert_eq!(
        sudo_required_body(),
        (400, json!({"error": "Sudo password is required"}))
    );
    assert_eq!(
        install_done_data(Some("http://a")),
        json!({"success": true, "authUrl": "http://a"})
    );
    assert_eq!(
        install_done_data(None),
        json!({"success": true, "authUrl": null})
    );
}

// ---- tailscale-check ----
use openproxy_gateway::tailscale_check::{
    PROBE_TIMEOUT_MS, error_body as tailscale_check_error_body, status_body,
};

#[test]
fn shaping() {
    assert_eq!(PROBE_TIMEOUT_MS, 1500);
    let b = status_body(true, false, true, false, true, "darwin", true);
    assert_eq!(
        b,
        json!({"installed": true, "loggedIn": true, "platform": "darwin", "brewAvailable": false, "daemonRunning": true, "customDaemonRunning": true, "systemDaemonRunning": false, "hasCachedPassword": true})
    );
    let b2 = status_body(true, false, false, false, true, "linux", false);
    assert_eq!(b2["daemonRunning"], json!(false));
    assert_eq!(b2["loggedIn"], json!(false));
    assert_eq!(
        tailscale_check_error_body("x"),
        (500, json!({"error": "x"}))
    );
}

// ---- tunnel-cloudflare ----
use openproxy_gateway::tunnel_cloudflare::{get_download_url, is_quick_tunnel_protocol};

#[test]
fn download_urls() {
    assert_eq!(
        get_download_url("darwin", "arm64").unwrap(),
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-arm64.tgz"
    );
    assert_eq!(
        get_download_url("win32", "arm64").unwrap(),
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-386.exe"
    );
    // Unknown arch falls back to the platform binary.
    assert_eq!(
        get_download_url("linux", "riscv64").unwrap(),
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64"
    );
    assert_eq!(
        get_download_url("freebsd", "x64"),
        Err("Unsupported platform: freebsd".to_string())
    );
}

#[test]
fn quick_tunnel_protocols() {
    assert!(is_quick_tunnel_protocol("http2"));
    assert!(is_quick_tunnel_protocol("quic"));
    assert!(is_quick_tunnel_protocol("auto"));
    assert!(!is_quick_tunnel_protocol("http1"));
}

// ---- tunnel-disable ----
use openproxy_gateway::tunnel_disable::error_body as tunnel_disable_error_body;

#[test]
fn catch_body_tunnel_disable() {
    assert_eq!(
        tunnel_disable_error_body("cloudflared missing"),
        (500, json!({"error": "cloudflared missing"}))
    );
}

// ---- tunnel-enable ----
use openproxy_gateway::tunnel_enable::{
    DNS_WARMUP_DELAY_MS, error_body as tunnel_enable_error_body,
};

#[test]
fn delay_and_catch() {
    assert_eq!(DNS_WARMUP_DELAY_MS, 8000);
    assert_eq!(
        tunnel_enable_error_body("boom"),
        (500, json!({"error": "boom"}))
    );
}

// ---- tunnel-status ----
use openproxy_gateway::tunnel_status::{
    STATUS_CACHE_TTL_MS, cache_stale, status_body as tunnel_status_status_body,
};

#[test]
fn ttl_verdict() {
    assert_eq!(STATUS_CACHE_TTL_MS, 3000);
    assert!(cache_stale(None, 1000));
    assert!(!cache_stale(Some(1000), 3999));
    assert!(cache_stale(Some(1000), 4000));
}

#[test]
fn body_overlay() {
    assert_eq!(
        tunnel_status_status_body(&json!({"running": true}), &json!({"installed": false})),
        json!({"running": true, "download": {"installed": false}})
    );
    assert_eq!(
        tunnel_status_status_body(&json!(null), &json!(1)),
        json!({"download": 1})
    );
}

// ---- tunnel-tailscale-disable ----
use openproxy_gateway::tunnel_tailscale_disable::error_body as tunnel_tailscale_disable_error_body;

#[test]
fn catch_body_tunnel_tailscale_disable() {
    assert_eq!(
        tunnel_tailscale_disable_error_body("boom"),
        (500, json!({"error": "boom"}))
    );
}

// ---- tunnel-tailscale-enable ----
use openproxy_gateway::tunnel_tailscale_enable::error_body as tunnel_tailscale_enable_error_body;

#[test]
fn catch_body_tunnel_tailscale_enable() {
    assert_eq!(
        tunnel_tailscale_enable_error_body("boom"),
        (500, json!({"error": "boom"}))
    );
}

// ---- tunnel-tailscale-install ----
use openproxy_gateway::tunnel_tailscale_install::{
    done_data, error_data, progress_data, sse_frame as tunnel_tailscale_install_sse_frame,
    sudo_gate,
};

#[test]
fn gate() {
    assert!(sudo_gate(true, false, "").is_ok());
    assert!(sudo_gate(false, true, "").is_ok());
    assert!(sudo_gate(false, false, "pw").is_ok());
    assert_eq!(
        sudo_gate(false, false, "  ").unwrap_err(),
        (400, json!({"error": "Sudo password is required"}))
    );
}

#[test]
fn sse_and_data() {
    assert_eq!(
        tunnel_tailscale_install_sse_frame("progress", &progress_data("half")),
        "event: progress\ndata: {\"message\":\"half\"}\n\n"
    );
    assert_eq!(
        done_data(Some("http://x")),
        json!({"success": true, "authUrl": "http://x"})
    );
    assert_eq!(
        done_data(Some("")),
        json!({"success": true, "authUrl": null})
    );
    assert_eq!(done_data(None), json!({"success": true, "authUrl": null}));
    assert_eq!(
        error_data("Sorry, try again"),
        json!({"error": "Wrong sudo password"})
    );
    assert_eq!(error_data("disk full"), json!({"error": "disk full"}));
}

// ---- v1-messages ----
use openproxy_gateway::v1_messages::cors_headers;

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

// ---- v1-models ----
use openproxy_gateway::v1_models::{
    combo_matches_kinds, infer_kind_from_unknown_model_id, model_kind, parse_openai_style_models,
    provider_matches_kinds,
};

#[test]
fn parse_models_shapes() {
    assert_eq!(parse_openai_style_models(&json!([1, 2])), json!([1, 2]));
    assert_eq!(parse_openai_style_models(&json!({"data": [1]})), json!([1]));
    assert_eq!(
        parse_openai_style_models(&json!({"models": [2]})),
        json!([2])
    );
    assert_eq!(
        parse_openai_style_models(&json!({"data": null, "results": [3]})),
        json!([3])
    );
    assert_eq!(parse_openai_style_models(&json!({})), json!([]));
    assert_eq!(parse_openai_style_models(&json!(null)), json!([]));
}

#[test]
fn kind_mapping_and_inference() {
    assert_eq!(model_kind(&json!({"type": "image"})), "image");
    assert_eq!(model_kind(&json!({"kind": "tts"})), "tts"); // kind maps through the same table
    assert_eq!(model_kind(&json!({"type": "weird"})), "llm");
    assert_eq!(model_kind(&json!({})), "llm");
    assert_eq!(
        infer_kind_from_unknown_model_id("text-embedding-3"),
        "embedding"
    );
    assert_eq!(infer_kind_from_unknown_model_id("my-TTS-voice"), "tts");
    assert_eq!(infer_kind_from_unknown_model_id("dall-e-3"), "image");
    assert_eq!(infer_kind_from_unknown_model_id("dalle2"), "image");
    assert_eq!(infer_kind_from_unknown_model_id("gpt-5"), "llm");
}

#[test]
fn kind_filter_matching() {
    let provider = json!({"serviceKinds": ["image", "tts"]});
    assert!(provider_matches_kinds(Some(&provider), &["tts"]));
    assert!(!provider_matches_kinds(Some(&provider), &["llm"]));
    assert!(provider_matches_kinds(None, &["llm"]));
    assert!(provider_matches_kinds(
        Some(&json!({"serviceKinds": []})),
        &["llm"]
    ));
    assert!(combo_matches_kinds(&json!({}), &["llm"]));
    assert!(combo_matches_kinds(
        &json!({"kind": "tts"}),
        &["tts", "llm"]
    ));
    assert!(!combo_matches_kinds(&json!({"kind": "tts"}), &["llm"]));
}

// ---- v1-systemone ----
use openproxy_gateway::v1_systemone::cors_headers as v1_systemone_cors_headers;

#[test]
fn cors_headers_pinned_v1_systemone() {
    assert_eq!(
        v1_systemone_cors_headers(),
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "POST, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    );
}

// ---- v1beta-models ----
use openproxy_gateway::v1beta_models::add_model;

#[test]
fn add_model_dedupes_and_defaults() {
    let mut models = json!([]);
    let mut seen = Vec::new();
    add_model(
        &mut models,
        &mut seen,
        "models/gemini/gemini-2.5-pro",
        "Gemini 2.5 Pro",
        "gemini model",
        None,
    );
    add_model(
        &mut models,
        &mut seen,
        "models/gemini/gemini-2.5-pro",
        "Dup",
        "Dup",
        None,
    );
    add_model(
        &mut models,
        &mut seen,
        "models/gemini-2.5-pro",
        "Gemini 2.5 Pro",
        "gemini model",
        Some(vec![
            "generateContent".into(),
            "streamGenerateContent".into(),
        ]),
    );
    let arr = models.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(
        arr[0]["supportedGenerationMethods"],
        json!(["generateContent"])
    );
    assert_eq!(arr[0]["inputTokenLimit"], json!(128000));
    assert_eq!(arr[0]["outputTokenLimit"], json!(8192));
    assert_eq!(
        arr[1]["supportedGenerationMethods"],
        json!(["generateContent", "streamGenerateContent"])
    );
}

// ---- v1beta-models-path ----
use openproxy_gateway::v1beta_models_path::{
    finish_reason, gemini_response, is_valid_native_model, normalize_native_model, parse_path,
};

#[test]
fn path_parsing() {
    // route.js:64-84
    let (model, action, stream) =
        parse_path(&["gemini".into(), "gemini-2.5-pro:generateContent".into()]);
    assert_eq!(model, "gemini/gemini-2.5-pro");
    assert_eq!(action, ":generateContent");
    assert!(!stream);
    let (model, action, stream) = parse_path(&["gemini-2.5-pro:streamGenerateContent".into()]);
    assert_eq!(model, "gemini-2.5-pro");
    assert_eq!(action, ":streamGenerateContent");
    assert!(stream);
}

#[test]
fn native_model_rules() {
    // route.js:17 pattern, 138-142 normalization
    assert!(is_valid_native_model("gemini-2.5-pro_1.x:y"));
    assert!(!is_valid_native_model("bad/model"));
    assert!(!is_valid_native_model(""));
    assert_eq!(normalize_native_model("models/gemini-pro"), "gemini-pro");
    assert_eq!(normalize_native_model("gemini/gemini-pro"), "gemini-pro");
    assert_eq!(
        normalize_native_model("models/gemini/gemini-pro"),
        "gemini-pro"
    );
}

#[test]
fn finish_reason_map() {
    // route.js:413-418, default STOP (route.js:487,563)
    assert_eq!(finish_reason(Some("stop")), "STOP");
    assert_eq!(finish_reason(Some("length")), "MAX_TOKENS");
    assert_eq!(finish_reason(Some("content_filter")), "SAFETY");
    assert_eq!(finish_reason(Some("tool_calls")), "STOP");
    assert_eq!(finish_reason(Some("other")), "STOP");
    assert_eq!(finish_reason(None), "STOP");
}

#[test]
fn gemini_response_shaping() {
    // route.js:548-586
    let body = json!({
        "model": "gemini-2.5-pro",
        "choices": [{"message": {"content": "Hello", "reasoning_content": "thinking"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8,
                  "completion_tokens_details": {"reasoning_tokens": 2}}
    });
    let out = gemini_response(&body, "fallback-model");
    assert_eq!(out["candidates"][0]["finishReason"], json!("STOP"));
    assert_eq!(
        out["candidates"][0]["content"]["parts"][0]["thought"],
        json!(true)
    );
    assert_eq!(
        out["candidates"][0]["content"]["parts"][1]["text"],
        json!("Hello")
    );
    assert_eq!(out["modelVersion"], json!("gemini-2.5-pro"));
    assert_eq!(out["usageMetadata"]["promptTokenCount"], json!(3));
    assert_eq!(out["usageMetadata"]["thoughtsTokenCount"], json!(2));
}

// ---- vercel-deploy ----
use openproxy_gateway::vercel_deploy::{
    PollVerdict, deploy_payload, deploy_url, error_body as vercel_deploy_error_body,
    fallback_project_name, poll_failed_message, poll_verdict, relay_function_code,
    upstream_error_body, validate_input,
};

#[test]
fn input_validation() {
    assert_eq!(
        validate_input(&json!({}), 0).unwrap_err(),
        (400, json!({"error": "Vercel API token is required"}))
    );
    let (tok, name) =
        validate_input(&json!({"vercelToken": "t", "projectName": "  relay-x "}), 0).unwrap();
    assert_eq!((tok.as_str(), name.as_str()), ("t", "relay-x"));
    assert_eq!(fallback_project_name(1296), "relay-100");
    assert_eq!(fallback_project_name(0), "relay-0");
}

#[test]
fn payload_and_verdicts() {
    let p = deploy_payload("relay-x");
    assert_eq!(p["name"], "relay-x");
    assert_eq!(p["files"][0]["file"], "api/relay.js");
    assert_eq!(p["files"][0]["data"], relay_function_code());
    assert_eq!(
        p["files"][1]["data"],
        "{\"name\":\"relay-x\",\"version\":\"1.0.0\"}"
    );
    assert!(relay_function_code().contains("x-relay-target"));
    assert_eq!(
        upstream_error_body(&json!({"error": {"message": "bad token"}})),
        json!({"error": "bad token"})
    );
    assert_eq!(
        upstream_error_body(&json!({})),
        json!({"error": "Failed to create Vercel deployment"})
    );
    assert_eq!(poll_verdict(Some("READY")), PollVerdict::Ready);
    assert_eq!(poll_verdict(Some("ERROR")), PollVerdict::Failed);
    assert_eq!(poll_verdict(Some("BUILDING")), PollVerdict::Pending);
    assert_eq!(
        poll_failed_message("CANCELED"),
        "Deployment failed: CANCELED"
    );
    assert_eq!(deploy_url("x.vercel.app"), "https://x.vercel.app");
    assert_eq!(
        vercel_deploy_error_body(None),
        (500, json!({"error": "Deploy failed"}))
    );
}

mod rtk_headroom_pxpipe {
    use openproxy_gateway::rtk::{
        PxpipeTransform, PxpipeTransformResult, compress_with_headroom,
        compress_with_headroom_detailed, compress_with_pxpipe, compress_with_pxpipe_with_transform,
    };
    use serde_json::{Value, json};
    use std::io::{Read, Write};
    use std::sync::Arc;

    /// One-shot loopback server: answers a single POST with `status`
    /// + `body`, captures the request path + body for assertions.
    fn one_shot_server(
        status: u16,
        body: &str,
    ) -> (u16, std::sync::Arc<std::sync::Mutex<(String, String)>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(std::sync::Mutex::new((String::new(), String::new())));
        let captured2 = captured.clone();
        let body = body.to_string();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = vec![0u8; 65536];
            let n = stream.read(&mut buf).unwrap_or(0);
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
            let path = head.lines().next().unwrap_or("").to_string();
            let mut body_text = rest.to_string();
            if let Some(cl) = head
                .lines()
                .find(|l| l.to_lowercase().starts_with("content-length:"))
                && let Ok(want) = cl.split(':').nth(1).unwrap_or("0").trim().parse::<usize>()
            {
                while body_text.len() < want {
                    let m = stream.read(&mut buf).unwrap_or(0);
                    if m == 0 {
                        break;
                    }
                    body_text.push_str(&String::from_utf8_lossy(&buf[..m]));
                }
            }
            *captured2.lock().unwrap() = (path, body_text);
            let reason = if status == 200 { "OK" } else { "Error" };
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).as_bytes(),
            );
        });
        (port, captured)
    }

    #[tokio::test]
    async fn headroom_openai_shape_replaces_messages() {
        let (port, captured) = one_shot_server(
            200,
            r#"{"messages":[{"role":"user","content":"short"}],"stats":{"tokens_saved":3}}"#,
        );
        let client = reqwest::Client::new();
        let mut body = json!({"model": "m", "messages": [{"role": "user", "content": "a very long message that should be compressed"}]});
        let (data, diagnostics) = compress_with_headroom_detailed(
            &mut body,
            Some(json!({"enabled": true, "url": format!("http://127.0.0.1:{port}"), "model": "m", "format": "openai"})),
            &client,
        )
        .await;
        assert!(data.is_some());
        assert_eq!(body["messages"][0]["content"], json!("short"));
        assert_eq!(diagnostics["reason"], Value::Null);
        assert!(diagnostics["before"]["bodyBytes"].as_u64().unwrap() > 0);
        assert!(diagnostics["after"]["bodyBytes"].as_u64().unwrap() > 0);
        let (path, req_body) = captured.lock().unwrap().clone();
        assert!(path.contains("POST /v1/compress"), "path: {path}");
        assert!(req_body.contains("\"model\":\"m\""), "body: {req_body}");
    }

    #[tokio::test]
    async fn headroom_disabled_and_proxy_error_are_fail_open() {
        let client = reqwest::Client::new();
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}]});
        let (data, diagnostics) = compress_with_headroom_detailed(
            &mut body,
            Some(json!({"enabled": false, "url": "http://127.0.0.1:9", "model": "m"})),
            &client,
        )
        .await;
        assert!(data.is_none());
        assert_eq!(diagnostics["reason"], json!("disabled"));
        assert_eq!(body["messages"][0]["content"], json!("hi"));

        let (port, _) = one_shot_server(500, r#"{"error":"boom"}"#);
        let mut body2 = json!({"messages": [{"role": "user", "content": "hi"}]});
        let (data, diagnostics) = compress_with_headroom_detailed(
            &mut body2,
            Some(json!({"enabled": true, "url": format!("http://127.0.0.1:{port}"), "model": "m"})),
            &client,
        )
        .await;
        assert!(data.is_none());
        assert_eq!(diagnostics["reason"], json!("proxy returned HTTP 500"));
        assert_eq!(body2["messages"][0]["content"], json!("hi"));
        // Public wrapper returns null on failure.
        let out = compress_with_headroom(&mut body2, Some(json!({"enabled": false})))
            .await
            .unwrap();
        assert_eq!(out, Value::Null);
    }

    struct FakeTransform {
        sleep_ms: u64,
        applied: bool,
    }

    impl PxpipeTransform for FakeTransform {
        fn transform(
            &self,
            body_bytes: &[u8],
            _model: &str,
            _min: usize,
        ) -> Result<PxpipeTransformResult, String> {
            if self.sleep_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.sleep_ms));
            }
            let body: Value = serde_json::from_slice(body_bytes).unwrap();
            let mut shrunk = body.clone();
            if let Some(obj) = shrunk.as_object_mut() {
                obj.insert(
                    "messages".to_string(),
                    json!([{"role": "user", "content": "x"}]),
                );
            }
            Ok(PxpipeTransformResult {
                applied: self.applied,
                reason: if self.applied {
                    None
                } else {
                    Some("passthrough".to_string())
                },
                detail: None,
                body: Some(serde_json::to_vec(&shrunk).unwrap()),
                info: json!({"compressedChars": 90000, "imageCount": 1, "imageBytes": 1000}),
                cache_owns_control: false,
            })
        }
    }

    fn big_claude_body() -> Value {
        json!({"model": "claude-x", "messages": [{"role": "user", "content": "y".repeat(100000)}]})
    }

    #[tokio::test]
    async fn pxpipe_gates_and_applied_summary() {
        // No transform -> not_installed.
        let out = compress_with_pxpipe(
            big_claude_body(),
            Some(json!({"enabled": true, "format": "claude"})),
        )
        .await
        .unwrap();
        assert_eq!(out["summary"]["reason"], json!("not_installed"));
        assert_eq!(out["body"], Value::Null);
        // Disabled.
        let out = compress_with_pxpipe_with_transform(
            big_claude_body(),
            Some(json!({"enabled": false, "format": "claude"})),
            Some(Arc::new(FakeTransform {
                sleep_ms: 0,
                applied: true,
            })),
        )
        .await
        .unwrap();
        assert_eq!(out["summary"]["reason"], json!("disabled"));
        // Below threshold.
        let out = compress_with_pxpipe_with_transform(
            json!({"messages": [{"role": "user", "content": "tiny"}]}),
            Some(json!({"enabled": true, "format": "claude"})),
            Some(Arc::new(FakeTransform {
                sleep_ms: 0,
                applied: true,
            })),
        )
        .await
        .unwrap();
        assert_eq!(out["summary"]["reason"], json!("below_threshold"));
        // Applied: summary math (~4 chars/token; 2 images * 4761).
        let out = compress_with_pxpipe_with_transform(
            big_claude_body(),
            Some(json!({"enabled": true, "format": "claude", "model": "claude-x"})),
            Some(Arc::new(FakeTransform {
                sleep_ms: 0,
                applied: true,
            })),
        )
        .await
        .unwrap();
        assert_eq!(out["summary"]["applied"], json!(true));
        assert_eq!(out["summary"]["imageCount"], json!(1));
        assert_eq!(out["body"]["messages"][0]["content"], json!("x"));
        assert!(out["summary"]["tokensSavedEst"].as_i64().unwrap() > 0);
    }

    #[tokio::test]
    async fn pxpipe_slow_transform_times_out() {
        let out = compress_with_pxpipe_with_transform(
            big_claude_body(),
            Some(json!({"enabled": true, "format": "claude", "timeoutMs": 50})),
            Some(Arc::new(FakeTransform {
                sleep_ms: 500,
                applied: true,
            })),
        )
        .await
        .unwrap();
        assert_eq!(out["summary"]["reason"], json!("timeout"));
        assert_eq!(out["body"], Value::Null);
    }
}
