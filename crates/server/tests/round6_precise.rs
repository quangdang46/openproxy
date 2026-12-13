//! Round-6 worker K: precise transports wired into the server.
//!
//! Representative loopback-mock coverage per wired class (the full
//! 129-provider enumeration lives in `round6_dispatch.rs`):
//! zed / trae / windsurf / perplexity chat (incl. SSE re-emission
//! and the perplexity session cache), google-tts speech, comfyui /
//! grok-web / uc-web media (incl. UC rotated-cookie persistence),
//! grok-web executor video, qoder PAT exchange + live model_config,
//! muse-web/gemini-web DOM remainders (round 7 wired), uc-web media-only,
//! and translator/send raw target-format SSE.
//!
//! Loopback mocks only: in-memory store, fixture credentials, no
//! external network.

use std::sync::{Arc, Mutex};

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------------------
// Loopback mock upstream (extra response headers supported)
// ---------------------------------------------------------------------------

#[derive(Clone)]
#[allow(dead_code)]
struct Recorded {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

type Reply = (u16, &'static str, Vec<u8>, Vec<(String, String)>);

fn reply(status: u16, content_type: &'static str, payload: Vec<u8>) -> Reply {
    (status, content_type, payload, Vec::new())
}

struct Mock {
    port: u16,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

impl Mock {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn seen(&self) -> Vec<Recorded> {
        self.seen.lock().unwrap().clone()
    }
}

fn spawn_mock<F>(handler: F) -> Mock
where
    F: Fn(&Recorded) -> Reply + Send + Sync + 'static,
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
                    if let Some(hend) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= hend + 4 + len {
                            break (head, raw[hend + 4..hend + 4 + len].to_vec());
                        }
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break (String::new(), Vec::new()),
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                };
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let headers = lines
                    .filter_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        Some((name.trim().to_string(), value.trim().to_string()))
                    })
                    .collect();
                let recorded = Recorded {
                    method,
                    path,
                    headers,
                    body,
                };
                seen.lock().unwrap().push(recorded.clone());
                let (status, content_type, payload, extra) = handler(&recorded);
                let mut head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    payload.len()
                );
                for (name, value) in extra {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&payload);
            });
        }
    });
    Mock { port, seen }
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

fn add_conn(store: &Store, provider: &str, api_key: &str, access_token: Option<&str>, psd: Value) {
    let mut conn = json!({
        "provider": provider,
        "authType": "apikey",
        "name": format!("{provider}-fixture"),
        "apiKey": api_key,
        "isActive": true,
        "priority": 1,
        "providerSpecificData": psd,
    });
    if let Some(token) = access_token {
        conn["accessToken"] = json!(token);
    }
    store.create_provider_connection(&conn).unwrap();
}

fn stored_api_key(store: &Store, provider: &str) -> String {
    store
        .get_provider_connections(Some(provider), None)
        .unwrap()
        .first()
        .and_then(|c| c.get("apiKey"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn make_app(store: Store) -> axum::Router {
    openproxy_server::build_router_with_state(None, Some(store))
}

async fn call_raw(
    app: &axum::Router,
    uri: &str,
    body: Value,
) -> (StatusCode, Vec<u8>, axum::http::HeaderMap) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    (status, bytes.to_vec(), headers)
}

async fn call_json(
    app: &axum::Router,
    uri: &str,
    body: Value,
) -> (StatusCode, String, axum::http::HeaderMap) {
    let (status, bytes, headers) = call_raw(app, uri, body).await;
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        headers,
    )
}

async fn chat(app: &axum::Router, model: &str, stream: bool) -> (StatusCode, String) {
    let (status, text, _) = call_json(
        app,
        "/v1/chat/completions",
        json!({
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
            "stream": stream,
        }),
    )
    .await;
    (status, text)
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

// ---------------------------------------------------------------------------
// Chat representatives
// ---------------------------------------------------------------------------

#[tokio::test]
async fn zed_chat_anthropic_wire() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/client/llm_tokens") {
            return reply(200, "application/json", br#"{"token":"llm-tok"}"#.to_vec());
        }
        let ndjson = concat!(
            "{\"event\":{\"type\":\"message_start\",\"message\":{\"id\":\"msg-mock\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}}\n",
            "{\"event\":{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"mock reply\"}}}\n",
            "{\"status\":\"stream_ended\"}\n",
        );
        reply(200, "application/x-ndjson", ndjson.as_bytes().to_vec())
    });
    let store = test_store();
    add_conn(
        &store,
        "zed",
        "fixture-key",
        Some("fixture-token"),
        json!({
            "baseUrl": mock.base(),
            "userId": "fixture-user",
            "organizationId": "fixture-org",
            "systemId": "fixture-system",
        }),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "zed/claude-test", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");

    let seen = mock.seen();
    assert!(
        seen[0].path.contains("/client/llm_tokens"),
        "{}",
        seen[0].path
    );
    assert_eq!(
        seen[0].header("authorization"),
        Some("fixture-user fixture-token")
    );
    let completions = seen
        .iter()
        .find(|r| r.path.ends_with("/completions"))
        .unwrap();
    assert_eq!(completions.header("authorization"), Some("Bearer llm-tok"));
    let upstream = completions.body_json();
    assert_eq!(upstream["provider"], "anthropic", "{upstream}");
    assert_eq!(upstream["model"], "claude-test", "{upstream}");
    assert!(
        upstream["provider_request"]["messages"].is_array(),
        "{upstream}"
    );
}

#[tokio::test]
async fn trae_chat_and_sse_reemission() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/events") {
            return reply(
                200,
                "text/event-stream",
                b"event: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"mock \"}\n\nevent: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"mock reply\"}\n\nevent: token_usage\ndata: {\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}\n\nevent: done\ndata: {}\n\n"
                    .to_vec(),
            );
        }
        reply(
            200,
            "application/json",
            br#"{"code":0,"data":{"chat_session_id":"s1","message_id":"m1"}}"#.to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "trae",
        "fixture-key",
        Some("fixture-jwt"),
        json!({"baseUrl": mock.base()}),
    );
    let app = make_app(store);

    let (status, text) = chat(&app, "trae/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        parsed["choices"][0]["message"]["content"], "mock reply",
        "{text}"
    );
    assert_eq!(parsed["usage"]["total_tokens"], 5, "{text}");
    assert!(
        mock.seen()
            .iter()
            .any(|r| r.header("authorization") == Some("Cloud-IDE-JWT fixture-jwt")),
        "trae JWT header missing"
    );

    // Buffered outcome re-emitted as ordered SSE deltas.
    let (status, text, headers) = call_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "trae/test-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert!(text.contains("\"content\":\"mock \""), "{text}");
    assert!(text.contains("\"content\":\"reply\""), "{text}");
    assert!(text.contains("[DONE]"), "{text}");
}

#[tokio::test]
async fn windsurf_chat_grpc_web() {
    let mock = spawn_mock(|_req| {
        // gRPC-web ContentChunk{1: "mock reply"}.
        let text = b"mock reply";
        let mut payload = vec![0x0A, (text.len() + 2) as u8, 0x0A, text.len() as u8];
        payload.extend_from_slice(text);
        let mut frame = vec![0u8];
        frame.extend((payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        reply(200, "application/grpc-web+proto", frame)
    });
    let store = test_store();
    add_conn(
        &store,
        "windsurf",
        "fixture-key",
        Some("fixture-token"),
        json!({"baseUrl": mock.base()}),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "windsurf/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert!(seen[0].path.contains("GetChatMessage"), "{}", seen[0].path);
    assert_eq!(
        seen[0].header("content-type"),
        Some("application/grpc-web+proto")
    );
}

#[tokio::test]
async fn perplexity_chat_session_cache() {
    let mock = spawn_mock(|_req| {
        reply(
            200,
            "text/event-stream",
            b"data: {\"backend_uuid\":\"u9\",\"blocks\":[{\"intended_usage\":\"markdown\",\"markdown_block\":{\"chunks\":[\"mock reply\"],\"progress\":\"IN_PROGRESS\"}}]}\n\ndata: [DONE]\n\n"
                .to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "perplexity-web",
        "sess-token",
        None,
        json!({"baseUrl": mock.base()}),
    );
    let app = make_app(store);

    let (status, text) = chat(&app, "perplexity-web/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(text.contains("\"session_id\":\"u9\""), "{text}");
    let seen = mock.seen();
    assert!(
        seen[0].path.contains("/rest/sse/perplexity_ask"),
        "{}",
        seen[0].path
    );
    assert!(
        seen[0]
            .header("cookie")
            .unwrap_or_default()
            .contains("__Secure-next-auth.session-token=sess-token"),
        "perplexity session cookie missing: {:?}",
        seen[0].headers
    );

    // Follow-up with the full history reuses the cached backend_uuid.
    let (status, text, _) = call_json(
        &app,
        "/v1/chat/completions",
        json!({
            "model": "perplexity-web/test-model",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "mock reply"},
                {"role": "user", "content": "again?"},
            ],
            "stream": false,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[1].body_json()["params"]["last_backend_uuid"],
        "u9",
        "{}",
        seen[1].body_json()
    );
}

#[tokio::test]
async fn qoder_pat_exchange_and_live_model_config() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/api/v1/jobToken/exchange") {
            return reply(
                200,
                "application/json",
                br#"{"token":"job-token","expires_in":86400000}"#.to_vec(),
            );
        }
        if req.path.contains("/api/v1/userinfo") {
            return reply(200, "application/json", br#"{"id":"qoder-user"}"#.to_vec());
        }
        if req.path.contains("/algo/api/v2/model/list") {
            return reply(
                200,
                "application/json",
                json!({"chat": [{"key": "test-model", "is_reasoning": true,
                                 "max_output_tokens": 8000, "max_input_tokens": 180000,
                                 "source": "system"}]})
                .to_string()
                .into_bytes(),
            );
        }
        reply(
            200,
            "text/event-stream",
            b"data: {\"statusCodeValue\":200,\"body\":\"{\\\"choices\\\":[{\\\"delta\\\":{\\\"content\\\":\\\"mock reply\\\"}}]}\"}\n\ndata: [DONE]\n\n"
                .to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "qoder",
        "pt-fixture",
        None,
        json!({"baseUrl": mock.base(), "queueDelayMs": 1}),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "qoder/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");

    let seen = mock.seen();
    let exchange = seen
        .iter()
        .find(|r| r.path.contains("jobToken/exchange"))
        .expect("PAT exchange called");
    assert_eq!(exchange.body_json()["personal_token"], "pt-fixture");
    assert!(
        seen.iter()
            .any(|r| r.path.contains("/algo/api/v2/model/list")),
        "live model list fetched: {:?}",
        seen.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    assert!(
        seen.iter()
            .any(|r| r.path.contains("agent_chat_generation")),
        "qoder chat called"
    );
}

// ---------------------------------------------------------------------------
// Media representatives
// ---------------------------------------------------------------------------

#[tokio::test]
async fn google_tts_speech() {
    let audio_b64 = b64(&[0xFFu8; 200]);
    let inner = json!([audio_b64]).to_string();
    let line = json!([[null, null, inner]]).to_string();
    let mock = spawn_mock(move |req| {
        if req.path.contains("batchexecute") {
            return reply(
                200,
                "text/plain",
                format!(")]}}\n\n1\n{line}\n").into_bytes(),
            );
        }
        reply(
            200,
            "text/html",
            br#"{"FdrFJe":"sid","cfb2h":"bl"}"#.to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "google-tts",
        "fixture-key",
        None,
        json!({"baseUrl": mock.base()}),
    );
    let app = make_app(store);
    let (status, bytes, headers) = call_raw(
        &app,
        "/v1/audio/speech",
        json!({"model": "google-tts/en", "input": "hello", "voice": "en"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(bytes, vec![0xFFu8; 200]);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("audio/mpeg")
    );
    assert!(
        mock.seen().iter().any(|r| r.path.contains("rpcids=jQ1olc")),
        "batchexecute rpc id: {:?}",
        mock.seen().iter().map(|r| &r.path).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn comfyui_images() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/prompt") {
            return reply(
                200,
                "application/json",
                br#"{"prompt_id":"pid1","node_errors":{}}"#.to_vec(),
            );
        }
        if req.path.contains("/history/pid1") {
            return reply(
                200,
                "application/json",
                br#"{"pid1":{"outputs":{"9":{"images":[{"filename":"a.png","subfolder":"","type":"output"}]}}}}"#
                    .to_vec(),
            );
        }
        reply(200, "image/png", b"mock-image".to_vec())
    });
    let store = test_store();
    add_conn(
        &store,
        "comfyui",
        "fixture-key",
        None,
        json!({"baseUrl": mock.base(), "pollIntervalMs": 1}),
    );
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/images/generations",
        json!({"model": "comfyui/sdxl", "prompt": "a cat", "size": "512x512"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains(&b64(b"mock-image")), "{text}");
    let seen = mock.seen();
    assert!(
        String::from_utf8_lossy(&seen[0].body).contains("CheckpointLoaderSimple"),
        "workflow submitted"
    );
    assert!(
        seen.iter().any(|r| r.path.contains("filename=a.png")),
        "view fetched: {:?}",
        seen.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn grok_web_image_and_video_media() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/img.png") {
            return reply(200, "image/png", b"mock-image".to_vec());
        }
        if req.path.contains("/vid.mp4") {
            return reply(200, "video/mp4", b"mock-video".to_vec());
        }
        // Image vs video decided by the payload the transport sent.
        let body = String::from_utf8_lossy(&req.body).into_owned();
        if body.contains("enableImageGeneration") {
            let card = json!({"image_chunk": {
                "progress": 100, "imageUrl": "img.png", "mimeType": "image/png",
            }})
            .to_string();
            let line =
                json!({"result": {"response": {"cardAttachment": {"jsonData": card}}}}).to_string();
            return reply(
                200,
                "application/x-ndjson",
                format!("{line}\n").into_bytes(),
            );
        }
        reply(
            200,
            "application/x-ndjson",
            b"{\"result\":{\"response\":{\"videoUrl\":\"vid.mp4\"}}}\n".to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "grok-web",
        "sso=abc",
        None,
        json!({"baseUrl": mock.base(), "assetBaseUrl": mock.base()}),
    );
    let app = make_app(store);

    let (status, text, _) = call_json(
        &app,
        "/v1/images/generations",
        json!({"model": "grok-web/test-model", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains(&b64(b"mock-image")), "{text}");

    let (status, text, _) = call_json(
        &app,
        "/v1/videos/generations",
        json!({"model": "grok-web/test-model", "prompt": "a cat", "seconds": 5}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["status"], "completed", "{text}");
    assert_eq!(parsed["object"], "video.generation", "{text}");
    assert_eq!(
        parsed["video"]["url"],
        format!("data:video/mp4;base64,{}", b64(b"mock-video")),
        "{text}"
    );
    assert!(
        mock.seen()
            .iter()
            .any(|r| r.header("cookie").unwrap_or_default().contains("sso=abc")),
        "grok cookie sent"
    );
}

#[tokio::test]
async fn uc_web_image_rotated_cookie_persisted() {
    fn jwt(claims: Value) -> String {
        use base64::Engine as _;
        let enc = |v: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
        };
        format!("{}.{}.sig", enc(&json!({"alg": "none"})), enc(&claims))
    }
    let artifact = spawn_mock(|_req| reply(200, "image/png", b"mock-image".to_vec()));
    let artifact_base = artifact.base();
    let session_jwt = jwt(json!({"uid": "user9"}));
    let mock = spawn_mock(move |req| {
        if req.path.contains("/v1/client/sessions/sess1/tokens") {
            return (
                200,
                "application/json",
                format!("{{\"jwt\":\"{session_jwt}\"}}").into_bytes(),
                vec![(
                    "set-cookie".to_string(),
                    "__client=rotated; Path=/".to_string(),
                )],
            );
        }
        reply(
            200,
            "application/json",
            format!("{{\"url\":\"{artifact_base}/result.png\"}}").into_bytes(),
        )
    });
    let client_jwt = jwt(json!({"sid": "sess1"}));
    let store = test_store();
    add_conn(
        &store,
        "uc-web",
        &format!("__client={client_jwt}; other=1"),
        None,
        json!({"baseUrl": mock.base(), "pollIntervalMs": 1}),
    );
    let app = make_app(store.clone());
    let (status, text, _) = call_json(
        &app,
        "/v1/images/generations",
        json!({"model": "uc-web/seedream-v4.5", "prompt": "a cat", "size": "16:9"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains(&b64(b"mock-image")), "{text}");
    assert!(
        stored_api_key(&store, "uc-web").contains("__client=rotated"),
        "rotated UC cookie persisted: {}",
        stored_api_key(&store, "uc-web")
    );
}

// ---------------------------------------------------------------------------
// Precise remainders + translator
// ---------------------------------------------------------------------------

#[tokio::test]
async fn precise_remainders_gemini_muse_uc() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/api/hatch/vm/wake") {
            return reply(200, "application/json", b"{}".to_vec());
        }
        (
            200,
            "application/json",
            br#"{"status":"assigned","vm_id":"vm1","vm_state":"RUNNING"}"#.to_vec(),
            vec![(
                "set-cookie".to_string(),
                "hatch_gw=newgw; Path=/".to_string(),
            )],
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "gemini-web",
        "psid-fixture",
        None,
        json!({"baseUrl": mock.base(), "pageUrl": format!("{}/app", mock.base()),
               "domPollIntervalMs": 50, "domTimeoutMs": 1500}),
    );
    add_conn(
        &store,
        "muse-web",
        "hatch_sess=abc; hatch_gw=old",
        None,
        json!({"baseUrl": mock.base(), "pageUrl": format!("{}/thread/new", mock.base()),
               "domPollIntervalMs": 50, "domTimeoutMs": 1500}),
    );
    add_conn(
        &store,
        "uc-web",
        "__client=fixture",
        None,
        json!({"baseUrl": mock.base()}),
    );
    let app = make_app(store.clone());

    // Round 7: gemini-web DOM chat is wired; `test-model` is not
    // an advertised mode -> validation 400 before any browser.
    let (status, text) = chat(&app, "gemini-web/test-model", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("unsupported_control_for_provider"), "{text}");

    // Muse chat is wired DOM (fixture pageUrl on the mock, never
    // muse.ai): 503 without a browser binary, DOM
    // timeout/blocker with one. Never 501. When the transport
    // does run (browser present) renewal persists the rotated
    // cookie; without a browser the lease fails first.
    let (status, text) = chat(&app, "muse-web/test-model", false).await;
    assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(
        matches!(
            status,
            StatusCode::OK
                | StatusCode::INTERNAL_SERVER_ERROR
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        ),
        "muse-web chat unexpected status {status}: {text}"
    );
    if status != StatusCode::SERVICE_UNAVAILABLE {
        assert!(
            stored_api_key(&store, "muse-web").contains("hatch_gw=newgw"),
            "renewed muse cookie persisted: {}",
            stored_api_key(&store, "muse-web")
        );
    }

    // UC chat is media-only in the oracle.
    let (status, text) = chat(&app, "uc-web/test-model", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("media-only"), "{text}");

    // Muse images are wired DOM media (fixture pageUrl):
    // 503 without a browser, DOM timeout/blocker with one,
    // never 501.
    let (status, text, _) = call_json(
        &app,
        "/v1/images/generations",
        json!({"model": "muse-web/test-model", "prompt": "a cat"}),
    )
    .await;
    assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(
        matches!(
            status,
            StatusCode::OK
                | StatusCode::INTERNAL_SERVER_ERROR
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        ),
        "muse-web images unexpected status {status}: {text}"
    );
}

#[tokio::test]
async fn translator_send_raw_target_format_sse() {
    let mock = spawn_mock(|_req| {
        reply(
            200,
            "text/event-stream",
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-mock\",\"model\":\"test-model\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"mock reply\"}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            )
            .as_bytes()
            .to_vec(),
        )
    });
    let store = test_store();
    // glm is an anthropic-format provider; baseUrl override seam.
    add_conn(
        &store,
        "glm",
        "fixture-key",
        Some("fixture-token"),
        json!({"baseUrl": format!("{}/v1", mock.base())}),
    );
    let app = make_app(store);
    let (status, text, headers) = call_json(
        &app,
        "/api/translator/send",
        json!({
            "provider": "glm",
            "model": "test-model",
            "body": {
                "model": "test-model",
                "max_tokens": 16,
                "messages": [{"role": "user", "content": "hi"}],
            },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    // Raw Claude-format SSE, not OpenAI-converted chunks.
    assert!(text.contains("content_block_delta"), "{text}");
    assert!(!text.contains("chat.completion.chunk"), "{text}");
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let seen = mock.seen();
    assert!(seen[0].path.contains("/v1/messages"), "{}", seen[0].path);
    // Oracle: stream = body.stream !== false.
    assert_eq!(
        seen[0].body_json()["stream"],
        true,
        "{}",
        seen[0].body_json()
    );
    assert_eq!(seen[0].body_json()["max_tokens"], 16);
}
