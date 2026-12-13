use openproxy_mcp::cowork_registry::{is_direct_connect, is_direct_connect_value};
use openproxy_mcp::cowork_tools::{
    PROTOCOL_VERSION, auth_body, base_headers, error_body as tools_error_body, extract_sse_result,
    init_error_body, initialize_payload, initialized_payload, is_auth_status, map_tools,
    post as tools_post, tools_list_payload,
};
use openproxy_mcp::plugin_message::{
    error_body as plugin_error_body, post as plugin_post, unknown_plugin_body,
};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

fn poll_ready<F: Future>(fut: F) -> F::Output {
    let mut fut = Box::pin(fut) as Pin<Box<F>>;
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("not-wired stub must resolve immediately"),
    }
}

// ---- cowork_tools::extract_sse_result: malformed JSON-RPC payloads ----

#[test]
fn extract_sse_result_rejects_malformed_payloads() {
    let cases = [
        "",
        "no data lines\n",
        "data:\n",
        "data: null\n",
        "data: \"tools/list\"\n",
        "data: 42\n",
        "data: true\n",
        "data: [1,2]\n",
        "data: {not json}\n",
        "data : {\"id\":2,\"result\":{}}\n",
    ];
    for case in cases {
        assert_eq!(extract_sse_result(case), None, "case: {case:?}");
    }
}

#[test]
fn extract_sse_result_rejects_wrong_id_and_falsy_result() {
    let cases = [
        "data: {\"id\":2}\n",
        "data: {\"id\":2,\"result\":null}\n",
        "data: {\"id\":2,\"result\":false}\n",
        "data: {\"id\":3,\"result\":{}}\n",
        "data: {\"id\":\"2\",\"result\":{}}\n",
        "data: {\"id\":2.5,\"result\":{}}\n",
        "data: {\"result\":{}}\n",
        // JSON-RPC error reply: no result at all.
        "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32600,\"message\":\"Invalid Request\"}}\n",
        // Request-shaped object (method, no result/params).
        "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
    ];
    for case in cases {
        assert_eq!(extract_sse_result(case), None, "case: {case:?}");
    }
}

#[test]
fn extract_sse_result_valid_first_wins_and_skips_malformed() {
    let sse = "data: garbage\ndata: {\"id\":1,\"result\":{}}\ndata: {\"id\":2,\"result\":{\"n\":1}}\ndata: {\"id\":2,\"result\":{\"n\":2}}\n";
    assert_eq!(
        extract_sse_result(sse),
        Some(json!({"id":2,"result":{"n":1}}))
    );
    assert_eq!(
        extract_sse_result("data:\t{\"id\":2,\"result\":{}}\n"),
        Some(json!({"id":2,"result":{}}))
    );
    // Code truthiness is only `!null && != false`: 0 and "" still match.
    assert_eq!(
        extract_sse_result("data: {\"id\":2,\"result\":0}\n"),
        Some(json!({"id":2,"result":0}))
    );
    assert_eq!(
        extract_sse_result("data: {\"id\":2.0,\"result\":\"\"}\n"),
        Some(json!({"id":2.0,"result":""}))
    );
}

// ---- cowork_tools::map_tools ----

#[test]
fn map_tools_malformed_inputs_yield_empty_tools() {
    let cases = [
        Value::Null,
        json!("tools/list"),
        json!(42),
        json!(true),
        json!([]),
        json!({}),
        json!({"result": null}),
        json!({"result": "tools/list"}),
        json!({"result": {}}),
        json!({"result": {"tools": null}}),
        json!({"result": {"tools": "t"}}),
        json!({"result": {"tools": {"name": "t"}}}),
        // JSON-RPC error object (unknown method): no result.tools.
        json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32601, "message": "Method not found"}}),
    ];
    for case in cases {
        assert_eq!(map_tools(&case), json!({"tools": []}), "case: {case}");
    }
}

#[test]
fn map_tools_unknown_and_malformed_tool_entries_passthrough() {
    // No registry filtering: unknown names pass through, extra keys dropped.
    assert_eq!(
        map_tools(&json!({"result": {"tools": [
            {"name": "definitely-not-a-real-tool", "description": "mystery", "extra": "dropped"},
            {"name": "", "description": ""},
        ]}})),
        json!({"tools": [
            {"name": "definitely-not-a-real-tool", "description": "mystery"},
            {"name": "", "description": ""},
        ]})
    );
    // Non-object entries, missing/wrong-typed fields.
    assert_eq!(
        map_tools(&json!({"result": {"tools": [
            null, "x", 42, true, [],
            {"description": "no name"},
            {"name": 42, "description": 7},
            {"name": null, "description": null},
            {"name": "ok", "description": false},
        ]}})),
        json!({"tools": [
            {"name": null, "description": ""},
            {"name": null, "description": ""},
            {"name": null, "description": ""},
            {"name": null, "description": ""},
            {"name": null, "description": ""},
            {"name": null, "description": "no name"},
            {"name": 42, "description": ""},
            {"name": null, "description": ""},
            {"name": "ok", "description": ""},
        ]})
    );
}

// ---- cowork_tools: payload shapes + verdict/body boundaries ----

#[test]
fn payload_shapes_pin_missing_params_and_ids() {
    let list = tools_list_payload();
    assert_eq!(
        list,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    );
    assert_eq!(list.get("params"), None);

    let initialized = initialized_payload();
    assert_eq!(
        initialized,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})
    );
    assert_eq!(initialized.get("id"), None);

    let init = initialize_payload();
    assert_eq!(init["id"], 1);
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(init["params"]["capabilities"], json!({}));
    assert_eq!(
        init["params"]["clientInfo"],
        json!({"name": "9router", "version": "1"})
    );

    assert_eq!(
        base_headers(),
        json!({
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": PROTOCOL_VERSION,
        })
    );
}

#[test]
fn auth_and_error_bodies_pin_boundaries_and_nones() {
    assert!(is_auth_status(401) && is_auth_status(403));
    for status in [200, 400, 402, 404, 500, 0, -1] {
        assert!(!is_auth_status(status), "status: {status}");
    }
    assert_eq!(auth_body(), json!({"requiresAuth": true, "tools": []}));
    assert_eq!(
        init_error_body(401),
        json!({"error": "init 401", "tools": []})
    );
    assert_eq!(init_error_body(0), json!({"error": "init 0", "tools": []}));
    assert_eq!(
        init_error_body(-1),
        json!({"error": "init -1", "tools": []})
    );

    assert_eq!(
        tools_error_body(None, None),
        json!({"error": "", "tools": []})
    );
    assert_eq!(
        tools_error_body(None, Some("boom")),
        json!({"error": "boom", "tools": []})
    );
    assert_eq!(
        tools_error_body(Some("AbortError"), None),
        json!({"error": "timeout", "tools": []})
    );
    assert_eq!(
        tools_error_body(Some("AbortError"), Some("boom")),
        json!({"error": "timeout", "tools": []})
    );
    // Name match is case-sensitive.
    assert_eq!(
        tools_error_body(Some("aborterror"), Some("m")),
        json!({"error": "m", "tools": []})
    );
    assert_eq!(
        tools_error_body(Some(""), Some("")),
        json!({"error": "", "tools": []})
    );
}

#[test]
fn cowork_post_validates_url() {
    // Missing url -> oracle 400; private URL non-local -> SSRF 400.
    // (Live probe is covered by server cowork route tests / mocked
    // local MCP in unit tests, not here.)
    for payload in [Value::Null, json!("tools/list"), json!({})] {
        assert_eq!(
            poll_ready(tools_post(payload)),
            Ok(json!({"status": 400, "body": {"error": "url required"}}))
        );
    }
    assert_eq!(
        poll_ready(tools_post(json!({"url": "http://127.0.0.1:9/mcp"}))),
        Ok(json!({"status": 400, "body": {"error": "URL not allowed"}}))
    );
}

// ---- plugin_message ----

#[test]
fn plugin_message_unknown_and_error_bodies_pin_empty_cases() {
    assert_eq!(
        unknown_plugin_body(""),
        (404, json!({"error": "Unknown plugin: "}))
    );
    assert_eq!(
        unknown_plugin_body("no-such-plugin: v2"),
        (404, json!({"error": "Unknown plugin: no-such-plugin: v2"}))
    );
    assert_eq!(plugin_error_body(None), (500, json!({"error": ""})));
    assert_eq!(plugin_error_body(Some("")), (500, json!({"error": ""})));
    assert_eq!(
        plugin_error_body(Some("boom")),
        (500, json!({"error": "boom"}))
    );
}

#[test]
fn plugin_native_no_npx_no_browser_is_honest_error() {
    // browsermcp is native now (no Node/npx child). Without a
    // browser backend, initialize answers and tools/call fails with
    // an explicit Chrome/Chromium requirement, never a fake success.
    let init = poll_ready(plugin_post(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!("browsermcp"),
    ))
    .unwrap();
    assert_eq!(init["status"], 202);
    assert_eq!(init["body"]["result"]["serverInfo"]["name"], "browsermcp");

    let call = poll_ready(plugin_post(
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": "browser_snapshot", "arguments": {}}}),
        json!("browsermcp"),
    ))
    .unwrap();
    assert_eq!(call["status"], 202);
    assert_eq!(call["body"]["result"]["isError"], true);
    let text = call["body"]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("Chrome/Chromium"), "text: {text}");
    assert!(!text.contains("npx"), "must not demand Node: {text}");
}

#[test]
fn plugin_post_unknown_plugin_404() {
    for (request, arg1) in [
        (Value::Null, Value::Null),
        (json!("ping"), json!(42)),
        (json!({"jsonrpc": "2.0", "method": "tools/list"}), json!({})),
        (json!({}), json!("nope")),
    ] {
        let out = poll_ready(plugin_post(request, arg1)).unwrap();
        assert_eq!(out["status"], 404);
        assert!(
            out["body"]["error"]
                .as_str()
                .unwrap()
                .starts_with("Unknown plugin:")
        );
    }
}

// ---- cowork_registry ----

#[test]
fn is_direct_connect_rejects_non_string_and_malformed_urls() {
    for value in [
        Value::Null,
        json!(42),
        json!(true),
        json!([]),
        json!({}),
        json!(""),
    ] {
        assert!(!is_direct_connect(&value), "value: {value}");
        assert!(!is_direct_connect_value(value.clone()), "value: {value}");
    }
    for url in [
        "example.com/mcp",
        " https://example.com/mcp",
        "http://example.com/mcp",
        "https://example.com/{tenant}",
        "https://example.com/<id>",
        "https://mcp.claude.com/mcp",
        "https://MCP.CLAUDE.COM/mcp",
        "https://api.anthropic.com/mcp/v1",
    ] {
        assert!(!is_direct_connect(&json!(url)), "url: {url}");
    }
}

#[test]
fn is_direct_connect_valid_smoke() {
    assert!(is_direct_connect(&json!("https://example.com/mcp")));
    assert!(is_direct_connect_value(json!("https://example.com/mcp")));
    assert!(is_direct_connect(&json!("HTTPS://EXAMPLE.COM/mcp")));
    // Anthropic-host filter only matches the /mcp path prefix.
    assert!(is_direct_connect(&json!(
        "https://api.anthropic.com/v1/messages"
    )));
}
