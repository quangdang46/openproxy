//! Round-6 worker A: in-request account rotation parity.
//!
//! `/v1/responses` (native, chat-format translation, deployment,
//! combo, streaming pre/post first byte) plus the rotation audit
//! of messages/embeddings/images/audio/search/fetch/systemone
//! against the oracle handlers (`js/9router/src/sse/handlers/*.js`,
//! each a `while (true)` + `excludeConnectionIds` loop wrapped by
//! `handleComboChat` where the oracle expands combos).
//!
//! Loopback mocks only: in-memory store, fixture keys, a local
//! HTTP upstream keyed by the presented credential. No real
//! credentials, no external network (fetch target URL is only
//! passed to the mock extractor, never fetched by us).

use std::sync::{Arc, Mutex};

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------------------
// Loopback mock upstream, keyed by credential
// ---------------------------------------------------------------------------

enum MockResp {
    Normal(u16, &'static str, String),
    /// Send headers + partial body, then close mid-body
    /// (declared Content-Length larger than what is sent).
    Truncated(String),
}

struct Mock {
    port: u16,
    /// (credential, path, request body) per upstream hit, in order.
    seen: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl Mock {
    fn keys(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(k, _, _)| k.clone())
            .collect()
    }
    fn paths(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, p, _)| p.clone())
            .collect()
    }
}

fn spawn_mock<F>(handler: F) -> Mock
where
    F: Fn(&str, &str, &str) -> MockResp + Send + Sync + 'static,
{
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_thread = seen.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen_thread.clone();
            let handler = handler.clone();
            std::thread::spawn(move || {
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, body) = loop {
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some(hend) = text.find("\r\n\r\n") {
                        let len = text[..hend]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= hend + 4 + len {
                            break (
                                text[..hend].to_string(),
                                text[hend + 4..hend + 4 + len].to_string(),
                            );
                        }
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break (String::new(), String::new()),
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                };
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let key = head
                    .lines()
                    .find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        let value = value.trim();
                        if name.eq_ignore_ascii_case("authorization") {
                            Some(value.trim_start_matches("Bearer ").to_string())
                        } else if name.eq_ignore_ascii_case("x-api-key")
                            || name.eq_ignore_ascii_case("x-goog-api-key")
                        {
                            Some(value.to_string())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                seen.lock()
                    .unwrap()
                    .push((key.clone(), path.clone(), body.clone()));
                match handler(&key, &path, &body) {
                    MockResp::Normal(status, content_type, payload) => {
                        let resp = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                            payload.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    MockResp::Truncated(partial) => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{partial}",
                            partial.len() + 4096
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        // Close mid-body: stream failure after bytes.
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                    }
                }
            });
        }
    });
    Mock { port, seen }
}

fn err_body(message: &str) -> String {
    json!({"error": {"message": message}}).to_string()
}

fn responses_ok(text: &str) -> String {
    json!({
        "id": "resp-mock", "object": "response", "created_at": 1700000000,
        "model": "gpt-test", "status": "completed",
        "output": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2},
    })
    .to_string()
}

fn chat_ok(text: &str) -> String {
    json!({
        "id": "chatcmpl-mock", "object": "chat.completion", "created": 1700000000,
        "model": "gpt-test",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// Store / app helpers
// ---------------------------------------------------------------------------

type Store = Arc<openproxy_db::sqlite_store::SqliteStore>;

fn test_store() -> Store {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false, "requireApiKey": false}))
        .unwrap();
    store
}

fn add_conn(store: &Store, provider: &str, key: &str, priority: i64, psd: Value) {
    store
        .create_provider_connection(&json!({
            "provider": provider,
            "authType": "apikey",
            "name": format!("{provider}-{key}"),
            "apiKey": key,
            "isActive": true,
            "priority": priority,
            "providerSpecificData": psd,
        }))
        .unwrap();
}

/// Two accounts on an openai-compatible node pointing at the mock.
fn add_two_accounts(store: &Store, provider: &str, port: u16, api_type: &str) {
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            store,
            provider,
            key,
            (i + 1) as i64,
            json!({
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                "apiType": api_type,
            }),
        );
    }
}

fn make_app(store: Store) -> axum::Router {
    openproxy_server::build_router_with_state(None, Some(store))
}

async fn call(
    app: &axum::Router,
    uri: &str,
    content_type: &str,
    body: String,
) -> (StatusCode, String, axum::http::HeaderMap) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", content_type)
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        headers,
    )
}

async fn call_json(
    app: &axum::Router,
    uri: &str,
    body: Value,
) -> (StatusCode, String, axum::http::HeaderMap) {
    call(app, uri, "application/json", body.to_string()).await
}

fn locks_for(store: &Store, provider: &str, key: &str) -> Vec<String> {
    let conns = store.get_connections_by_provider(provider).unwrap();
    let conn = conns.iter().find(|c| c["apiKey"] == key).unwrap();
    store
        .account_locks_for(conn["id"].as_str().unwrap())
        .unwrap()
        .iter()
        .map(|r| r.model.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// /v1/responses rotation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn responses_native_rotates_on_401_429_500() {
    for first_status in [401u16, 429, 500] {
        let mock = spawn_mock(move |key, _path, _body| match key {
            "key-one" => MockResp::Normal(
                first_status,
                "application/json",
                err_body(&format!("first failed {first_status}")),
            ),
            _ => MockResp::Normal(200, "application/json", responses_ok("from second")),
        });
        let store = test_store();
        add_two_accounts(&store, "openai-compatible-r6resp", mock.port, "responses");
        let app = make_app(store.clone());
        let (status, text, _) = call_json(
            &app,
            "/v1/responses",
            json!({"model": "openai-compatible-r6resp/gpt-test", "input": "hi"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{first_status}: {text}");
        assert!(text.contains("from second"), "{text}");
        assert_eq!(mock.keys(), ["key-one", "key-two"], "{first_status}");
        assert_eq!(mock.paths(), ["/v1/responses", "/v1/responses"]);
        // First account locked for this model; second is not.
        assert_eq!(
            locks_for(&store, "openai-compatible-r6resp", "key-one"),
            ["gpt-test"]
        );
        assert!(locks_for(&store, "openai-compatible-r6resp", "key-two").is_empty());
    }
}

#[tokio::test]
async fn responses_streaming_failure_before_first_byte_rotates() {
    let sse = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\"}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"streamed second\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n",
    );
    let mock = spawn_mock(move |key, _path, _body| match key {
        "key-one" => MockResp::Normal(429, "application/json", err_body("rate limited")),
        _ => MockResp::Normal(200, "text/event-stream", sse.to_string()),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6resp", mock.port, "responses");
    let app = make_app(store);
    let (status, text, headers) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "openai-compatible-r6resp/gpt-test", "input": "hi", "stream": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("streamed second"), "{text}");
    assert!(!text.contains("rate limited"), "{text}");
    assert_eq!(headers.get("content-type").unwrap(), "text/event-stream");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}

#[tokio::test]
async fn responses_streaming_failure_after_bytes_does_not_duplicate() {
    // First account commits a 200 SSE stream, sends one event,
    // then the connection dies mid-body. The driver must not
    // replay on the second account (would duplicate output).
    let partial = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"partial first\"}\n\n";
    let mock = spawn_mock(move |key, _path, _body| match key {
        "key-one" => MockResp::Truncated(partial.to_string()),
        _ => MockResp::Normal(200, "text/event-stream", responses_ok("from second")),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6resp", mock.port, "responses");
    let app = make_app(store);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"model": "openai-compatible-r6resp/gpt-test", "input": "hi", "stream": true})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // Body collection fails (truncated upstream) or yields only
    // the partial first event; either way no second account hit.
    let collected = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
    if let Ok(bytes) = collected {
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("from second"), "{text}");
    }
    assert_eq!(mock.keys(), ["key-one"]);
}

#[tokio::test]
async fn responses_all_accounts_fail_503_with_retry_after() {
    let mock = spawn_mock(|key, _path, _body| match key {
        "key-one" => MockResp::Normal(429, "application/json", err_body("rate limit one")),
        _ => MockResp::Normal(401, "application/json", err_body("bad key two")),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6resp", mock.port, "responses");
    let app = make_app(store);
    let (status, text, headers) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "openai-compatible-r6resp/gpt-test", "input": "hi"}),
    )
    .await;
    // handleChat exhaustion is always 503 (chat.js:286).
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert!(headers.get("retry-after").is_some(), "{headers:?}");
    let v: Value = serde_json::from_str(&text).unwrap();
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(
        msg.starts_with("[openai-compatible-r6resp/gpt-test] "),
        "{msg}"
    );
    assert!(msg.contains("bad key two"), "{msg}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}

#[tokio::test]
async fn responses_request_scoped_400_no_account_rotation() {
    let mock = spawn_mock(|key, _path, _body| match key {
        "key-one" => MockResp::Normal(400, "application/json", err_body("bad request shape")),
        _ => MockResp::Normal(200, "application/json", responses_ok("unreached")),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6resp", mock.port, "responses");
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "openai-compatible-r6resp/gpt-test", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert_eq!(mock.keys(), ["key-one"]);
    assert!(locks_for(&store, "openai-compatible-r6resp", "key-one").is_empty());
}

#[tokio::test]
async fn responses_chat_format_provider_via_translation_rotates() {
    // apiType=chat node: oracle handleChat translator chain
    // (Responses -> chat -> Responses) with the same rotation.
    let mock = spawn_mock(|key, path, _body| {
        assert_eq!(path, "/v1/chat/completions");
        match key {
            "key-one" => MockResp::Normal(500, "application/json", err_body("boom")),
            _ => MockResp::Normal(200, "application/json", chat_ok("translated second")),
        }
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "openai-compatible-r6chat/gpt-test", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("translated second"), "{text}");
    assert!(
        text.contains("\"object\":\"response\"") || text.contains("output"),
        "{text}"
    );
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}

#[tokio::test]
async fn responses_deployment_provider_rotates() {
    let mock = spawn_mock(|key, _path, _body| match key {
        "key-one" => MockResp::Normal(429, "application/json", err_body("deployment limited")),
        _ => MockResp::Normal(200, "application/json", chat_ok("deployment second")),
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "modal",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}/v1", mock.port)}),
        );
    }
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "modal/gpt-test", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("deployment second"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}

#[tokio::test]
async fn responses_combo_account_then_member_and_request_scoped_member_advance() {
    // Member A account-fails (429) on both accounts, then member B.
    let mock = spawn_mock(|key, _path, _body| match key {
        "a-one" | "a-two" => {
            MockResp::Normal(429, "application/json", err_body("member a limited"))
        }
        _ => MockResp::Normal(200, "application/json", responses_ok("member b")),
    });
    let store = test_store();
    for (i, key) in ["a-one", "a-two"].iter().enumerate() {
        add_conn(
            &store,
            "openai-compatible-r6a",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}/v1", mock.port), "apiType": "responses"}),
        );
    }
    add_conn(
        &store,
        "openai-compatible-r6b",
        "b-one",
        1,
        json!({"baseUrl": format!("http://127.0.0.1:{}/v1", mock.port), "apiType": "responses"}),
    );
    store
        .create_combo(
            "combo-r6",
            "r6-combo",
            None,
            &json!([
                "openai-compatible-r6a/gpt-test",
                "openai-compatible-r6b/gpt-test"
            ]),
            "2026-12-12T00:00:00.000Z",
        )
        .unwrap();
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "r6-combo", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("member b"), "{text}");
    assert_eq!(mock.keys(), ["a-one", "a-two", "b-one"]);

    // Request-scoped 400 on member A: combo advances to B without
    // trying A's second account (combo.js requestScoped branch).
    let mock = spawn_mock(|key, _path, _body| match key {
        "a-one" => MockResp::Normal(400, "application/json", err_body("a rejects shape")),
        "a-two" => MockResp::Normal(200, "application/json", responses_ok("a second")),
        _ => MockResp::Normal(200, "application/json", responses_ok("member b")),
    });
    let store = test_store();
    for (i, key) in ["a-one", "a-two"].iter().enumerate() {
        add_conn(
            &store,
            "openai-compatible-r6a",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}/v1", mock.port), "apiType": "responses"}),
        );
    }
    add_conn(
        &store,
        "openai-compatible-r6b",
        "b-one",
        1,
        json!({"baseUrl": format!("http://127.0.0.1:{}/v1", mock.port), "apiType": "responses"}),
    );
    store
        .create_combo(
            "combo-r6",
            "r6-combo",
            None,
            &json!([
                "openai-compatible-r6a/gpt-test",
                "openai-compatible-r6b/gpt-test"
            ]),
            "2026-12-12T00:00:00.000Z",
        )
        .unwrap();
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "r6-combo", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("member b"), "{text}");
    assert_eq!(mock.keys(), ["a-one", "b-one"]);
    assert!(locks_for(&store, "openai-compatible-r6a", "a-one").is_empty());
}

// ---------------------------------------------------------------------------
// Rotation audit: other v1 endpoints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn messages_rotates_via_chat_pipeline() {
    let mock = spawn_mock(|key, _path, _body| match key {
        "key-one" => MockResp::Normal(401, "application/json", err_body("bad key")),
        _ => MockResp::Normal(200, "application/json", chat_ok("messages second")),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/messages",
        json!({
            "model": "openai-compatible-r6chat/gpt-test",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("messages second"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}

#[tokio::test]
async fn embeddings_rotates_and_exhausted_status_is_last_status() {
    let mock = spawn_mock(|key, path, _body| {
        assert_eq!(path, "/v1/embeddings");
        match key {
            "key-one" => MockResp::Normal(429, "application/json", err_body("limited")),
            _ => MockResp::Normal(
                200,
                "application/json",
                json!({"object": "list", "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}],
                       "model": "gpt-test", "usage": {"prompt_tokens": 1, "total_tokens": 1}})
                .to_string(),
            ),
        }
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/embeddings",
        json!({"model": "openai-compatible-r6chat/gpt-test", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("embedding"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);

    // All fail: embeddings.js:109 status = lastStatus (500), with
    // unavailableResponse retry-after + [provider/model] message.
    let mock = spawn_mock(|key, _path, _body| match key {
        "key-one" => MockResp::Normal(429, "application/json", err_body("limited one")),
        _ => MockResp::Normal(500, "application/json", err_body("boom two")),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store);
    let (status, text, headers) = call_json(
        &app,
        "/v1/embeddings",
        json!({"model": "openai-compatible-r6chat/gpt-test", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(headers.get("retry-after").is_some(), "{headers:?}");
    assert!(text.contains("boom two"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}

#[tokio::test]
async fn images_and_audio_speech_rotate() {
    let mock = spawn_mock(|key, path, _body| match (key, path) {
        ("key-one", _) => MockResp::Normal(500, "application/json", err_body("boom")),
        (_, "/v1/images/generations") => MockResp::Normal(
            200,
            "application/json",
            json!({"created": 1, "data": [{"url": "http://127.0.0.1/img.png"}]}).to_string(),
        ),
        (_, "/v1/audio/speech") => {
            MockResp::Normal(200, "audio/mpeg", "fake-audio-bytes".to_string())
        }
        _ => MockResp::Normal(404, "application/json", err_body("no route")),
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/images/generations",
        json!({"model": "openai-compatible-r6chat/gpt-test", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("img.png"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);

    // Speech: key-one is now locked for gpt-test from the image
    // failure, so selection starts at key-two; use a fresh store
    // to prove speech rotation itself.
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/audio/speech",
        json!({"model": "openai-compatible-r6chat/gpt-test", "input": "hello", "voice": "alloy"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(text, "fake-audio-bytes");
    assert_eq!(mock.keys(), ["key-one", "key-two", "key-one", "key-two"]);
    assert_eq!(
        mock.paths(),
        [
            "/v1/images/generations",
            "/v1/images/generations",
            "/v1/audio/speech",
            "/v1/audio/speech"
        ]
    );
}

#[tokio::test]
async fn audio_transcriptions_rotates_and_rewrites_model_field() {
    let mock = spawn_mock(|key, path, _body| {
        assert_eq!(path, "/v1/audio/transcriptions");
        match key {
            "key-one" => MockResp::Normal(401, "application/json", err_body("bad key")),
            _ => MockResp::Normal(
                200,
                "application/json",
                json!({"text": "transcribed second"}).to_string(),
            ),
        }
    });
    let store = test_store();
    add_two_accounts(&store, "openai-compatible-r6chat", mock.port, "chat");
    let app = make_app(store);
    let boundary = "----r6-boundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai-compatible-r6chat/gpt-test\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFfake\r\n--{boundary}--\r\n"
    );
    let (status, text, _) = call(
        &app,
        "/v1/audio/transcriptions",
        &format!("multipart/form-data; boundary={boundary}"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("transcribed second"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
    // Upstream received the bare resolved model, not provider/model.
    let seen = mock.seen.lock().unwrap();
    for (_, _, req_body) in seen.iter() {
        assert!(req_body.contains("\r\n\r\ngpt-test\r\n"), "{req_body}");
        assert!(
            !req_body.contains("openai-compatible-r6chat/gpt-test"),
            "{req_body}"
        );
    }
}

#[tokio::test]
async fn search_rotates_with_capability_scoped_lock() {
    let mock = spawn_mock(|key, path, _body| {
        assert_eq!(path, "/search");
        match key {
            "key-one" => MockResp::Normal(429, "application/json", err_body("search limited")),
            _ => MockResp::Normal(
                200,
                "application/json",
                json!({"results": [{"title": "T", "url": "https://example.com/t",
                                     "content": "snippet", "score": 0.9}]})
                .to_string(),
            ),
        }
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "tavily",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}/search", mock.port)}),
        );
    }
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/search",
        json!({"provider": "tavily", "query": "rust"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("snippet"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
    // Lock is capability-scoped (search.js searchLockKey), so the
    // same connection stays usable for chat/other models.
    assert_eq!(locks_for(&store, "tavily", "key-one"), ["websearch:tavily"]);

    // Request-scoped 400 does not rotate accounts.
    let mock = spawn_mock(|key, _path, _body| match key {
        "key-one" => MockResp::Normal(400, "application/json", err_body("bad query shape")),
        _ => MockResp::Normal(
            200,
            "application/json",
            json!({"results": [{"title": "T", "url": "https://example.com/t", "content": "x"}]})
                .to_string(),
        ),
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "tavily",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}/search", mock.port)}),
        );
    }
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/search",
        json!({"provider": "tavily", "query": "rust"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert_eq!(mock.keys(), ["key-one"]);
    assert!(locks_for(&store, "tavily", "key-one").is_empty());
}

#[tokio::test]
async fn web_fetch_rotates_with_capability_scoped_lock() {
    let mock = spawn_mock(|key, path, _body| {
        assert_eq!(path, "/extract");
        match key {
            "key-one" => MockResp::Normal(401, "application/json", err_body("bad fetch key")),
            _ => MockResp::Normal(
                200,
                "application/json",
                json!({"results": [{"raw_content": "fetched second"}]}).to_string(),
            ),
        }
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "tavily",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}/extract", mock.port)}),
        );
    }
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/web/fetch",
        // Literal public IP: SSRF resolved-guard passes without DNS
        // (sandbox DNS resolves names into a blocked range).
        json!({"provider": "tavily", "url": "https://93.184.216.34/page"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("fetched second"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
    assert_eq!(locks_for(&store, "tavily", "key-one"), ["webfetch:tavily"]);
}

#[tokio::test]
async fn systemone_rotates() {
    let mock = spawn_mock(|key, path, _body| {
        assert_eq!(path, "/v1/systemone");
        match key {
            "key-one" => MockResp::Normal(503, "application/json", err_body("overloaded")),
            _ => MockResp::Normal(
                200,
                "application/json",
                json!({"answers": {"probe": {"type": "noul", "value": true}}}).to_string(),
            ),
        }
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "ollama-local",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("http://127.0.0.1:{}", mock.port)}),
        );
    }
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/systemone",
        json!({
            "model": "ollama-local/gpt-test",
            "state": "charged twice",
            "questions": {"probe": {"type": "noul", "instructions": "billing?"}},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("answers"), "{text}");
    assert_eq!(mock.keys(), ["key-one", "key-two"]);
}
