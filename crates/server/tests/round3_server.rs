//! Round-3 coordinator-merge tests (subagent F): E2E bugs 1-4
//! (static Astro `.html` routes, provider-node prefix models,
//! /v1/models combos+node models, x-9r-via-proxy guard), B3
//! deployment providers in the chat pipeline, A3 provider
//! test-button web-identity probe. Mocked/local only: hand-rolled
//! loopback upstream, fixture dist dir, no credentials.

use std::sync::{Arc, Mutex};

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------- mock
struct Mock {
    base: String,
    hits: Arc<Mutex<Vec<(String, String, String)>>>, // method+path, headers, body
}

async fn spawn_mock() -> Mock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let sink = sink.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, body) = loop {
                    let Ok(n) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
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
                            break (
                                text[..hend].to_string(),
                                text[hend + 4..hend + 4 + content_len].to_string(),
                            );
                        }
                    }
                };
                let request_line = head.lines().next().unwrap_or("").to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                sink.lock()
                    .unwrap()
                    .push((format!("{method} {path}"), head.clone(), body.clone()));
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let (status, content_type, payload) = if path.ends_with("/v1/models")
                    || path.ends_with("/models")
                {
                    (
                        200,
                        "application/json",
                        json!({"object": "list", "data": [{"id": "mock-model", "object": "model"}]})
                            .to_string(),
                    )
                } else if path.ends_with("/chat/completions") {
                    if parsed.get("stream").and_then(Value::as_bool) == Some(true) {
                        (
                            200,
                            "text/event-stream",
                            "data: {\"id\":\"chatcmpl-mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello from mock\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n".to_string(),
                        )
                    } else {
                        (
                            200,
                            "application/json",
                            json!({
                                "id": "chatcmpl-mock", "object": "chat.completion",
                                "model": parsed.get("model").cloned().unwrap_or(json!("mock-model")),
                                "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hello from mock"}, "finish_reason": "stop"}],
                                "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8},
                            })
                            .to_string(),
                        )
                    }
                } else if path.contains("/chatbot") {
                    (
                        200,
                        "application/json",
                        json!({"response": "Hello from nlpcloud"}).to_string(),
                    )
                } else if path.ends_with("/enally") {
                    (
                        200,
                        "application/json",
                        json!({"response": "Hello from enally"}).to_string(),
                    )
                } else if path.ends_with("/api/auth/session") {
                    (
                        200,
                        "application/json",
                        r#"{"status":"authenticated","session":{"email":"fixture@example.com"}}"#
                            .to_string(),
                    )
                } else {
                    (
                        404,
                        "application/json",
                        json!({"error": "mock: no route"}).to_string(),
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            });
        }
    });
    Mock {
        base: format!("http://127.0.0.1:{port}"),
        hits,
    }
}

// ---------------------------------------------------------------- helpers
fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "op-round3-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture_dist() -> std::path::PathBuf {
    let dist = temp_dir("dist");
    let write = |rel: &str, body: &str| {
        let path = dist.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write("index.html", "<html>HOME</html>");
    write("login.html", "<html>LOGIN <input type=\"password\"></html>");
    write("dashboard.html", "<html>DASHBOARD</html>");
    write("dashboard/combos.html", "<html>COMBOS</html>");
    write("dashboard/providers.html", "<html>PROVIDERS</html>");
    write("dashboard/providers/_dynamic.html", "<html>DYNAMIC</html>");
    write("_astro/app.js", "console.log('app')");
    dist
}

fn test_store() -> Arc<openproxy_db::sqlite_store::SqliteStore> {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false, "requireApiKey": false}))
        .unwrap();
    store
}

async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(axum::body::Body::from(
            body.map(|b| b.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn seed_node_and_combo(store: &openproxy_db::sqlite_store::SqliteStore, mock_base: &str) -> String {
    let node_id = "openai-compatible-chat-round3".to_string();
    store
        .create_provider_node(&json!({
            "id": node_id, "type": "openai-compatible", "name": "E2E Mock",
            "prefix": "mock", "apiType": "chat",
            "baseUrl": format!("{mock_base}/v1"),
        }))
        .unwrap();
    store
        .create_provider_connection(&json!({
            "provider": node_id, "authType": "apikey", "name": "E2E Mock Key",
            "apiKey": "mock-upstream-key", "isActive": true,
            "providerSpecificData": {
                "prefix": "mock", "apiType": "chat",
                "baseUrl": format!("{mock_base}/v1"),
            },
        }))
        .unwrap();
    store
        .create_combo(
            "combo-round3",
            "e2e-combo",
            None,
            &json!(["mock/mock-model"]),
            "2026-12-12T00:00:00.000Z",
        )
        .unwrap();
    node_id
}

// ---------------------------------------------------------------- bug 1
#[tokio::test]
async fn static_extensionless_routes_serve_astro_html() {
    let dist = fixture_dist();
    let app = openproxy_server::build_router_with_state(Some(dist), Some(test_store()));
    for (path, marker) in [
        ("/", "HOME"),
        ("/login", "LOGIN"),
        ("/dashboard", "DASHBOARD"),
        ("/dashboard/", "DASHBOARD"),
        ("/dashboard/combos", "COMBOS"),
        ("/dashboard/providers", "PROVIDERS"),
        ("/dashboard/providers/some-uuid", "DYNAMIC"),
        ("/login.html", "LOGIN"),
        ("/_astro/app.js", "console.log"),
        ("/some/spa/route", "HOME"), // unknown extensionless -> index fallback
    ] {
        let (status, text) = call(&app, "GET", path, &[], None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {text}");
        assert!(text.contains(marker), "{path} expected {marker}: {text}");
    }
    // Missing asset: honest 404, never index HTML.
    let (status, text) = call(&app, "GET", "/_astro/missing.js", &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    // Traversal never escapes dist.
    let (status, _) = call(&app, "GET", "/../Cargo.toml", &[], None).await;
    assert_ne!(status, StatusCode::OK);
}

// ------------------------------------------------------- bugs 2, 3, 4
#[tokio::test]
async fn prefix_model_models_list_and_via_proxy_guard() {
    let mock = spawn_mock().await;
    let store = test_store();
    seed_node_and_combo(&store, &mock.base);
    let app = openproxy_server::build_router_with_state(None, Some(store));

    // Bug 2: provider-node PREFIX/model resolves to node + remainder.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("content-type", "application/json")],
        Some(json!({"model": "mock/mock-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "Hello from mock");

    // Combo seat in prefix form also resolves.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("content-type", "application/json")],
        Some(json!({"model": "e2e-combo", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");

    // Bug 3: combos first, custom-node models (dynamic fetch), dedupe.
    let (status, text) = call(&app, "GET", "/v1/models", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let data = v["data"].as_array().unwrap();
    let ids: Vec<&str> = data.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(ids.first(), Some(&"e2e-combo"), "combos first: {ids:?}");
    assert_eq!(data[0]["owned_by"], "combo");
    assert!(ids.contains(&"mock/mock-model"), "node model: {ids:?}");
    let mut deduped = ids.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(deduped.len(), ids.len(), "deduped: {ids:?}");
    assert!(ids.len() > 10, "static catalog kept: {}", ids.len());

    // Bug 4: x-9r-via-proxy without peer token must not grant
    // no-key access; genuine local (oneshot loopback) still works.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[
            ("content-type", "application/json"),
            ("x-9r-via-proxy", "1"),
        ],
        Some(json!({"model": "mock/mock-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
}

// ---------------------------------------------------------------- B3
#[tokio::test]
async fn deployment_providers_chat_pipeline() {
    let mock = spawn_mock().await;
    let store = test_store();
    let add = |provider: &str, psd: Value| {
        store
            .create_provider_connection(&json!({
                "provider": provider, "authType": "apikey",
                "name": format!("{provider} key"), "apiKey": "mock-key",
                "isActive": true, "providerSpecificData": psd,
            }))
            .unwrap();
    };
    add("modal", json!({"baseUrl": format!("{}/v1", mock.base)}));
    add("predibase", json!({"baseUrl": format!("{}/v1", mock.base)}));
    add(
        "completions",
        json!({"baseUrl": format!("{}/v1", mock.base)}),
    );
    add("nlpcloud", json!({"baseUrl": mock.base}));
    add(
        "enally",
        json!({"origin": "example.com", "baseUrl": format!("{}/enally", mock.base)}),
    );
    let app = openproxy_server::build_router_with_state(None, Some(store.clone()));
    let chat = |model: &str, stream: bool| {
        let app = app.clone();
        let model = model.to_string();
        async move {
            call(
                &app,
                "POST",
                "/v1/chat/completions",
                &[("content-type", "application/json")],
                Some(json!({
                    "model": model, "stream": stream,
                    "messages": [{"role": "user", "content": "hi"}],
                })),
            )
            .await
        }
    };

    for provider in ["modal", "predibase", "completions"] {
        let (status, text) = chat(&format!("{provider}/mock-model"), false).await;
        assert_eq!(status, StatusCode::OK, "{provider}: {text}");
        assert!(text.contains("Hello from mock"), "{provider}: {text}");
        // OpenAI-compatible deployment providers stream passthrough.
        let (status, text) = chat(&format!("{provider}/mock-model"), true).await;
        assert_eq!(status, StatusCode::OK, "{provider} stream: {text}");
        assert!(text.contains("[DONE]"), "{provider} stream: {text}");
    }

    // force_non_stream: translated JSON, synthesized SSE on stream.
    let (status, text) = chat("nlpcloud/mock-model", false).await;
    assert_eq!(status, StatusCode::OK, "nlpcloud: {text}");
    assert!(text.contains("Hello from nlpcloud"), "{text}");
    let (status, text) = chat("nlpcloud/mock-model", true).await;
    assert_eq!(status, StatusCode::OK, "nlpcloud stream: {text}");
    assert!(text.contains("chat.completion.chunk"), "{text}");
    assert!(text.contains("Hello from nlpcloud"), "{text}");
    assert!(text.contains("[DONE]"), "{text}");

    let (status, text) = chat("enally/mock-model", true).await;
    assert_eq!(status, StatusCode::OK, "enally stream: {text}");
    assert!(text.contains("Hello from enally"), "{text}");
    assert!(text.contains("[DONE]"), "{text}");
    // Enally plan headers reached the upstream. Scoped so the
    // MutexGuard is dropped before the next await below.
    {
        let hits = mock.hits.lock().unwrap();
        let enally = hits
            .iter()
            .find(|(p, _, _)| p.ends_with("/enally"))
            .expect("enally hit");
        assert!(
            enally.1.to_lowercase().contains("x-api-key: mock-key"),
            "{}",
            enally.1
        );
        assert!(
            enally
                .1
                .to_lowercase()
                .contains("origin: https://example.com"),
            "{}",
            enally.1
        );
    }
    // Precise 400 on missing deployment config (fresh store: modal
    // connection without baseUrl).
    let store2 = test_store();
    store2
        .create_provider_connection(&json!({
            "provider": "modal", "authType": "apikey", "name": "modal bare",
            "apiKey": "mock-key", "isActive": true, "providerSpecificData": {},
        }))
        .unwrap();
    let app2 = openproxy_server::build_router_with_state(None, Some(store2));
    let (status, text) = call(
        &app2,
        "POST",
        "/v1/chat/completions",
        &[("content-type", "application/json")],
        Some(json!({"model": "modal/mock-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("providerSpecificData.baseUrl"), "{text}");
}

// ---------------------------------------------------------------- A3
#[tokio::test]
async fn provider_test_button_web_identity_probe() {
    let mock = spawn_mock().await;
    std::env::set_var("OPENPROXY_WEB_IDENTITY_ORIGIN_OVERRIDE", &mock.base);
    let store = test_store();
    let conn = store
        .create_provider_connection(&json!({
            "provider": "grok-web", "authType": "cookie", "name": "Grok Web",
            "apiKey": "sso=mock-sso", "isActive": true,
            "providerSpecificData": {"authMethod": "web-login"},
        }))
        .unwrap();
    let id = conn["id"].as_str().unwrap().to_string();
    let app = openproxy_server::build_router_with_state(None, Some(store));
    let (status, text) = call(
        &app,
        "POST",
        &format!("/api/providers/{id}/test"),
        &[("content-type", "application/json")],
        Some(json!({})),
    )
    .await;
    std::env::remove_var("OPENPROXY_WEB_IDENTITY_ORIGIN_OVERRIDE");
    assert_eq!(status, StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["valid"], true, "{text}");
    assert!(v["error"].is_null(), "{text}");
    assert!(
        mock.hits
            .lock()
            .unwrap()
            .iter()
            .any(|(p, _, _)| p.ends_with("/api/auth/session")),
        "identity probe hit upstream"
    );
}
