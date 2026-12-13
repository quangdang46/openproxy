//! Round-4 worker D: per-key access enforcement on `/v1/*`
//! inference endpoints (oracle `sse/services/keyAccess.js`) plus the
//! `/v1/models/{kind}`, `/v1/models/{provider}/{model}` and
//! `/v1/models/info` subroutes. Mocked/local only: in-memory store,
//! fixture keys, loopback mock upstream, no real credentials.

use std::sync::Arc;

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

const RESTRICTED: &str = "sk-round4-restricted";
const OPEN: &str = "sk-round4-open";

/// Loopback mock upstream: 200 JSON for every path (chat completion
/// shape; embeddings/images reuse the same envelope — these tests
/// assert the key-access gate, not upstream shaping).
async fn spawn_mock() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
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
                            break;
                        }
                    }
                }
                let payload = json!({
                    "id": "chatcmpl-mock",
                    "object": "chat.completion",
                    "model": "mock",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "hi"},
                        "finish_reason": "stop",
                    }],
                    "data": [{"object": "embedding", "index": 0, "embedding": [0.1]}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            });
        }
    });
    port
}

fn test_store(mock_port: u16) -> Arc<openproxy_db::sqlite_store::SqliteStore> {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false, "requireApiKey": false}))
        .unwrap();
    store
        .create_provider_connection(&json!({
            "provider": "openai-compatible-mock",
            "authType": "apikey",
            "name": "mock-conn",
            "apiKey": "test-key",
            "isActive": true,
            "providerSpecificData": {
                "baseUrl": format!("http://127.0.0.1:{mock_port}/v1"),
                "apiType": "chat",
            },
        }))
        .unwrap();
    // Combo: first member is the mock (allowed through the combo
    // name), second member must NOT be granted by name.
    store
        .create_combo(
            "combo-round4d",
            "round4-combo",
            None,
            &json!(["openai-compatible-mock/gpt-4o-mini", "openai/gpt-4o"]),
            "2026-12-12T00:00:00.000Z",
        )
        .unwrap();
    // Restricted key: the combo, one mock model, one search provider.
    store
        .create_api_key(
            &json!("restricted"),
            "machine-round4d",
            RESTRICTED,
            "key-restricted-d",
            "2026-12-12T00:00:00.000Z",
            1,
            r#"["round4-combo", "openai-compatible-mock/allowed-model", "tavily"]"#,
        )
        .unwrap();
    store
        .create_api_key(
            &json!("open"),
            "machine-round4d",
            OPEN,
            "key-open-d",
            "2026-12-12T00:00:00.000Z",
            0,
            "[]",
        )
        .unwrap();
    store
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<(&str, &str)>, // (content-type, payload)
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some((ct, payload)) => {
            builder = builder.header("content-type", ct);
            axum::body::Body::from(payload.to_string())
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
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn bearer(key: &str) -> [(&str, String); 1] {
    [("authorization", format!("Bearer {key}"))]
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    key: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let headers: Vec<(&str, String)> = key
        .map(|k| bearer(k).into_iter().collect())
        .unwrap_or_default();
    let header_refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    call(
        app,
        "POST",
        uri,
        &header_refs,
        Some(("application/json", &body.to_string())),
    )
    .await
}

/// Exact oracle denial: 403 + errorResponse envelope naming only
/// what the client sent (keyAccess.js:113-116, error.js:23-32).
fn assert_denied(status: StatusCode, body: &Value, requested: &str) {
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(
        body,
        &json!({"error": {
            "message": format!("This API key is not allowed to use model \"{requested}\""),
            "type": "permission_error",
            "code": "insufficient_quota",
        }}),
    );
}

#[tokio::test]
async fn restricted_key_enforced_on_chat_pipeline() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store(spawn_mock().await)));
    let chat =
        |model: &str| json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});

    // Disallowed model: exact 403, before credential lookup (the
    // mock provider has a connection, so only the gate stops it).
    let (status, body) = post_json(
        &app,
        "/v1/chat/completions",
        Some(RESTRICTED),
        chat("openai-compatible-mock/other-model"),
    )
    .await;
    assert_denied(status, &body, "openai-compatible-mock/other-model");

    // Combo member by name is not granted by the allowed combo.
    let (status, body) = post_json(
        &app,
        "/v1/chat/completions",
        Some(RESTRICTED),
        chat("openai/gpt-4o"),
    )
    .await;
    assert_denied(status, &body, "openai/gpt-4o");

    // Allowed model and allowed combo name pass the gate (mock 200).
    let (status, _) = post_json(
        &app,
        "/v1/chat/completions",
        Some(RESTRICTED),
        chat("openai-compatible-mock/allowed-model"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(
        &app,
        "/v1/chat/completions",
        Some(RESTRICTED),
        chat("round4-combo"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Unrestricted / no key / unknown key: unchanged.
    for key in [Some(OPEN), None, Some("sk-unknown")] {
        let (status, _) = post_json(
            &app,
            "/v1/chat/completions",
            key,
            chat("openai-compatible-mock/other-model"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "key: {key:?}");
    }

    // Key spellings: x-goog-api-key and ?key= are also gated
    // (keyAccess.js:38-49 — not just Bearer/x-api-key).
    let (status, body) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("x-goog-api-key", RESTRICTED)],
        Some(("application/json", &chat("openai/gpt-4o").to_string())),
    )
    .await;
    assert_denied(status, &body, "openai/gpt-4o");
    let (status, body) = post_json(
        &app,
        &format!("/v1/chat/completions?key={RESTRICTED}"),
        None,
        chat("openai/gpt-4o"),
    )
    .await;
    assert_denied(status, &body, "openai/gpt-4o");

    // Messages / responses / compact share the chat gate.
    let (status, body) = post_json(
        &app,
        "/v1/messages",
        Some(RESTRICTED),
        json!({"model": "openai/gpt-4o", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_denied(status, &body, "openai/gpt-4o");
    let (status, body) = post_json(
        &app,
        "/v1/responses",
        Some(RESTRICTED),
        json!({"model": "openai/gpt-4o", "input": "hi"}),
    )
    .await;
    assert_denied(status, &body, "openai/gpt-4o");
    let (status, body) = post_json(
        &app,
        "/v1/responses/compact",
        Some(RESTRICTED),
        chat("openai/gpt-4o"),
    )
    .await;
    assert_denied(status, &body, "openai/gpt-4o");
}

#[tokio::test]
async fn restricted_key_enforced_on_resolved_and_provider_endpoints() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store(spawn_mock().await)));

    // Embeddings (resolved gate): disallowed 403, allowed reaches mock.
    let (status, body) = post_json(
        &app,
        "/v1/embeddings",
        Some(RESTRICTED),
        json!({"model": "openai/text-embedding-3-small", "input": "hi"}),
    )
    .await;
    assert_denied(status, &body, "openai/text-embedding-3-small");
    let (status, _) = post_json(
        &app,
        "/v1/embeddings",
        Some(RESTRICTED),
        json!({"model": "openai-compatible-mock/allowed-model", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Images + TTS (combo-or-model gate).
    let (status, body) = post_json(
        &app,
        "/v1/images/generations",
        Some(RESTRICTED),
        json!({"model": "openai/dall-e-3", "prompt": "a cat"}),
    )
    .await;
    assert_denied(status, &body, "openai/dall-e-3");
    let (status, body) = post_json(
        &app,
        "/v1/audio/speech",
        Some(RESTRICTED),
        json!({"model": "openai/tts-1", "input": "hello"}),
    )
    .await;
    assert_denied(status, &body, "openai/tts-1");

    // Systemone (resolved gate).
    let (status, body) = post_json(
        &app,
        "/v1/systemone",
        Some(RESTRICTED),
        json!({"model": "openrouter/some-model", "state": "s", "questions": {"q": {"type": "noul"}}}),
    )
    .await;
    assert_denied(status, &body, "openrouter/some-model");

    // Search/fetch (provider gate): exa not listed, tavily listed
    // (allowed provider then fails later for lack of credentials —
    // crucially not 403).
    let (status, body) = post_json(
        &app,
        "/v1/search",
        Some(RESTRICTED),
        json!({"provider": "exa", "query": "rust"}),
    )
    .await;
    assert_denied(status, &body, "exa");
    let (status, _) = post_json(
        &app,
        "/v1/search",
        Some(RESTRICTED),
        json!({"provider": "tavily", "query": "rust"}),
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
    let (status, body) = post_json(
        &app,
        "/v1/web/fetch",
        Some(RESTRICTED),
        json!({"provider": "exa", "url": "https://93.184.216.34/"}),
    )
    .await;
    assert_denied(status, &body, "exa");

    // Video create (resolved gate): JSON model not listed; multipart
    // (unverifiable model) denied for restricted, not for open keys.
    let (status, body) = post_json(
        &app,
        "/v1/videos/generations",
        Some(RESTRICTED),
        json!({"model": "xai/grok-imagine-video", "prompt": "waves"}),
    )
    .await;
    assert_denied(status, &body, "xai/grok-imagine-video");
    let multipart =
        "--B\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nwaves\r\n--B--\r\n";
    let (status, body) = call(
        &app,
        "POST",
        "/v1/videos/generations",
        &[("authorization", &format!("Bearer {RESTRICTED}"))],
        Some(("multipart/form-data; boundary=B", multipart)),
    )
    .await;
    assert_denied(status, &body, "xai/");
    let (status, _) = call(
        &app,
        "POST",
        "/v1/videos/generations",
        &[("authorization", &format!("Bearer {OPEN}"))],
        Some(("multipart/form-data; boundary=B", multipart)),
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);

    // STT (resolved gate, multipart model field).
    let stt = "--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai/whisper-1\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\nxx\r\n--B--\r\n";
    let (status, body) = call(
        &app,
        "POST",
        "/v1/audio/transcriptions",
        &[("authorization", &format!("Bearer {RESTRICTED}"))],
        Some(("multipart/form-data; boundary=B", stt)),
    )
    .await;
    assert_denied(status, &body, "openai/whisper-1");

    // Gemini-native TTS (resolved gate, provider pinned to gemini).
    let (status, body) = post_json(
        &app,
        "/v1beta/models/gemini-2.5-flash-preview-tts:generateContent",
        Some(RESTRICTED),
        json!({"contents": [{"parts": [{"text": "hi"}]}]}),
    )
    .await;
    assert_denied(status, &body, "gemini-2.5-flash-preview-tts");
}

#[tokio::test]
async fn models_subroutes_with_per_key_filtering() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store(spawn_mock().await)));

    // Single-model lookup: allowed combo visible, disallowed model
    // is the oracle 404 (filtering before lookup).
    let (status, body) = call(
        &app,
        "GET",
        "/v1/models/round4-combo",
        &[("authorization", &format!("Bearer {RESTRICTED}"))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["id"], json!("round4-combo"));
    assert_eq!(body["owned_by"], json!("combo"));

    let (status, body) = call(
        &app,
        "GET",
        "/v1/models/openai/gpt-4o",
        &[("authorization", &format!("Bearer {RESTRICTED}"))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({"error": {
            "message": "The model 'openai/gpt-4o' does not exist or you do not have access to it.",
            "type": "invalid_request_error",
            "code": "model_not_found",
        }}),
    );

    // Unrestricted lookup finds it; unknown model 404s for everyone.
    let (status, body) = call(&app, "GET", "/v1/models/openai/gpt-4o", &[], None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["id"], json!("openai/gpt-4o"));
    let (status, _) = call(&app, "GET", "/v1/models/nope/not-a-model", &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Kind list: web entries exist; restricted key sees only the
    // listed provider's search entry (provider-as-model filtering).
    let (status, body) = call(&app, "GET", "/v1/models/web", &[], None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["object"], json!("list"));
    let all_web: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert!(all_web.contains(&"tavily/search"), "{all_web:?}");
    assert!(all_web.contains(&"tavily/fetch"), "{all_web:?}");

    let (status, body) = call(
        &app,
        "GET",
        "/v1/models/web",
        &[("authorization", &format!("Bearer {RESTRICTED}"))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let restricted_web: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert_eq!(restricted_web, vec!["tavily/search", "tavily/fetch"]);

    // Other kind slugs answer with a list (possibly heuristic-thin).
    for slug in ["image", "tts", "stt", "embedding", "image-to-text"] {
        let (status, body) = call(&app, "GET", &format!("/v1/models/{slug}"), &[], None).await;
        assert_eq!(status, StatusCode::OK, "{slug}: {body}");
        assert_eq!(body["object"], json!("list"), "{slug}");
    }

    // Info: metadata for a catalog model + web virtual model;
    // missing id 400, unknown 404 (exact oracle shapes). No key
    // filtering on this route in the oracle.
    let (status, body) = call(&app, "GET", "/v1/models/info?id=openai/gpt-4o", &[], None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["id"], json!("openai/gpt-4o"));
    assert_eq!(body["kind"], json!("llm"));
    assert_eq!(body["owned_by"], json!("openai"));
    assert_eq!(body["endpoint"], json!("/v1/chat/completions"));

    let (status, body) = call(&app, "GET", "/v1/models/info?id=tavily/search", &[], None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["kind"], json!("webSearch"));
    assert_eq!(body["endpoint"], json!("/v1/search"));

    let (status, body) = call(&app, "GET", "/v1/models/info", &[], None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["message"],
        json!("Missing required query param: id (e.g. ?id=openai/dall-e-3)")
    );
    let (status, body) = call(
        &app,
        "GET",
        "/v1/models/info?id=nope/not-a-model",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body["error"]["message"],
        json!("Model not found: nope/not-a-model")
    );
    assert_eq!(body["error"]["type"], json!("not_found"));
}
