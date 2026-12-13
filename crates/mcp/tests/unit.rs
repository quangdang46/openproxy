// Adapted from rust/*/tests/unit.rs (one module per former micro-crate).

mod cowork_registry {
    // Expectations derived from the JS original
    // (`js/9router/src/app/api/cli-tools/cowork-mcp-registry/route.js:16`):
    // reject non-string/empty, claude-mediated (`mcp.claude.com`),
    // Anthropic-hosted (`api.anthropic.com/mcp`) and template-marked
    // (`<`/`{`) URLs; accept only plain `https://` URLs.

    use openproxy_mcp::cowork_registry::is_direct_connect;
    use serde_json::json;

    #[test]
    fn accepts_plain_https_and_rejects_others() {
        assert!(is_direct_connect(&json!("https://example.com/mcp")));
        assert!(!is_direct_connect(&json!("http://example.com/mcp")));
        assert!(!is_direct_connect(&json!("https://mcp.claude.com/mcp")));
        assert!(!is_direct_connect(&json!(
            "https://api.anthropic.com/mcp/v1"
        )));
        assert!(!is_direct_connect(&json!("https://example.com/{tenant}")));
        assert!(!is_direct_connect(&json!("https://example.com/<id>")));
        assert!(!is_direct_connect(&json!("")));
        assert!(!is_direct_connect(&json!(null)));
        assert!(!is_direct_connect(&json!(42)));
    }
}

mod cowork_tools {
    use openproxy_mcp::cowork_tools::{
        PROTOCOL_VERSION, TIMEOUT_MS, auth_body, base_headers, error_body, extract_sse_result,
        init_error_body, initialize_payload, initialized_payload, is_auth_status, map_tools,
        tools_list_payload,
    };
    use serde_json::json;

    #[test]
    fn payloads() {
        assert_eq!(TIMEOUT_MS, 8000);
        assert_eq!(PROTOCOL_VERSION, "2025-06-18");
        assert_eq!(base_headers()["MCP-Protocol-Version"], "2025-06-18");
        assert_eq!(
            initialize_payload()["params"]["clientInfo"]["name"],
            "9router"
        );
        assert_eq!(initialized_payload()["method"], "notifications/initialized");
        assert_eq!(
            tools_list_payload(),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        );
    }

    #[test]
    fn verdicts_and_extraction() {
        assert!(is_auth_status(401) && is_auth_status(403) && !is_auth_status(200));
        assert_eq!(auth_body(), json!({"requiresAuth": true, "tools": []}));
        assert_eq!(
            init_error_body(500),
            json!({"error": "init 500", "tools": []})
        );
        let sse = "event: message\ndata: {\"id\":1,\"result\":{}}\ndata: {\"id\":2,\"result\":{\"tools\":[{\"name\":\"t\",\"description\":\"d\"}]}}\n\n";
        assert!(extract_sse_result(sse).is_some());
        assert!(extract_sse_result("data: {\"id\":\"2\",\"result\":{}}\n").is_none());
        assert_eq!(
            map_tools(
                &json!({"result": {"tools": [{"name": "t"}, {"name": "u", "description": "dd"}]}})
            ),
            json!({"tools": [{"name": "t", "description": ""}, {"name": "u", "description": "dd"}]})
        );
        assert_eq!(
            error_body(Some("AbortError"), Some("x")),
            json!({"error": "timeout", "tools": []})
        );
        assert_eq!(
            error_body(Some("TypeError"), Some("bad")),
            json!({"error": "bad", "tools": []})
        );
    }
}

mod plugin_message {
    use openproxy_mcp::plugin_message::{error_body, unknown_plugin_body};
    use serde_json::json;

    #[test]
    fn bodies() {
        assert_eq!(
            unknown_plugin_body("foo"),
            (404, json!({"error": "Unknown plugin: foo"}))
        );
        assert_eq!(error_body(Some("boom")), (500, json!({"error": "boom"})));
        assert_eq!(error_body(None), (500, json!({"error": ""})));
    }
}
