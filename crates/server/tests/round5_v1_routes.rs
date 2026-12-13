//! Round-5 worker C: missing `/v1` routes (`/v1/api/chat`,
//! `/v1/messages/count_tokens`, `/v1/audio/voices`), deployment
//! providers on `/v1/responses` + audio, and `/v1/models`
//! kind/info fields. Mocked/local only: in-memory store, fixture
//! keys, loopback mock upstream, no real credentials.

use std::sync::Arc;

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

const RESTRICTED: &str = "sk-round5-restricted";

/// Loopback mock: chat completion JSON, or SSE chunks when the
/// request body has `"stream":true`.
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
                let text = String::from_utf8_lossy(&raw).to_string();
                let (content_type, payload) = if text.contains("\"stream\":true")
                    || text.contains("\"stream\": true")
                {
                    let sse = concat!(
                        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}\n\n",
                        "data: [DONE]\n\n",
                    );
                    ("text/event-stream", sse.to_string())
                } else {
                    (
                        "application/json",
                        json!({
                            "id": "chatcmpl-mock",
                            "object": "chat.completion",
                            "created": 1700000000,
                            "model": "mock",
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "hi"},
                                "finish_reason": "stop",
                            }],
                            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4},
                        })
                        .to_string(),
                    )
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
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
    // Deployment provider (modal) pointed at the loopback mock.
    store
        .create_provider_connection(&json!({
            "provider": "modal",
            "authType": "apikey",
            "name": "modal-mock",
            "apiKey": "test-key",
            "isActive": true,
            "providerSpecificData": {
                "baseUrl": format!("http://127.0.0.1:{mock_port}/v1"),
            },
        }))
        .unwrap();
    // Claude OAuth only (no anthropic): fallbackToClaudeOAuth setup.
    store
        .create_provider_connection(&json!({
            "provider": "claude",
            "authType": "oauth",
            "name": "claude-oauth",
            "accessToken": "test-token",
            "isActive": true,
            "providerSpecificData": {},
        }))
        .unwrap();
    store
        .create_api_key(
            &json!("restricted"),
            "machine-round5",
            RESTRICTED,
            "key-restricted-5",
            "2026-12-12T00:00:00.000Z",
            1,
            r#"["modal/mock-model", "claude/claude-sonnet-4-20250514"]"#,
        )
        .unwrap();
    store
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(payload) => {
            builder = builder.header("content-type", "application/json");
            axum::body::Body::from(payload)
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
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn as_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| panic!("not JSON: {text}"))
}

#[tokio::test]
async fn count_tokens_local_estimation() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store(1)));
    let (status, text) = call(
        &app,
        "POST",
        "/v1/messages/count_tokens",
        &[],
        Some(
            json!({
                "model": "claude-sonnet-4-20250514",
                "messages": [{"role": "user", "content": "hello world"}],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    // ceil(11/4) = 3
    assert_eq!(as_json(&text)["input_tokens"], json!(3));

    let (status, text) = call(
        &app,
        "POST",
        "/v1/messages/count_tokens",
        &[],
        Some("not json".to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(as_json(&text)["error"], json!("Invalid JSON body"));

    let (status, _) = call(&app, "OPTIONS", "/v1/messages/count_tokens", &[], None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn audio_voices_validation_and_local_device() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store(1)));
    // Missing/invalid provider: oracle 400 invalid_request_error.
    for uri in ["/v1/audio/voices", "/v1/audio/voices?provider=openai"] {
        let (status, text) = call(&app, "GET", uri, &[], None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {text}");
        let body = as_json(&text);
        assert_eq!(body["error"]["type"], json!("invalid_request_error"));
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("elevenlabs, deepgram, inworld, edge-tts, local-device"),
            "{body}"
        );
    }
    // local-device: empty on Linux, OpenAI-style list shape.
    let (status, text) = call(
        &app,
        "GET",
        "/v1/audio/voices?provider=local-device",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = as_json(&text);
    assert_eq!(body["object"], json!("list"));
    assert!(body["data"].is_array());
    // elevenlabs without a connection: upstream error passthrough.
    let (status, text) = call(
        &app,
        "GET",
        "/v1/audio/voices?provider=elevenlabs",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert_eq!(as_json(&text)["error"]["type"], json!("server_error"));
}

#[tokio::test]
async fn api_chat_ollama_ndjson_and_key_access() {
    let port = spawn_mock().await;
    let app = openproxy_server::build_router_with_state(None, Some(test_store(port)));
    // Streaming (Ollama default): NDJSON content + done lines.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/api/chat",
        &[],
        Some(
            json!({
                "model": "modal/mock-model",
                "messages": [{"role": "user", "content": "hi"}],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let lines: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(as_json)
        .collect();
    assert!(
        lines.iter().any(|l| l["message"]["content"] == "hi"
            && l["done"] == false
            && l["model"] == "modal/mock-model"),
        "{lines:?}"
    );
    assert_eq!(lines.last().unwrap()["done"], json!(true));

    // Explicit stream:false: single NDJSON done line with content.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/api/chat",
        &[],
        Some(
            json!({
                "model": "modal/mock-model",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": false,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let line = as_json(text.trim());
    assert_eq!(line["message"]["content"], json!("hi"));
    assert_eq!(line["done"], json!(true));

    // Restricted key: allowed model passes, other model 403s
    // (key-access through handleChat, not flattened to NDJSON).
    let auth = format!("Bearer {RESTRICTED}");
    let (status, _) = call(
        &app,
        "POST",
        "/v1/api/chat",
        &[("authorization", &auth)],
        Some(
            json!({"model": "modal/mock-model", "messages": [{"role": "user", "content": "hi"}]})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, text) = call(
        &app,
        "POST",
        "/v1/api/chat",
        &[("authorization", &auth)],
        Some(
            json!({"model": "openai/gpt-4o", "messages": [{"role": "user", "content": "hi"}]})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
}

#[tokio::test]
async fn deployment_responses_translation_and_audio_501() {
    let port = spawn_mock().await;
    let app = openproxy_server::build_router_with_state(None, Some(test_store(port)));

    // Non-streaming Responses via chat translation.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/responses",
        &[],
        Some(
            json!({
                "model": "modal/mock-model",
                "instructions": "be brief",
                "input": "say hi",
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = as_json(&text);
    assert_eq!(body["object"], json!("response"), "{body}");
    let output_text = body["output"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .flat_map(|item| {
                    item["content"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|c| c["text"].as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    assert_eq!(output_text, "hi", "{body}");

    // Streaming Responses: synthesized SSE events.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/responses",
        &[],
        Some(
            json!({
                "model": "modal/mock-model",
                "input": "say hi",
                "stream": true,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("response.created"), "{text}");
    assert!(text.contains("hi"), "{text}");
    assert!(text.contains("response.completed"), "{text}");

    // Audio: chat-only deployment provider, precise 501 both ways.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/audio/speech",
        &[],
        Some(json!({"model": "modal/mock-model", "input": "hi", "voice": "alloy"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(text.contains("chat-only"), "{text}");

    // Multipart transcription: must 501, not proxy to the chat URL.
    let boundary = "----round5";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nmodal/mock-model\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\nfake\r\n--{boundary}--\r\n"
    );
    let req = Request::builder()
        .method("POST")
        .uri("/v1/audio/transcriptions")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(axum::body::Body::from(multipart))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("chat-only"));
}

#[tokio::test]
async fn models_kind_info_fields_and_llm_filter() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store(1)));

    // LLM list: non-LLM registry rows filtered out.
    let (status, text) = call(&app, "GET", "/v1/models", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let data = as_json(&text)["data"].as_array().unwrap().clone();
    let ids: Vec<&str> = data.iter().filter_map(|e| e["id"].as_str()).collect();
    for absent in [
        "openai/whisper-1",
        "openai/dall-e-3",
        "openai/tts-1",
        "openai/text-embedding-3-small",
    ] {
        assert!(!ids.contains(&absent), "{absent} leaked into LLM list");
    }
    assert!(ids.contains(&"openai/gpt-4o"), "llm rows kept");

    // Kind lists: exact registry kinds incl. stt heuristic misses.
    let (status, text) = call(&app, "GET", "/v1/models/stt", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let data = as_json(&text)["data"].as_array().unwrap().clone();
    let ids: Vec<&str> = data.iter().filter_map(|e| e["id"].as_str()).collect();
    assert!(ids.contains(&"openai/whisper-1"), "{ids:?}");
    assert!(
        ids.contains(&"gemini/gemini-2.5-pro"),
        "stt duplicate: {ids:?}"
    );

    // Info: params/kind from registry, dimensions, duplicate kind.
    let (status, text) = call(
        &app,
        "GET",
        "/v1/models/info?id=openai/whisper-1",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let info = as_json(&text);
    assert_eq!(info["kind"], json!("stt"));
    assert_eq!(info["endpoint"], json!("/v1/audio/transcriptions"));
    assert!(
        info["params"].as_array().is_some_and(|p| !p.is_empty()),
        "{info}"
    );

    let (status, text) = call(
        &app,
        "GET",
        "/v1/models/info?id=gemini/embedding-001",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let info = as_json(&text);
    assert_eq!(info["kind"], json!("embedding"));
    assert_eq!(info["dimensions"], json!(768));

    // Duplicate id: first entry (llm) without kind, stt with kind.
    let (_, text) = call(
        &app,
        "GET",
        "/v1/models/info?id=gemini/gemini-2.5-pro",
        &[],
        None,
    )
    .await;
    assert_eq!(as_json(&text)["kind"], json!("llm"));
    let (_, text) = call(
        &app,
        "GET",
        "/v1/models/info?id=gemini/gemini-2.5-pro&kind=stt",
        &[],
        None,
    )
    .await;
    let info = as_json(&text);
    assert_eq!(info["kind"], json!("stt"));
    assert!(info["params"].is_array(), "{info}");

    // Web search info: searchConfig fields (service registry + glm).
    let (status, text) = call(&app, "GET", "/v1/models/info?id=tavily/search", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let info = as_json(&text);
    assert_eq!(info["kind"], json!("webSearch"));
    assert!(info["searchTypes"].is_array(), "{info}");
    assert!(info["maxResults"].as_u64().is_some_and(|n| n > 0), "{info}");

    let (status, text) = call(&app, "GET", "/v1/models/info?id=glm/search", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let info = as_json(&text);
    assert_eq!(info["searchTypes"], json!(["web"]));
    assert_eq!(info["maxResults"], json!(50));
}

#[tokio::test]
async fn key_access_claude_oauth_fallback() {
    let port = spawn_mock().await;
    let app = openproxy_server::build_router_with_state(None, Some(test_store(port)));
    // Restricted key allows claude/claude-sonnet-4-20250514; a bare
    // claude-* request routes via fallbackToClaudeOAuth (claude
    // connection active, anthropic not), so it must be allowed —
    // the chat pipeline then 501s/400s on the unwired claude
    // provider, but must not 403.
    let auth = format!("Bearer {RESTRICTED}");
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("authorization", &auth)],
        Some(
            json!({
                "model": "claude-sonnet-4-20250514",
                "messages": [{"role": "user", "content": "hi"}],
            })
            .to_string(),
        ),
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN, "{text}");
    // Explicit anthropic/ spelling does NOT fall back: denied.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("authorization", &auth)],
        Some(
            json!({
                "model": "anthropic/claude-sonnet-4-20250514",
                "messages": [{"role": "user", "content": "hi"}],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
}
