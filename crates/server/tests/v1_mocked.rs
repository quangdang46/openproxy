//! Mocked-upstream integration tests for the v1 gateway.
//!
//! A hand-rolled `TcpListener` mock upstream (no external network,
//! no real provider keys) stands in for an OpenAI-compatible
//! provider. The server is pointed at it through test connections
//! stored in a temp `SqliteStore`:
//!
//! * `openai-compatible-mock` — `providerSpecificData.apiType =
//!   "chat"`, base URL `http://127.0.0.1:<port>/v1` (chat completions).
//! * `openai-compatible-mock-resp` — `apiType = "responses"`, same
//!   base URL (Responses API).
//!
//! These tests exercise the already-registered routes
//! (`POST /v1/chat/completions`, `POST /v1/responses`,
//! `GET /v1/models`) end-to-end through the real router, plus the
//! gateway/http-api cores (`/v1/messages` translation,
//! `/v1/search` dedicated providers, `/v1/systemone`,
//! `/v1beta/models/...` Gemini native) against the same mock.
//!
//! The new `v1_extra_routes` handlers (`POST /v1/search`,
//! `POST /v1/web/fetch`, `POST /v1/messages`,
//! `POST /v1/responses/compact`) are NOT registered in `lib.rs`
//! yet — the coordinator merges their route lines (see
//! `~/workspace/openproxy-work/A-routes.txt`) — so they are covered
//! here only at the core level, not over HTTP.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tower::ServiceExt;

// ---------------------------------------------------------------------------
// Mock upstream (hand-rolled HTTP/1.1 over TcpListener; no external net)
// ---------------------------------------------------------------------------

struct MockUpstream {
    port: u16,
    /// Last request body received per path (for assertions).
    last_bodies: Arc<Mutex<Vec<(String, String)>>>,
}

async fn spawn_mock() -> MockUpstream {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let last_bodies: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies = last_bodies.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let bodies = bodies.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                // Read until the header block + Content-Length body are in.
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let body = loop {
                    let Ok(n) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw);
                    if let Some(hend) = text.find("\r\n\r\n") {
                        let content_len = text[..hend]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= hend + 4 + content_len {
                            break text[hend + 4..hend + 4 + content_len].to_string();
                        }
                    }
                };
                let text = String::from_utf8_lossy(&raw);
                let mut lines = text.lines();
                let request_line = lines.next().unwrap_or("");
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("").to_string();
                bodies
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), body.clone()));
                let (status, content_type, payload) = mock_response(method, &path, &body);
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            });
        }
    });
    MockUpstream { port, last_bodies }
}

/// Canned upstream replies by method + path. Chat completions echo the
/// requested (bare) model back so tests can assert model rewriting.
fn mock_response(method: &str, path: &str, body: &str) -> (u16, &'static str, String) {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let model = parsed
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("mock-model")
        .to_string();
    let is_stream = parsed
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if path == "/v1/chat/completions" && is_stream {
        let sse = "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello from mock\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2,\"total_tokens\":3}}\n\ndata: [DONE]\n\n";
        return (200, "text/event-stream", sse.to_string());
    }
    if path == "/v1/chat/completions" {
        return (
            200,
            "application/json",
            json!({
                "id": "chatcmpl-mock",
                "object": "chat.completion",
                "created": 1700000000,
                "model": model,
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "Hello from mock"},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3},
            })
            .to_string(),
        );
    }
    if path == "/v1/responses" {
        return (
            200,
            "application/json",
            json!({
                "id": "resp-mock",
                "object": "response",
                "created_at": 1700000000,
                "model": model,
                "status": "completed",
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Hello from mock"}],
                }],
                "usage": {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3},
            })
            .to_string(),
        );
    }
    if method == "GET" && path.starts_with("/search") {
        // searxng: GET /search?q=...&format=json
        return (
            200,
            "application/json",
            json!({"results": [
                {"title": "SearXNG result", "url": "https://example.com/s", "content": "searxng snippet"},
            ]})
            .to_string(),
        );
    }
    if method == "POST" && path == "/search" {
        // tavily: POST /search (base-URL override points the core here)
        return (
            200,
            "application/json",
            json!({"results": [
                {"title": "Tavily result", "url": "https://example.com/t", "content": "tavily snippet", "score": 0.9, "published_date": "2026-01-02", "raw_content": "full text"},
            ]})
            .to_string(),
        );
    }
    if path.starts_with("/v1beta/") {
        // Gemini native generateContent.
        return (
            200,
            "application/json",
            json!({
                "candidates": [{
                    "content": {"role": "model", "parts": [{"text": "Gemini says hi"}]},
                    "finishReason": "STOP",
                    "index": 0,
                }],
                "modelVersion": "gemini-2.0-flash",
                "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 2, "totalTokenCount": 3},
            })
            .to_string(),
        );
    }
    if path == "/v1/systemone" {
        return (
            200,
            "application/json",
            json!({"ok": true, "answer": "mock-ok"}).to_string(),
        );
    }
    (
        404,
        "application/json",
        json!({"error": format!("mock: no route for {path}")}).to_string(),
    )
}

// ---------------------------------------------------------------------------
// App + store setup (mirrors smoke.rs open_app)
// ---------------------------------------------------------------------------

async fn open_app_with_mock(port: u16) -> axum::Router {
    let td = std::env::temp_dir().join(format!("op-v1mock-{}-{}", std::process::id(), port));
    let _ = std::fs::remove_dir_all(&td);
    std::fs::create_dir_all(&td).unwrap();
    let db = td.join("t.db");
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open(&db).unwrap());
    for (provider, api_type) in [
        ("openai-compatible-mock", "chat"),
        ("openai-compatible-mock-resp", "responses"),
    ] {
        store
            .create_provider_connection(&json!({
                "provider": provider,
                "authType": "apikey",
                "name": format!("mock-conn-{api_type}"),
                "apiKey": "test-key",
                "isActive": true,
                "providerSpecificData": {
                    "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                    "apiType": api_type,
                },
            }))
            .unwrap();
    }
    let app = openproxy_server::build_router_with_state_and_dir(None, Some(store), Some(td));
    // Flip requireLogin/requireApiKey=false (same dance as smoke.rs
    // open_app; both default true, inference tests send no key).
    let (status, _) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"requireLogin":false,"requireApiKey":false}"#),
    )
    .await;
    if status == axum::http::StatusCode::UNAUTHORIZED {
        let token = openproxy_core::lib_auth::create_dashboard_auth_token(None)
            .await
            .unwrap();
        let token_str = token.as_str().unwrap().to_string();
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("PATCH")
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .header("cookie", format!("auth_token={token_str}"))
                    .body(axum::body::Body::from(
                        r#"{"requireLogin":false,"requireApiKey":false}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    } else {
        assert_eq!(status, axum::http::StatusCode::OK);
    }
    app
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (axum::http::StatusCode, String) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            axum::body::Body::from(b.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------------------
// reqwest test transport (mirrors server v1_extra_routes::ReqwestTransport)
// ---------------------------------------------------------------------------

struct TestTransport {
    client: reqwest::Client,
}

impl TestTransport {
    fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap(),
        }
    }

    async fn post_json_inner(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<(u16, String), String> {
        let mut req = self.client.post(url).json(body);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| e.to_string())?;
        Ok((status, text))
    }

    async fn get_inner(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<(u16, String), String> {
        let mut req = self.client.get(url);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| e.to_string())?;
        Ok((status, text))
    }
}

impl openproxy_http_api::v1::UpstreamTransport for TestTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<openproxy_http_api::v1::UpstreamResponse, String> {
        let (status, text) = self.post_json_inner(url, headers, body).await?;
        Ok(openproxy_http_api::v1::UpstreamResponse {
            status,
            headers: vec![],
            body: text,
        })
    }

    async fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<openproxy_http_api::v1::UpstreamResponse, String> {
        let (status, text) = self.get_inner(url, headers).await?;
        Ok(openproxy_http_api::v1::UpstreamResponse {
            status,
            headers: vec![],
            body: text,
        })
    }
}

impl openproxy_gateway::v1_messages::UpstreamTransport for TestTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<openproxy_gateway::v1_messages::UpstreamResponse, String> {
        let (status, text) = self.post_json_inner(url, headers, body).await?;
        Ok(openproxy_gateway::v1_messages::UpstreamResponse { status, body: text })
    }
}

// ---------------------------------------------------------------------------
// Tests: registered routes over HTTP against the mock upstream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn v1_chat_mocked_upstream_non_streaming() {
    let mock = spawn_mock().await;
    let app = open_app_with_mock(mock.port).await;
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(r#"{"model":"openai-compatible-mock/gpt-4o-mini","messages":[{"role":"user","content":"hi"}]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["object"], "chat.completion");
    // The upstream received the BARE model (provider prefix stripped).
    assert_eq!(body["model"], "gpt-4o-mini");
    assert_eq!(body["choices"][0]["message"]["content"], "Hello from mock");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    assert_eq!(body["usage"]["total_tokens"], 3);
}

#[tokio::test]
async fn v1_chat_mocked_upstream_streaming() {
    let mock = spawn_mock().await;
    let app = open_app_with_mock(mock.port).await;
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(r#"{"model":"openai-compatible-mock/gpt-4o-mini","messages":[{"role":"user","content":"hi"}],"stream":true}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(
        text.contains("data: {\"id\":\"chatcmpl-mock\""),
        "body: {text}"
    );
    assert!(text.contains("Hello from mock"), "body: {text}");
    assert!(text.contains("data: [DONE]"), "body: {text}");
}

#[tokio::test]
async fn v1_responses_mocked_upstream() {
    let mock = spawn_mock().await;
    let app = open_app_with_mock(mock.port).await;
    let (status, text) = call(
        &app,
        "POST",
        "/v1/responses",
        Some(r#"{"model":"openai-compatible-mock-resp/gpt-4o","input":"hi"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["id"], "resp-mock");
    assert_eq!(body["object"], "response");
    assert_eq!(body["model"], "gpt-4o");
    assert_eq!(body["status"], "completed");
}

#[tokio::test]
async fn v1_models_lists_catalog() {
    let mock = spawn_mock().await;
    let app = open_app_with_mock(mock.port).await;
    let (status, text) = call(&app, "GET", "/v1/models", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["object"], "list");
    let data = body["data"].as_array().unwrap();
    assert!(!data.is_empty(), "catalog is empty");
    assert!(
        data.iter().any(|m| m["id"] == "openai/gpt-4o"),
        "catalog lacks openai/gpt-4o"
    );
}

// ---------------------------------------------------------------------------
// Tests: gateway / http-api cores against the same mock upstream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn v1_messages_claude_roundtrip_via_gateway_core() {
    let mock = spawn_mock().await;
    let transport = TestTransport::new();
    let config = openproxy_gateway::v1_messages::UpstreamConfig {
        base_url: format!("http://127.0.0.1:{}/v1", mock.port),
        api_key: "test-key".to_string(),
    };
    let out = openproxy_gateway::v1_messages::post_with_upstream(
        json!({
            "model": "openai-compatible-mock/claude-sonnet-4-20250514",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
        }),
        &config,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], 200);
    // Claude-shaped response: content blocks + stop_reason, no choices.
    assert!(
        out["body"].get("choices").is_none(),
        "body: {}",
        out["body"]
    );
    assert_eq!(out["body"]["content"][0]["type"], "text");
    assert_eq!(out["body"]["content"][0]["text"], "Hello from mock");
    assert_eq!(out["body"]["stop_reason"], "end_turn");
    // The upstream received an OpenAI-shaped body with the bare model.
    let seen = mock.last_bodies.lock().unwrap();
    let (_, last) = seen.last().unwrap();
    let sent: Value = serde_json::from_str(last).unwrap();
    assert_eq!(sent["model"], "claude-sonnet-4-20250514");
    assert!(sent["messages"].is_array());
}

#[tokio::test]
async fn v1_search_tavily_via_httpapi_core() {
    let mock = spawn_mock().await;
    let transport = TestTransport::new();
    let resolved = openproxy_http_api::search::SearchUpstream {
        provider_id: "tavily".to_string(),
        base_url: Some(format!("http://127.0.0.1:{}/search", mock.port)),
        api_key: Some("tok".to_string()),
        provider_specific_data: None,
    };
    let out = openproxy_http_api::search::post_with_upstream(
        json!({"provider": "tavily", "query": "rust docs"}),
        &resolved,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], 200);
    assert_eq!(out["body"]["provider"], "tavily");
    assert_eq!(out["body"]["results"][0]["title"], "Tavily result");
    assert_eq!(out["body"]["results"][0]["url"], "https://example.com/t");
}

#[tokio::test]
async fn v1_search_searxng_via_httpapi_core() {
    let mock = spawn_mock().await;
    let transport = TestTransport::new();
    let resolved = openproxy_http_api::search::SearchUpstream {
        provider_id: "searxng".to_string(),
        base_url: Some(format!("http://127.0.0.1:{}", mock.port)),
        api_key: None,
        provider_specific_data: None,
    };
    let out = openproxy_http_api::search::post_with_upstream(
        json!({"provider": "searxng", "query": "hello"}),
        &resolved,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], 200);
    assert_eq!(out["body"]["provider"], "searxng");
    assert_eq!(out["body"]["results"][0]["title"], "SearXNG result");
}

#[tokio::test]
async fn v1_systemone_via_gateway_core() {
    let mock = spawn_mock().await;
    let transport = TestTransport::new();
    let config = openproxy_gateway::v1_messages::UpstreamConfig {
        base_url: format!("http://127.0.0.1:{}/v1/systemone", mock.port),
        api_key: "test-key".to_string(),
    };
    let out = openproxy_gateway::v1_systemone::post_with_upstream(
        json!({"model": "openrouter/m", "state": {}, "questions": {"q": "x"}}),
        &config,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], 200);
    assert_eq!(out["body"], "{\"ok\":true,\"answer\":\"mock-ok\"}");
}

#[tokio::test]
async fn v1beta_gemini_native_via_gateway_core() {
    let mock = spawn_mock().await;
    let transport = TestTransport::new();
    let config = openproxy_gateway::v1_messages::UpstreamConfig {
        base_url: format!("http://127.0.0.1:{}/v1beta/models", mock.port),
        api_key: "test-key".to_string(),
    };
    // OpenAI-shaped body → translated to Gemini, posted, Gemini JSON back.
    let out = openproxy_gateway::v1beta_models_path::post_with_upstream(
        json!({
            "model": "gemini-2.0-flash",
            "messages": [{"role": "user", "content": "hi"}],
        }),
        &["gemini-2.0-flash:generateContent".to_string()],
        &config,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], 200);
    assert_eq!(
        out["body"]["candidates"][0]["content"]["parts"][0]["text"],
        "Gemini says hi"
    );
    assert_eq!(out["body"]["candidates"][0]["finishReason"], "STOP");
    // The upstream received a Gemini-native body (contents, not messages).
    let seen = mock.last_bodies.lock().unwrap();
    let (_, last) = seen.last().unwrap();
    let sent: Value = serde_json::from_str(last).unwrap();
    assert!(sent.get("contents").is_some(), "sent: {sent}");
    assert!(sent.get("messages").is_none(), "sent: {sent}");
}
