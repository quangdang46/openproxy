//! Round-2 mocked tests (subagent C): /v1beta Gemini generate/stream,
//! /v1/messages streaming, chat/dedicated search cores, tinyfish
//! fetch parsing, SSRF resolved guard, PXPIPE native sidecar lifecycle,
//! tunnel fake-cloudflared spawn, misc shutdown/update gates.
//! No external network: hand-rolled mock upstream + fake processes.
//! /v1beta routes are unregistered until the coordinator merges
//! C2-routes.txt, so handlers are called directly.

use std::sync::{Arc, Mutex};

use axum::extract::{Json, Path, Query, State};
use serde_json::{json, Value};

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

/// Fake pxpipe native binary: `GET /health` 200 on $PORT.
const FAKE_PXPIPE_SOURCE: &str = r#"
use std::io::{Read, Write};
fn main() {
    let port: u16 = std::env::var("PORT").unwrap().parse().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    }
}
"#;

/// Fake cloudflared: print the quick-tunnel URL to stderr, linger.
const FAKE_CLOUDFLARED_SOURCE: &str = r#"
use std::io::Write;
fn main() {
    writeln!(std::io::stderr(), "https://fake-tunnel.trycloudflare.com").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(30));
}
"#;

struct MockUpstream {
    port: u16,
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
                let text = String::from_utf8_lossy(&raw).into_owned();
                let request_line = text.lines().next().unwrap_or("").to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                bodies
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), body.clone()));
                let (status, content_type, payload) = mock_response(&path, &body);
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

fn mock_response(path: &str, body: &str) -> (u16, &'static str, String) {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let is_stream = parsed
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if path.starts_with("/v1/chat/completions") && is_stream {
        let sse = "data: {\"id\":\"chatcmpl-mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"chatcmpl-mock\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" world\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"chatcmpl-mock\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\ndata: [DONE]\n\n";
        return (200, "text/event-stream", sse.to_string());
    }
    if path.starts_with("/v1/chat/completions") {
        return (
            200,
            "application/json",
            json!({
                "id": "chatcmpl-mock", "object": "chat.completion",
                "model": parsed.get("model").cloned().unwrap_or(json!("mock")),
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hello world"},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5},
            })
            .to_string(),
        );
    }
    // Gemini-native TTS forward target.
    if path.contains(":generateContent") {
        return (
            200,
            "application/json",
            json!({
                "candidates": [{"content": {"parts": [{"inlineData": {"data": "AAAA"}}]},
                                "finishReason": "STOP"}],
            })
            .to_string(),
        );
    }
    (
        404,
        "application/json",
        json!({"error": "not found"}).to_string(),
    )
}

fn test_state(tag: &str, port: u16) -> openproxy_server::AppState {
    let td = std::env::temp_dir().join(format!("op-round2-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&td);
    std::fs::create_dir_all(&td).unwrap();
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap());
    store
        .create_provider_connection(&json!({
            "provider": "openai-compatible-mock", "authType": "apikey",
            "name": "mock", "apiKey": "test-key", "isActive": true,
            "providerSpecificData": {
                "baseUrl": format!("http://127.0.0.1:{port}/v1"), "apiType": "chat",
            },
        }))
        .unwrap();
    store
        .create_provider_connection(&json!({
            "provider": "gemini", "authType": "apikey",
            "name": "gemini-mock", "apiKey": "g-key", "isActive": true,
            "providerSpecificData": {"baseUrl": format!("http://127.0.0.1:{port}")},
        }))
        .unwrap();
    openproxy_server::AppState {
        store,
        data_dir: Some(td),
    }
}

async fn body_text(resp: axum::response::Response) -> (axum::http::StatusCode, String) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn v1beta_generate_and_stream_via_mock() {
    let mock = spawn_mock().await;
    let state = test_state("v1beta", mock.port);
    let body = json!({
        "systemInstruction": {"parts": [{"text": "be brief"}]},
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        "generationConfig": {"maxOutputTokens": 64, "temperature": 0.5},
    });
    let resp = openproxy_server::v1_extra_routes::v1beta_models_post(
        State(state.clone()),
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Path("openai-compatible-mock/gpt-4o-mini:generateContent".to_string()),
        Query(Default::default()),
        Json(body.clone()),
    )
    .await;
    let (status, text) = body_text(resp).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["candidates"][0]["content"]["parts"][0]["text"], "Hello world",
        "{text}"
    );
    assert_eq!(v["candidates"][0]["finishReason"], "STOP");
    assert_eq!(v["usageMetadata"]["totalTokenCount"], 5);
    // Upstream saw converted internal body. Scoped so the MutexGuard
    // is dropped before the next await below.
    {
        let bodies = mock.last_bodies.lock().unwrap();
        let (_, sent) = bodies.last().unwrap();
        let sent: Value = serde_json::from_str(sent).unwrap();
        assert_eq!(sent["messages"][0]["role"], "system");
        assert_eq!(sent["max_tokens"], 64);
    }

    let resp = openproxy_server::v1_extra_routes::v1beta_models_post(
        State(state.clone()),
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Path("openai-compatible-mock/gpt-4o-mini:streamGenerateContent".to_string()),
        Query(Default::default()),
        Json(body),
    )
    .await;
    let (status, text) = body_text(resp).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    assert!(text.contains("\"text\":\"Hello\""), "{text}");
    assert!(text.contains("\"text\":\" world\""), "{text}");
    assert!(text.contains("\"finishReason\":\"STOP\""), "{text}");
    assert!(!text.contains("[DONE]"), "{text}");
}

#[tokio::test]
async fn v1beta_models_list_and_tts_native_forward() {
    let mock = spawn_mock().await;
    let state = test_state("v1beta-tts", mock.port);
    let (status, text) =
        body_text(openproxy_server::v1_extra_routes::v1beta_models_get().await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert!(
        v["models"].as_array().is_some_and(|m| !m.is_empty()),
        "{text}"
    );

    // AUDIO modality -> Gemini-native forward to the mock base.
    let resp = openproxy_server::v1_extra_routes::v1beta_models_post(
        State(state),
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Path("gemini-2.5-flash-preview-tts:generateContent".to_string()),
        Query(Default::default()),
        Json(json!({
            "contents": [{"role": "user", "parts": [{"text": "say hi"}]}],
            "generationConfig": {"responseModalities": ["AUDIO"]},
        })),
    )
    .await;
    let (status, text) = body_text(resp).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    assert!(text.contains("inlineData"), "{text}");
    let bodies = mock.last_bodies.lock().unwrap();
    assert!(
        bodies
            .iter()
            .any(|(p, _)| p.contains("gemini-2.5-flash-preview-tts:generateContent")),
        "{bodies:?}"
    );
}

#[tokio::test]
async fn messages_stream_claude_sse_via_mock() {
    let mock = spawn_mock().await;
    let state = test_state("messages", mock.port);
    let resp = openproxy_server::v1_extra_routes::messages_post(
        State(state),
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Json(json!({
            "model": "openai-compatible-mock/gpt-4o-mini",
            "max_tokens": 64, "stream": true,
            "messages": [{"role": "user", "content": "hi"}],
        })),
    )
    .await;
    let (status, text) = body_text(resp).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    assert!(text.contains("event: message_start"), "{text}");
    assert!(text.contains("event: content_block_delta"), "{text}");
    assert!(text.contains("\"text\":\"Hello\""), "{text}");
    assert!(text.contains("event: message_delta"), "{text}");
    assert!(text.contains("\"stop_reason\":\"end_turn\""), "{text}");
    assert!(text.contains("event: message_stop"), "{text}");
}

#[tokio::test]
async fn ssrf_resolved_guard_blocks_private_dns() {
    use openproxy_server::v1_extra_routes::assert_public_url_resolved_with;
    let blocked = assert_public_url_resolved_with("https://evil.example.com/x", |_host| async {
        Ok(vec!["127.0.0.1".parse().unwrap()])
    })
    .await;
    assert!(blocked.is_err(), "{blocked:?}");
    let ok = assert_public_url_resolved_with("https://example.com/x", |_host| async {
        Ok(vec!["93.184.216.34".parse().unwrap()])
    })
    .await;
    assert!(ok.is_ok(), "{ok:?}");
    // Literal private IP blocked without DNS.
    let literal = assert_public_url_resolved_with(
        "http://169.254.169.254/latest/meta-data/",
        |_host| async { Ok(vec![]) },
    )
    .await;
    assert!(literal.is_err());
}

#[tokio::test]
async fn pxpipe_sidecar_lifecycle_with_fake_native_binary() {
    // Round 3 (C3): native binary sidecar, no Node/npm. Fake
    // binary is compiled from FAKE_PXPIPE_SOURCE (cross-platform;
    // same pattern as gateway pxpipe_sidecar_tests).
    let mock = spawn_mock().await;
    let state = test_state("pxpipe", mock.port);
    let data_dir = state.data_dir.clone().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    state
        .store
        .update_settings(&json!({"pxpipePort": port}))
        .unwrap();
    let bin_dir = data_dir.join("pxpipe").join("bin");
    compile_fake_bin(&bin_dir, "pxpipe", FAKE_PXPIPE_SOURCE);

    let (status, text) =
        body_text(openproxy_server::pxpipe_routes::health_post(State(state.clone())).await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["healthy"], true, "{text}");

    let (status, text) =
        body_text(openproxy_server::pxpipe_routes::start_post(State(state.clone())).await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["running"], true, "{text}");
    assert_eq!(v["mode"], "native-binary", "{text}");
    assert_eq!(v["npmAvailable"], false, "{text}");
    assert!(v["loadedAt"].is_number(), "{text}");

    let (status, text) =
        body_text(openproxy_server::pxpipe_routes::restart_post(State(state.clone())).await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");

    let (status, text) =
        body_text(openproxy_server::pxpipe_routes::stop_post(State(state.clone())).await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["stopped"], true, "{text}");
    assert_eq!(v["running"], false, "{text}");
}

#[tokio::test]
async fn tunnel_enable_disable_with_fake_cloudflared() {
    let mock = spawn_mock().await;
    let state = test_state("tunnel", mock.port);
    let data_dir = state.data_dir.clone().unwrap();
    let bin_dir = data_dir.join("bin");
    compile_fake_bin(&bin_dir, "cloudflared", FAKE_CLOUDFLARED_SOURCE);
    let (status, text) =
        body_text(openproxy_server::tunnel_routes::enable_post(State(state.clone())).await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["tunnelUrl"], "https://fake-tunnel.trycloudflare.com",
        "{text}"
    );

    let (status, text) =
        body_text(openproxy_server::tunnel_routes::disable_post(State(state.clone())).await).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
}

#[tokio::test]
async fn misc_shutdown_and_update_gates_dry_run() {
    // Dry-run so nothing exits/spawns; gates still exercised.
    std::env::set_var("OPENPROXY_SHUTDOWN_DRY_RUN", "1");
    std::env::remove_var("NODE_ENV");
    std::env::remove_var("SHUTDOWN_SECRET");
    let mock = spawn_mock().await;
    let state = test_state("misc", mock.port);
    // Dashboard shutdown: no secret -> 401 (oracle).
    let (status, _) = body_text(
        openproxy_server::misc_routes::dashboard_shutdown_post(
            State(state.clone()),
            axum::http::HeaderMap::new(),
        )
        .await,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    // Version shutdown: ungated (oracle), dry-run exit.
    let (status, text) =
        body_text(openproxy_server::misc_routes::version_shutdown_post(State(state.clone())).await)
            .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    // Update apply: non-production -> 403 (oracle).
    let (status, text) =
        body_text(openproxy_server::misc_routes::version_update_post(State(state)).await).await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{text}");
    std::env::remove_var("OPENPROXY_SHUTDOWN_DRY_RUN");
}
