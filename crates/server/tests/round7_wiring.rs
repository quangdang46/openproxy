//! Round-7 server wiring (merge F: A gemini/muse DOM + chatgpt
//! images + muse video, B cursor AgentService dispatch + devin
//! MCP body/subcommand seam + local-device voices).
//!
//! Loopback mocks / fixtures only: in-memory store, fixture
//! cookies, `psd.pageUrl` on the mock (never gemini.google.com /
//! muse.ai), cursor `agentEndpoint` on a closed loopback port or
//! legacy-shaped requests (never agent.api5.cursor.sh). DOM tests
//! accept 503 (no browser binary on the host) or a DOM
//! timeout/blocker status (browser present, mock page is not a
//! real thread) — the wiring claim is "never 501", plus the
//! pre-browser validation statuses (400/401) which are exact.

use std::sync::{Arc, Mutex};

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------------------
// Compiled fake binaries (cross-platform fixtures)
// ---------------------------------------------------------------------------
//
// These fixtures were `#!/bin/sh` scripts: spawnable on unix, but
// Windows CreateProcess rejects them (os error 193). Each fake is
// now a tiny Rust program compiled with rustc at test time — a real
// native executable (`devin.exe` etc. on Windows) speaking the same
// protocol. Duplicated per integration-test file (they cannot share
// a module without a dev-dependency); keep in sync with
// crates/providers/src/test_fake_bin.rs.

fn rustc_path() -> std::path::PathBuf {
    if let Ok(rustc) = std::env::var("RUSTC") {
        if !rustc.trim().is_empty() {
            return std::path::PathBuf::from(rustc.trim());
        }
    }
    let exe = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(var) {
            if home.is_empty() {
                continue;
            }
            let candidate = std::path::PathBuf::from(home)
                .join(".cargo")
                .join("bin")
                .join(&exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    std::path::PathBuf::from(exe)
}

/// Compile `source` into `dir/{name}{EXE_SUFFIX}`; return its path.
fn compile_fake_bin(dir: &std::path::Path, name: &str, source: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let src = dir.join(format!("{name}-fake.rs"));
    std::fs::write(&src, source).unwrap();
    let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let rustc = rustc_path();
    let out = std::process::Command::new(&rustc)
        .args(["--edition=2021", "-C", "opt-level=0", "-C", "debuginfo=0"])
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap_or_else(|e| panic!("spawn {} to build fake {name}: {e}", rustc.display()));
    assert!(
        out.status.success(),
        "rustc failed building fake {name}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}

// ---------------------------------------------------------------------------
// Loopback mock (method/path/headers/body recorded, extra headers)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Recorded {
    path: String,
    body: Vec<u8>,
}

impl Recorded {
    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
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
    fn saw(&self, needle: &str) -> bool {
        self.seen()
            .iter()
            .any(|r| r.path.contains(needle) || r.body_text().contains(needle))
    }
}

type Handler =
    dyn Fn(&Recorded) -> (u16, &'static str, Vec<u8>, Vec<(String, String)>) + Send + Sync;

fn spawn_mock<F>(handler: F) -> Mock
where
    F: Fn(&Recorded) -> (u16, &'static str, Vec<u8>, Vec<(String, String)>) + Send + Sync + 'static,
{
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_thread = seen.clone();
    let handler: Arc<Handler> = Arc::new(handler);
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
                let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
                let _method = parts.next();
                let recorded = Recorded {
                    path: parts.next().unwrap_or_default().to_string(),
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

fn reply(
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
) -> (u16, &'static str, Vec<u8>, Vec<(String, String)>) {
    (status, content_type, body, Vec::new())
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

fn add_conn(store: &Store, provider: &str, key: &str, psd: Value) {
    store
        .create_provider_connection(&json!({
            "provider": provider,
            "authType": "apikey",
            "name": format!("{provider}-fixture"),
            "apiKey": key,
            "isActive": true,
            "priority": 1,
            "providerSpecificData": psd,
        }))
        .unwrap();
}

fn make_app(store: Store) -> axum::Router {
    openproxy_server::build_router_with_state(None, Some(store))
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            value.to_string().into_bytes()
        }
        None => Vec::new(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(axum::body::Body::from(payload)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn chat(app: &axum::Router, model: &str) -> (StatusCode, String) {
    call(
        app,
        "POST",
        "/v1/chat/completions",
        Some(json!({
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false,
        })),
    )
    .await
}

/// DOM transport reached the browser layer: success, or an honest
/// browser/DOM failure — but never the old precise-501.
fn assert_dom_wired(status: StatusCode, text: &str, what: &str) {
    assert_ne!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "{what} must be wired, not precise-501: {text}"
    );
    assert!(
        matches!(
            status,
            StatusCode::OK
                | StatusCode::INTERNAL_SERVER_ERROR
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        ),
        "{what} unexpected status {status}: {text}"
    );
}

fn dom_psd(mock: &Mock, page: &str) -> Value {
    json!({
        "baseUrl": mock.base(),
        "pageUrl": format!("{}{page}", mock.base()),
        "domPollIntervalMs": 50,
        "domTimeoutMs": 1500,
        "pollIntervalMs": 1,
    })
}

// ---------------------------------------------------------------------------
// A: gemini-web / muse-web DOM chat
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gemini_muse_chat_validation_before_browser() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/api/session") {
            return (
                200,
                "application/json",
                br#"{"status":"assigned","vm_id":"vm1","vm_state":"RUNNING"}"#.to_vec(),
                vec![(
                    "set-cookie".to_string(),
                    "hatch_gw=newgw; Path=/".to_string(),
                )],
            );
        }
        reply(
            200,
            "text/html",
            b"<html><body>fixture</body></html>".to_vec(),
        )
    });
    let store = test_store();
    // Cookie present: unadvertised gemini mode -> 400
    // unsupported_control_for_provider (exact, pre-browser).
    add_conn(
        &store,
        "gemini-web",
        "__Secure-1PSID=fixture",
        dom_psd(&mock, "/app"),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "gemini-web/test-model").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("unsupported_control_for_provider"), "{text}");

    // No cookie stored: precheck 401 before any browser/renewal
    // (the rotation driver surfaces a single-account 401 as its
    // 503 account-lock message, naming the transport error).
    let store = test_store();
    add_conn(&store, "gemini-web", "", dom_psd(&mock, "/app"));
    add_conn(&store, "muse-web", "", dom_psd(&mock, "/thread/new"));
    let app = make_app(store);

    let (status, text) = chat(&app, "gemini-web/gemini-3.1-pro").await;
    assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(text.contains("Missing Gemini cookies"), "{text}");

    let (status, text) = chat(&app, "muse-web/test-model").await;
    assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(text.contains("Missing muse.ai cookies"), "{text}");
    assert!(!mock.saw("/api/session"), "precheck must precede renewal");
}

#[tokio::test]
async fn gemini_muse_chat_dom_lease_wired() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/api/session") {
            return (
                200,
                "application/json",
                br#"{"status":"assigned","vm_id":"vm1","vm_state":"RUNNING"}"#.to_vec(),
                vec![(
                    "set-cookie".to_string(),
                    "hatch_gw=newgw; Path=/".to_string(),
                )],
            );
        }
        reply(
            200,
            "text/html",
            b"<html><body>fixture</body></html>".to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "gemini-web",
        "__Secure-1PSID=fixture",
        dom_psd(&mock, "/app"),
    );
    add_conn(
        &store,
        "muse-web",
        "hatch_sess=abc; hatch_gw=old",
        dom_psd(&mock, "/thread/new"),
    );
    let app = make_app(store.clone());

    let (status, text) = chat(&app, "gemini-web/gemini-3.1-pro").await;
    assert_dom_wired(status, &text, "gemini-web chat");

    let (status, text) = chat(&app, "muse-web/test-model").await;
    assert_dom_wired(status, &text, "muse-web chat");
    if status != StatusCode::SERVICE_UNAVAILABLE {
        // Browser present: renewal ran against the mock base and
        // the rotated cookie persisted.
        assert!(mock.saw("/api/session"), "muse renewal should hit mock");
        let conns = store
            .get_provider_connections(Some("muse-web"), None)
            .unwrap();
        let key = conns[0]["apiKey"].as_str().unwrap_or_default();
        assert!(
            key.contains("hatch_gw=newgw"),
            "rotated cookie persisted: {key}"
        );
    }
}

// ---------------------------------------------------------------------------
// A: images (chatgpt picture_v2 success, gemini/muse DOM) + muse video
// ---------------------------------------------------------------------------

#[tokio::test]
async fn chatgpt_web_image_wired_picture_v2() {
    let conv_id = "123e4567-e89b-12d3-a456-426614174000";
    // Download URL is filled in after the mock starts; use a
    // placeholder replaced via a second mock for the image bytes.
    let download = spawn_mock(|_req| reply(200, "image/png", b"\x89PNG-fake".to_vec()));
    let download_base = download.base();
    let mock = spawn_mock(move |req| {
        let path = req.path.as_str();
        if path.contains("/api/auth/session") {
            return reply(
                200,
                "application/json",
                br#"{"accessToken":"fixture-access"}"#.to_vec(),
            );
        }
        if path.contains("/sentinel/chat-requirements/prepare") {
            return reply(
                200,
                "application/json",
                br#"{"prepare_token":"prep1"}"#.to_vec(),
            );
        }
        if path.contains("/sentinel/chat-requirements") {
            return reply(
                200,
                "application/json",
                br#"{"token":"req1","proofofwork":{"required":true,"seed":"seed","difficulty":"f"}}"#
                    .to_vec(),
            );
        }
        if path.contains("/backend-api/f/conversation/prepare") {
            return reply(
                200,
                "application/json",
                br#"{"conduit_token":"cond1"}"#.to_vec(),
            );
        }
        if path.contains("/backend-api/f/conversation") {
            let sse = format!(
                "data: {{\"conversation_id\":\"{conv_id}\",\"asset\":\"sediment://sed1\"}}\n\n"
            );
            return reply(200, "text/event-stream", sse.into_bytes());
        }
        if path.contains("/attachment/sed1/download") {
            return reply(
                200,
                "application/json",
                format!(r#"{{"download_url":"{download_base}/dl/img.png"}}"#).into_bytes(),
            );
        }
        reply(404, "application/json", b"{}".to_vec())
    });
    let store = test_store();
    add_conn(
        &store,
        "chatgpt-web",
        "__Secure-next-auth.session-token=fixture",
        json!({"baseUrl": mock.base(), "pollIntervalMs": 1}),
    );
    let app = make_app(store);
    let (status, text) = call(
        &app,
        "POST",
        "/v1/images/generations",
        Some(json!({"model": "chatgpt-web/test-model", "prompt": "a cat"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("b64_json"), "{text}");
    assert!(mock.saw("picture_v2"), "picture_v2 flow should run");
}

#[tokio::test]
async fn gemini_muse_images_and_muse_video_wired() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/api/session") {
            return (
                200,
                "application/json",
                br#"{"status":"assigned","vm_id":"vm1","vm_state":"RUNNING"}"#.to_vec(),
                vec![(
                    "set-cookie".to_string(),
                    "hatch_gw=newgw; Path=/".to_string(),
                )],
            );
        }
        reply(
            200,
            "text/html",
            b"<html><body>fixture</body></html>".to_vec(),
        )
    });
    let store = test_store();
    add_conn(
        &store,
        "gemini-web",
        "__Secure-1PSID=fixture",
        dom_psd(&mock, "/app"),
    );
    add_conn(
        &store,
        "muse-web",
        "hatch_sess=abc; hatch_gw=old",
        dom_psd(&mock, "/thread/new"),
    );
    let app = make_app(store);

    for model in ["gemini-web/test-model", "muse-web/test-model"] {
        let (status, text) = call(
            &app,
            "POST",
            "/v1/images/generations",
            Some(json!({"model": model, "prompt": "a cat"})),
        )
        .await;
        assert_dom_wired(status, &text, &format!("{model} images"));
    }

    // Muse video create goes through the rotation loop into the
    // DOM media arm (no 501 pre-block).
    let (status, text) = call(
        &app,
        "POST",
        "/v1/videos/generations",
        Some(json!({"model": "muse-web/test-model", "prompt": "a cat"})),
    )
    .await;
    assert_dom_wired(status, &text, "muse-web video create");

    // Muse video poll: synchronous completion 400 like
    // grok/uc/veo, not the old 501.
    let (status, text) = call(&app, "GET", "/v1/videos/some-id?provider=muse-web", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("synchronously"), "{text}");
}

// ---------------------------------------------------------------------------
// B: cursor dispatch (agent seam, strict proxy, legacy shape)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cursor_agent_dispatch_strict_proxy_and_legacy() {
    // Legacy Connect mock (StreamUnifiedChatWithTools frame).
    let mock = spawn_mock(|req| {
        if req.path.contains("StreamUnifiedChatWithTools") {
            let text = b"mock reply";
            let mut inner = vec![0x0A, text.len() as u8];
            inner.extend_from_slice(text);
            let mut payload = vec![0x12, inner.len() as u8];
            payload.extend_from_slice(&inner);
            let mut frame = vec![0u8];
            frame.extend((payload.len() as u32).to_be_bytes());
            frame.extend_from_slice(&payload);
            return reply(200, "application/connect+proto", frame);
        }
        reply(404, "application/json", b"{}".to_vec())
    });

    // 1) Strict proxy intended -> agent transport fails closed
    //    (502, no direct connection, legacy mock untouched).
    let store = test_store();
    add_conn(
        &store,
        "cursor",
        "fixture-token",
        json!({
            "baseUrl": mock.base(),
            "machineId": "fixture-machine",
            "strictProxy": true,
            "connectionProxyEnabled": true,
            "connectionProxyUrl": "http://127.0.0.1:9",
        }),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "cursor/test-model").await;
    assert!(
        matches!(
            status,
            StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE
        ),
        "{status}: {text}"
    );
    assert!(text.contains("strict proxy"), "{text}");
    assert!(!mock.saw("StreamUnifiedChatWithTools"));

    // 2) agentEndpoint seam: all-text request routes to the agent
    //    endpoint (closed loopback port -> AgentService 502),
    //    not the legacy mock.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    };
    let store = test_store();
    add_conn(
        &store,
        "cursor",
        "fixture-token",
        json!({
            "baseUrl": mock.base(),
            "machineId": "fixture-machine",
            "agentEndpoint": format!("http://127.0.0.1:{closed}"),
        }),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "cursor/test-model").await;
    assert!(
        matches!(
            status,
            StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE
        ),
        "{status}: {text}"
    );
    assert!(text.contains("AgentService"), "{text}");
    assert!(!mock.saw("StreamUnifiedChatWithTools"));

    // 3) Non-agent-capable (image part) request keeps the legacy
    //    Connect path against the baseUrl mock (fresh store: the
    //    agent failure above account-locked the previous one).
    let store = test_store();
    add_conn(
        &store,
        "cursor",
        "fixture-token",
        json!({"baseUrl": mock.base(), "machineId": "fixture-machine"}),
    );
    let app = make_app(store);
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(json!({
            "model": "cursor/test-model",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "hi"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
            ]}],
            "stream": false,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(mock.saw("StreamUnifiedChatWithTools"));
}

// ---------------------------------------------------------------------------
// B: devin full-body (client tools reach the MCP bridge config)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn devin_tools_body_reaches_mcp_bridge_config() {
    let dir = std::env::temp_dir().join(format!("round7-devin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let capture = dir.join("capture.txt");
    // Compiled fake devin: capture the MCP config devin would spawn
    // clientTools from, then speak ACP ("mock reply").
    let source = FAKE_DEVIN_CAPTURE_SOURCE.replace(
        "__CAPTURE_PATH__",
        &format!("{:?}", capture.to_string_lossy()),
    );
    let script = compile_fake_bin(&dir, "devin", &source);

    let store = test_store();
    add_conn(
        &store,
        "devin-cli",
        "fixture-key",
        json!({"devinBin": script.to_string_lossy(), "devinArgs": ["acp"]}),
    );
    let app = make_app(store);
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(json!({
            "model": "devin-cli/test-model",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "fixture_tool",
                    "description": "fixture",
                    "parameters": {"type": "object", "properties": {}},
                },
            }],
            "stream": false,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let captured = std::fs::read_to_string(&capture).unwrap_or_default();
    assert!(
        captured.contains("clientTools"),
        "MCP config should declare clientTools: {captured}"
    );
    assert!(
        captured.contains("devin-client-tools-mcp"),
        "MCP config should spawn this binary's bridge subcommand: {captured}"
    );
}

// ---------------------------------------------------------------------------
// B: local-device voices route
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_device_voices_route_shape() {
    let store = test_store();
    let app = make_app(store);
    let (status, text) = call(
        &app,
        "GET",
        "/api/media-providers/tts/voices?provider=local-device",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let value: Value = serde_json::from_str(&text).unwrap();
    let voices = value["voices"].as_array().expect("voices array");
    assert!(value["languages"].is_array(), "{text}");
    assert!(value["byLang"].is_object(), "{text}");
    // Empty when no host synthesizer voices exist (e.g. Linux
    // without espeak); every listed voice carries the edge-tts
    // shape.
    for voice in voices {
        for field in ["id", "name", "locale", "lang", "country", "gender"] {
            assert!(voice.get(field).is_some(), "voice missing {field}: {voice}");
        }
    }
}

/// Fake devin capturing `$XDG_CONFIG_HOME/devin/config.json` to
/// `__CAPTURE_PATH__` (a Rust string literal), then ACP with a
/// single "mock reply" chunk.
const FAKE_DEVIN_CAPTURE_SOURCE: &str = r##"
use std::io::{BufRead, Write};
fn main() {
    let capture = __CAPTURE_PATH__;
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(xdg) if !xdg.is_empty() => {
            let config = std::path::PathBuf::from(xdg).join("devin").join("config.json");
            let text = std::fs::read_to_string(&config).unwrap_or_else(|_| "no-config".to_string());
            let _ = std::fs::write(capture, text);
        }
        _ => {
            let _ = std::fs::write(capture, "no-xdg");
        }
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.contains(r#""method":"initialize""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"0.3"}}"#).unwrap();
        } else if line.contains(r#""method":"session/new""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#).unwrap();
        } else if line.contains(r#""method":"session/prompt""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"mock reply"}}}}"#).unwrap();
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#).unwrap();
        }
        stdout.flush().unwrap();
    }
}
"##;
