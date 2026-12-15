#![forbid(unsafe_code)]

//! Pure cores ported from
//! `src/app/api/cli-tools/cowork-mcp-tools/route.js`
//! (timeout/header constants, JSON-RPC payloads, probe-result
//! shaping, SSE data-line extraction); the MCP probe itself
//! (fetch IO) stays JS.

use openproxy_core::upstream_body::{MAX_UPSTREAM_BODY_BYTES, read_json_capped, read_text_capped};
use serde_json::{Value, json};

/// `TIMEOUT_MS`.
pub const TIMEOUT_MS: i64 = 8000;
/// `MCP-Protocol-Version`.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Base JSON-RPC headers.
pub fn base_headers() -> Value {
    json!({
        "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream",
        "MCP-Protocol-Version": PROTOCOL_VERSION,
    })
}

/// `initialize` payload.
pub fn initialize_payload() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": PROTOCOL_VERSION, "capabilities": {},
                       "clientInfo": {"name": "9router", "version": "1"}}})
}

/// `notifications/initialized` payload.
pub fn initialized_payload() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})
}

/// `tools/list` payload.
pub fn tools_list_payload() -> Value {
    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
}

/// Auth-required verdict (`route.js:30-32,57-59`): 401/403.
pub fn is_auth_status(status: i64) -> bool {
    status == 401 || status == 403
}

/// Auth-required body.
pub fn auth_body() -> Value {
    json!({"requiresAuth": true, "tools": []})
}

/// Init-failure body.
pub fn init_error_body(status: i64) -> Value {
    json!({"error": format!("init {status}"), "tools": []})
}

/// SSE `data:` line extraction: parsed objects
/// with strict `id === 2` and a truthy `result`; first wins.
/// JS `/^data:\s*/` strips all leading whitespace after `data:`.
pub fn extract_sse_result(text: &str) -> Option<Value> {
    for line in text.split('\n') {
        if !line.starts_with("data:") {
            continue;
        }
        let payload = line.strip_prefix("data:").unwrap_or("");
        let payload = payload.trim_start_matches([' ', '\t', '\r']);
        if let Ok(obj) = serde_json::from_str::<Value>(payload) {
            let strict_two =
                matches!(obj.get("id"), Some(Value::Number(n)) if n.as_f64() == Some(2.0));
            if strict_two
                && obj
                    .get("result")
                    .is_some_and(|r| !r.is_null() && r != &Value::Bool(false))
            {
                return Some(obj);
            }
        }
    }
    None
}

/// Tools mapping: `name` passthrough,
/// `description` defaults to `""`.
pub fn map_tools(parsed: &Value) -> Value {
    let tools = parsed
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array);
    let mapped: Vec<Value> =
        tools
            .map(|ts| {
                ts.iter().map(|t| json!({
        "name": t.get("name").cloned().unwrap_or(Value::Null),
        "description": t.get("description").and_then(Value::as_str).unwrap_or(""),
    })).collect()
            })
            .unwrap_or_default();
    json!({"tools": mapped})
}

/// Route catch body: AbortError → `"timeout"`.
pub fn error_body(name: Option<&str>, message: Option<&str>) -> Value {
    let error = if name == Some("AbortError") {
        "timeout".to_string()
    } else {
        message.unwrap_or("").to_string()
    };
    json!({"error": error, "tools": []})
}

/// `probeMcp(url)`: initialize -> initialized ->
/// tools/list with session-id forwarding, 8s overall timeout.
pub async fn probe_mcp(url: &str) -> Value {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(TIMEOUT_MS as u64))
        .build()
    {
        Ok(c) => c,
        Err(e) => return error_body(None, Some(&e.to_string())),
    };
    let send = |payload: Value, session: Option<String>| {
        let client = client.clone();
        let url = url.to_string();
        async move {
            let mut req = client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", PROTOCOL_VERSION)
                .json(&payload);
            if let Some(s) = session.filter(|s| !s.is_empty()) {
                req = req.header("mcp-session-id", s);
            }
            req.send().await
        }
    };
    let init = match send(initialize_payload(), None).await {
        Ok(r) => r,
        Err(e) => {
            return if e.is_timeout() {
                error_body(Some("AbortError"), None)
            } else {
                error_body(None, Some(&e.to_string()))
            };
        }
    };
    let status = init.status().as_u16() as i64;
    if is_auth_status(status) {
        return auth_body();
    }
    if !init.status().is_success() {
        return init_error_body(status);
    }
    let session = init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let _ = read_text_capped(init, MAX_UPSTREAM_BODY_BYTES).await;
    let _ = send(initialized_payload(), session.clone()).await;
    let list = match send(tools_list_payload(), session).await {
        Ok(r) => r,
        Err(e) => {
            return if e.is_timeout() {
                error_body(Some("AbortError"), None)
            } else {
                error_body(None, Some(&e.to_string()))
            };
        }
    };
    let status = list.status().as_u16() as i64;
    if is_auth_status(status) {
        return auth_body();
    }
    let is_sse = list
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream"));
    let parsed: Option<Value> = if is_sse {
        let text = read_text_capped(list, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        extract_sse_result(&text)
    } else {
        read_json_capped::<Value>(list, MAX_UPSTREAM_BODY_BYTES)
            .await
            .ok()
    };
    match parsed {
        Some(p) => map_tools(&p),
        None => json!({"tools": []}),
    }
}

/// SSRF guard seam: remote callers need a public URL. `request`
/// may carry `isLocal: true` (server computed `isLocalRequest`);
/// otherwise private/loopback/link-local hosts are rejected with
/// the oracle 400. Full DNS-rebinding checks stay server-side.
fn url_allowed(url: &str, is_local: bool) -> bool {
    if is_local {
        return true;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d != "localhost" && !d.ends_with(".local") && !d.ends_with(".internal")
        }
        Some(url::Host::Ipv4(ip)) => {
            !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified())
        }
        Some(url::Host::Ipv6(ip)) => !(ip.is_loopback() || ip.is_unspecified()),
        None => false,
    }
}

/// POST handler: `{url}` required (400),
/// SSRF guard for non-local, else probe result. Returns
/// `{status, body}`.
pub async fn post(request: Value) -> Result<Value, String> {
    let body = request
        .get("body")
        .cloned()
        .unwrap_or_else(|| request.clone());
    let url = body.get("url").and_then(Value::as_str).unwrap_or_default();
    if url.is_empty() {
        return Ok(json!({"status": 400, "body": {"error": "url required"}}));
    }
    let is_local = request.get("isLocal") == Some(&Value::Bool(true))
        || body.get("isLocal") == Some(&Value::Bool(true));
    if !url_allowed(url, is_local) {
        return Ok(json!({"status": 400, "body": {"error": "URL not allowed"}}));
    }
    Ok(json!({"status": 200, "body": probe_mcp(url).await}))
}
