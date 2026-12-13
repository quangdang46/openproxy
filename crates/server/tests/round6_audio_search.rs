//! Round-6 worker H: nlpcloud deployment audio server wiring,
//! serpingapi search caller, password session epoch.
//!
//! Loopback mocks only: in-memory store, fixture keys, a local
//! HTTP upstream. The nlpcloud connection `baseUrl` override
//! (`providerSpecificData.baseUrl`) points the vendor host at the
//! mock; serpingapi likewise via its connection `baseUrl`.
//!
//! The speech/transcription attempts are called directly
//! (`v1_extra_routes::deployment_*_attempt`) because the
//! rotation-driver call sites live in `lib.rs` (coordinator
//! snippet); voices/search/password go through the real router.

use std::sync::{Arc, Mutex};

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------------------
// Loopback mock upstream
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json_body(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

struct Mock {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

/// Handler: (method, path, body) -> (status, content_type, payload).
fn spawn_mock<F>(handler: F) -> Mock
where
    F: Fn(&str, &str, &[u8]) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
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
                let mut parts = head.lines();
                let request_line = parts.next().unwrap_or_default().to_string();
                let method = request_line
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let headers: Vec<(String, String)> = parts
                    .filter_map(|l| {
                        l.split_once(':')
                            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                    })
                    .collect();
                seen.lock().unwrap().push(Seen {
                    method: method.clone(),
                    path: path.clone(),
                    headers,
                    body: body.clone(),
                });
                let (status, content_type, payload) = handler(&method, &path, &body);
                let resp_head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(resp_head.as_bytes());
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

fn add_conn(store: &Store, provider: &str, key: &str, psd: Value) -> Value {
    store
        .create_provider_connection(&json!({
            "provider": provider,
            "authType": "apikey",
            "name": format!("{provider}-{key}"),
            "apiKey": key,
            "isActive": true,
            "priority": 1,
            "providerSpecificData": psd,
        }))
        .unwrap();
    store
        .get_connections_by_provider(provider)
        .unwrap()
        .into_iter()
        .find(|c| c["apiKey"] == key)
        .unwrap()
}

fn state(store: &Store) -> openproxy_server::AppState {
    openproxy_server::AppState {
        store: store.clone(),
        data_dir: None,
    }
}

async fn body_bytes(
    resp: axum::response::Response,
) -> (StatusCode, Vec<u8>, axum::http::HeaderMap) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    (status, bytes.to_vec(), headers)
}

// ---------------------------------------------------------------------------
// nlpcloud speech
// ---------------------------------------------------------------------------

#[tokio::test]
async fn nlpcloud_speech_base64_reply_and_wire() {
    use base64::Engine as _;
    let wav: Vec<u8> = b"RIFF....WAVEfmt mock-audio".to_vec();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&wav);
    let mock = spawn_mock(move |_method, path, _body| {
        assert_eq!(path, "/v1/gpu/speech-t5/speech-synthesis");
        (
            200,
            "application/json",
            json!({"encoded_file": encoded}).to_string().into_bytes(),
        )
    });
    let store = test_store();
    let conn = add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({"baseUrl": mock.base()}),
    );
    let outcome = openproxy_server::v1_extra_routes::deployment_speech_attempt(
        &state(&store),
        "nlpcloud",
        "speech-t5",
        "nlp-key",
        Some(&conn),
        &json!({"model": "nlpcloud/speech-t5", "input": "hello world",
                "voice": "man", "response_format": "wav"}),
    )
    .await;
    assert!(!outcome.should_fallback);
    let (status, bytes, headers) = body_bytes(outcome.response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, wav);
    assert_eq!(headers["content-type"], "audio/wav");

    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].header("authorization"), Some("Token nlp-key"));
    assert_eq!(
        seen[0].json_body(),
        json!({"text": "hello world", "voice": "man"})
    );
}

#[tokio::test]
async fn nlpcloud_speech_url_reply_same_origin_fetch() {
    // Same-origin rule: the audio URL must share the plan origin,
    // so one mock serves both the synthesis reply and the audio
    // file; the handler learns its port through a shared cell.
    let port_cell = Arc::new(Mutex::new(0u16));
    let port_in_handler = port_cell.clone();
    let mock = spawn_mock(move |method, path, _body| match (method, path) {
        ("POST", "/v1/gpu/speech-t5/speech-synthesis") => {
            let port = *port_in_handler.lock().unwrap();
            (
                200,
                "application/json",
                json!({"url": format!("http://127.0.0.1:{port}/audio/out.wav")})
                    .to_string()
                    .into_bytes(),
            )
        }
        ("GET", "/audio/out.wav") => (200, "audio/wav", b"URL-AUDIO".to_vec()),
        _ => (404, "text/plain", b"nope".to_vec()),
    });
    *port_cell.lock().unwrap() = mock.port;

    let store = test_store();
    let conn = add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({"baseUrl": mock.base()}),
    );
    let outcome = openproxy_server::v1_extra_routes::deployment_speech_attempt(
        &state(&store),
        "nlpcloud",
        "speech-t5",
        "nlp-key",
        Some(&conn),
        &json!({"input": "hi"}),
    )
    .await;
    let (status, bytes, headers) = body_bytes(outcome.response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"URL-AUDIO");
    assert_eq!(headers["content-type"], "audio/wav");
    // Default voice is woman.
    assert_eq!(mock.seen()[0].json_body()["voice"], "woman");
}

#[tokio::test]
async fn nlpcloud_speech_bad_voice_400_and_unknown_reply_502() {
    let mock = spawn_mock(|_m, _p, _b| {
        (
            200,
            "application/json",
            json!({"weird": 1}).to_string().into_bytes(),
        )
    });
    let store = test_store();
    let conn = add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({"baseUrl": mock.base()}),
    );
    // OpenAI voice names are rejected, never silently mapped, and
    // no upstream call is made.
    let outcome = openproxy_server::v1_extra_routes::deployment_speech_attempt(
        &state(&store),
        "nlpcloud",
        "speech-t5",
        "nlp-key",
        Some(&conn),
        &json!({"input": "hi", "voice": "alloy"}),
    )
    .await;
    assert_eq!(outcome.response.status(), StatusCode::BAD_REQUEST);
    assert!(outcome.error.contains("woman"), "{}", outcome.error);
    assert!(mock.seen().is_empty());

    // Undocumented reply shape: honest 502, no fabricated audio.
    let outcome = openproxy_server::v1_extra_routes::deployment_speech_attempt(
        &state(&store),
        "nlpcloud",
        "speech-t5",
        "nlp-key",
        Some(&conn),
        &json!({"input": "hi", "voice": "woman"}),
    )
    .await;
    assert_eq!(outcome.response.status(), StatusCode::BAD_GATEWAY);
    assert!(!outcome.should_fallback);
}

#[tokio::test]
async fn nlpcloud_speech_upstream_401_records_fallback() {
    let mock = spawn_mock(|_m, _p, _b| {
        (
            401,
            "application/json",
            json!({"detail": "bad token"}).to_string().into_bytes(),
        )
    });
    let store = test_store();
    let conn = add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({"baseUrl": mock.base()}),
    );
    let outcome = openproxy_server::v1_extra_routes::deployment_speech_attempt(
        &state(&store),
        "nlpcloud",
        "speech-t5",
        "nlp-key",
        Some(&conn),
        &json!({"input": "hi"}),
    )
    .await;
    assert_eq!(outcome.response.status(), StatusCode::UNAUTHORIZED);
    assert!(outcome.should_fallback, "401 must rotate accounts");
}

// ---------------------------------------------------------------------------
// nlpcloud transcriptions
// ---------------------------------------------------------------------------

fn multipart_body(file: &[u8], language: Option<&str>, response_format: Option<&str>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper\r\n",
    );
    if let Some(lang) = language {
        body.extend_from_slice(
            format!(
                "--BOUNDARY\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some(fmt) = response_format {
        body.extend_from_slice(
            format!(
                "--BOUNDARY\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\n{fmt}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; \
          filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
    );
    body.extend_from_slice(file);
    body.extend_from_slice(b"\r\n--BOUNDARY--\r\n");
    body
}

#[tokio::test]
async fn nlpcloud_transcription_multipart_binary_and_wire() {
    use base64::Engine as _;
    let mock = spawn_mock(|_method, path, _body| {
        assert_eq!(path, "/v1/gpu/whisper/asr");
        (
            200,
            "application/json",
            json!({"text": "xin chào", "duration": 1.5, "language": "vi",
                   "segments": [{"start": 0.0, "end": 1.5, "text": "xin chào"}]})
            .to_string()
            .into_bytes(),
        )
    });
    let store = test_store();
    let conn = add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({"baseUrl": mock.base()}),
    );
    // Binary file part: every byte value, incl. CRLF pairs.
    let file: Vec<u8> = (0u8..=255).collect();
    let body = multipart_body(&file, Some("vi"), None);
    let outcome = openproxy_server::v1_extra_routes::deployment_transcription_attempt(
        &state(&store),
        "nlpcloud",
        "whisper",
        "nlp-key",
        Some(&conn),
        &body,
        "multipart/form-data; boundary=BOUNDARY",
    )
    .await;
    let (status, bytes, _headers) = body_bytes(outcome.response).await;
    assert_eq!(status, StatusCode::OK);
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["text"], "xin chào");
    assert_eq!(payload["duration"], 1.5);
    assert_eq!(payload["language"], "vi");

    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].header("authorization"), Some("Token nlp-key"));
    let sent = seen[0].json_body();
    assert_eq!(sent["input_language"], "vi");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(sent["encoded_file"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, file, "file bytes must round-trip exactly");
}

#[tokio::test]
async fn nlpcloud_transcription_text_format_and_missing_file() {
    let mock = spawn_mock(|_m, _p, _b| {
        (
            200,
            "application/json",
            json!({"text": "plain words"}).to_string().into_bytes(),
        )
    });
    let store = test_store();
    let conn = add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({"baseUrl": mock.base()}),
    );
    let body = multipart_body(b"audio-bytes", None, Some("text"));
    let outcome = openproxy_server::v1_extra_routes::deployment_transcription_attempt(
        &state(&store),
        "nlpcloud",
        "whisper",
        "nlp-key",
        Some(&conn),
        &body,
        "multipart/form-data; boundary=BOUNDARY",
    )
    .await;
    let (status, bytes, headers) = body_bytes(outcome.response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"plain words");
    assert!(headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain"));

    // No file part -> 400 before any upstream call.
    let outcome = openproxy_server::v1_extra_routes::deployment_transcription_attempt(
        &state(&store),
        "nlpcloud",
        "whisper",
        "nlp-key",
        Some(&conn),
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper\r\n--BOUNDARY--\r\n",
        "multipart/form-data; boundary=BOUNDARY",
    )
    .await;
    assert_eq!(outcome.response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        mock.seen().len(),
        1,
        "only the text-format call went upstream"
    );
}

// ---------------------------------------------------------------------------
// Voices + serpingapi search + password epoch (real router)
// ---------------------------------------------------------------------------

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let payload = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            axum::body::Body::from(v.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(payload).unwrap())
        .await
        .unwrap();
    let (status, bytes, _headers) = body_bytes(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn nlpcloud_voices_static_list() {
    let store = test_store();
    let app = openproxy_server::build_router_with_state(None, Some(store));
    let (status, payload) = call(&app, "GET", "/v1/audio/voices?provider=nlpcloud", None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let data = payload["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["id"], "woman");
    assert_eq!(data[1]["id"], "man");
    assert_eq!(data[0]["model"], "nlpcloud/speech-t5");
    assert_eq!(data[0]["lang"], "en");

    // English only: a non-en lang filter yields an empty list.
    let (status, payload) = call(
        &app,
        "GET",
        "/v1/audio/voices?provider=nlpcloud&lang=vi",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["data"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn serpingapi_search_via_router_and_alias() {
    let mock = spawn_mock(|_method, path, _body| {
        assert_eq!(path, "/v1/search");
        (
            200,
            "application/json",
            json!({
                "searchParameters": {"q": "rust", "gl": "us", "hl": "en", "num": 5},
                "organic": [
                    {"title": "Rust", "link": "https://rust-lang.org",
                     "snippet": "A language", "position": 1},
                    {"title": "Rust book", "link": "https://doc.rust-lang.org/book",
                     "snippet": "The book", "position": 2}
                ],
                "answerBox": {"answer": "42"}
            })
            .to_string()
            .into_bytes(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "serpingapi",
        "sping-key",
        json!({"baseUrl": mock.base()}),
    );
    let app = openproxy_server::build_router_with_state(None, Some(store));

    for provider in ["serpingapi", "sping"] {
        let (status, payload) = call(
            &app,
            "POST",
            "/v1/search",
            Some(json!({"provider": provider, "query": "rust",
                        "country": "US", "language": "en", "max_results": 5})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{provider}: {payload}");
        assert_eq!(payload["provider"], "serpingapi");
        let results = payload["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["title"], "Rust");
        assert_eq!(results[0]["url"], "https://rust-lang.org");
        assert_eq!(results[0]["citation"]["provider"], "serpingapi");
        assert_eq!(payload["usage"]["search_cost_usd"], 0.00245);
    }

    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    for hit in &seen {
        assert_eq!(hit.method, "POST");
        assert_eq!(hit.path, "/v1/search");
        assert_eq!(hit.header("x-api-key"), Some("sping-key"));
        assert_eq!(
            hit.json_body(),
            json!({"q": "rust", "num": 5, "gl": "us", "hl": "en"})
        );
    }
}

#[tokio::test]
async fn password_rotation_bumps_session_epoch_via_router() {
    let store = test_store();
    let app = openproxy_server::build_router_with_state(None, Some(store.clone()));

    let (status, payload) = call(
        &app,
        "POST",
        "/api/auth/password",
        Some(json!({"newPassword": "first-secret-123"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["sessionsInvalidated"], false);
    let settings = store.get_settings().unwrap();
    assert_eq!(
        openproxy_server::auth_extra_routes::current_token_epoch(&settings),
        0
    );

    let (status, payload) = call(
        &app,
        "POST",
        "/api/auth/password",
        Some(json!({"currentPassword": "first-secret-123",
                    "newPassword": "second-secret-456"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["sessionsInvalidated"], true);
    let settings = store.get_settings().unwrap();
    assert_eq!(
        openproxy_server::auth_extra_routes::current_token_epoch(&settings),
        1
    );
    // Epoch-0 and claim-less sessions no longer validate.
    assert!(!openproxy_server::auth_extra_routes::session_epoch_valid(
        &json!({"epoch": 0}),
        &settings
    ));
    assert!(!openproxy_server::auth_extra_routes::session_epoch_valid(
        &json!({}),
        &settings
    ));
    assert!(openproxy_server::auth_extra_routes::session_epoch_valid(
        &json!({"epoch": 1}),
        &settings
    ));
}

// ---------------------------------------------------------------------------
// Coordinator integration: deployment audio through the real router
// (resolution + rotation driver) and password-epoch enforcement
// (login minting, guard, auth status, settings PATCH).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn nlpcloud_audio_via_router() {
    use base64::Engine as _;
    let wav: Vec<u8> = b"RIFF....WAVEfmt router-audio".to_vec();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&wav);
    let mock = spawn_mock(move |_method, path, _body| match path {
        "/v1/gpu/speech-t5/speech-synthesis" => (
            200,
            "application/json",
            json!({ "encoded_file": encoded }).to_string().into_bytes(),
        ),
        "/v1/gpu/whisper/asr" => (
            200,
            "application/json",
            json!({ "text": "router words" }).to_string().into_bytes(),
        ),
        _ => (404, "text/plain", b"nope".to_vec()),
    });
    let store = test_store();
    add_conn(
        &store,
        "nlpcloud",
        "nlp-key",
        json!({ "baseUrl": mock.base() }),
    );
    let app = openproxy_server::build_router_with_state(None, Some(store));

    // Speech: resolution must route deployment-audio instead of 501.
    let req = Request::builder()
        .method("POST")
        .uri("/v1/audio/speech")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({ "model": "nlpcloud/speech-t5", "input": "hi",
                    "voice": "woman", "response_format": "wav" })
            .to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let (status, bytes, headers) = body_bytes(resp).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(bytes, wav);
    assert_eq!(headers["content-type"], "audio/wav");

    // Transcription: multipart through the rotation driver; the
    // model field names the provider/model pair.
    let mut body = Vec::new();
    body.extend_from_slice(
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nnlpcloud/whisper\r\n",
    );
    body.extend_from_slice(
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; \
          filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\naudio-bytes\r\n--BOUNDARY--\r\n",
    );
    let req = Request::builder()
        .method("POST")
        .uri("/v1/audio/transcriptions")
        .header("content-type", "multipart/form-data; boundary=BOUNDARY")
        .body(axum::body::Body::from(body))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let (status, bytes, _headers) = body_bytes(resp).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["text"], "router words");
    assert_eq!(mock.seen().len(), 2);
}

async fn call_cookie(
    app: &axum::Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, Option<String>) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        req = req.header("cookie", cookie);
    }
    let payload = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            axum::body::Body::from(v.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(payload).unwrap())
        .await
        .unwrap();
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or(v).trim().to_string());
    let (status, bytes, _headers) = body_bytes(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        set_cookie,
    )
}

#[tokio::test]
async fn password_epoch_enforced_end_to_end() {
    let store = test_store();
    let app = openproxy_server::build_router_with_state(None, Some(store.clone()));

    // First password set (no epoch bump), then require login.
    let (status, payload, _) = call_cookie(
        &app,
        "POST",
        "/api/auth/password",
        None,
        Some(json!({ "newPassword": "first-secret-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    store
        .update_settings(&json!({ "requireLogin": true }))
        .unwrap();

    // Login mints a session carrying the current epoch (0).
    let (status, payload, cookie) = call_cookie(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(json!({ "password": "first-secret-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let cookie = cookie.expect("auth_token cookie");
    let token = cookie
        .strip_prefix("auth_token=")
        .expect("auth_token cookie")
        .to_string();
    let session = openproxy_core::lib_auth::get_dashboard_auth_session(Value::String(token))
        .await
        .unwrap();
    assert_eq!(session["epoch"], json!(0), "{session}");

    let (status, payload, _) =
        call_cookie(&app, "GET", "/api/auth/status", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["authenticated"], json!(true), "{payload}");
    let (status, payload, _) = call_cookie(&app, "GET", "/api/settings", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert!(payload.get("tokenEpoch").is_none(), "{payload}");

    // Rotate via settings PATCH: epoch bumps in the same update,
    // and the response never exposes tokenEpoch.
    let (status, payload, _) = call_cookie(
        &app,
        "PATCH",
        "/api/settings",
        Some(&cookie),
        Some(json!({ "currentPassword": "first-secret-123",
                     "newPassword": "second-secret-456" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert!(payload.get("tokenEpoch").is_none(), "{payload}");
    let settings = store.get_settings().unwrap();
    assert_eq!(
        openproxy_server::auth_extra_routes::current_token_epoch(&settings),
        1
    );

    // The pre-rotation session is dead everywhere: guard + status.
    let (status, _payload, _) =
        call_cookie(&app, "GET", "/api/settings", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, payload, _) =
        call_cookie(&app, "GET", "/api/auth/status", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["authenticated"], json!(false), "{payload}");

    // New login carries epoch 1; a client-supplied tokenEpoch in a
    // settings PATCH is mass-assignment and must be stripped.
    let (status, payload, cookie2) = call_cookie(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(json!({ "password": "second-secret-456" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let cookie2 = cookie2.expect("auth_token cookie");
    let (status, payload, _) = call_cookie(
        &app,
        "PATCH",
        "/api/settings",
        Some(&cookie2),
        Some(json!({ "tokenEpoch": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert!(payload.get("tokenEpoch").is_none(), "{payload}");
    let settings = store.get_settings().unwrap();
    assert_eq!(
        openproxy_server::auth_extra_routes::current_token_epoch(&settings),
        1,
        "client tokenEpoch must not roll the epoch back"
    );
    let (status, _payload, _) =
        call_cookie(&app, "GET", "/api/settings", Some(&cookie2), None).await;
    assert_eq!(status, StatusCode::OK);
}
