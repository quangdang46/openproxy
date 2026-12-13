//! Round-6 worker G: missing oracle routes (devin-settings,
//! codex/import-token, providers/{id}/test-models, GET /v1 + rewrite
//! aliases, /api/shutdown, trae/windsurf oauth proxy + ide-status).
//! Local/mocked only: in-memory store, loopback mock upstream, no
//! real credentials. Routes are registered on a local router with the
//! exact snippets handed to the coordinator for lib.rs, since lib.rs
//! is coordinator-owned.

use std::sync::Arc;

use axum::{
    extract::ConnectInfo,
    http::{Request, StatusCode},
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt as _;

use openproxy_server::{cli_tools_routes, misc_routes, missing_api_routes, oauth_routes, AppState};

fn state_with(store: Arc<openproxy_db::sqlite_store::SqliteStore>) -> AppState {
    AppState {
        store,
        data_dir: None,
    }
}

fn empty_store() -> Arc<openproxy_db::sqlite_store::SqliteStore> {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false}))
        .unwrap();
    store
}

/// The coordinator registration snippets, verbatim.
fn app(state: AppState) -> Router {
    Router::new()
        .route(
            "/api/cli-tools/devin-settings",
            get(cli_tools_routes::devin_settings_get),
        )
        .route(
            "/api/oauth/codex/import-token",
            post(oauth_routes::codex_import_token),
        )
        .route(
            "/api/oauth/trae/start-proxy",
            get(oauth_routes::trae_start_proxy),
        )
        .route(
            "/api/oauth/trae/stop-proxy",
            get(oauth_routes::trae_stop_proxy).post(oauth_routes::trae_stop_proxy),
        )
        .route(
            "/api/oauth/trae/register-session",
            post(oauth_routes::trae_register_session),
        )
        .route(
            "/api/oauth/trae/poll-status",
            get(oauth_routes::trae_poll_status),
        )
        .route(
            "/api/oauth/trae/ide-status",
            get(oauth_routes::trae_ide_status),
        )
        .route(
            "/api/oauth/windsurf/start-proxy",
            get(oauth_routes::windsurf_start_proxy),
        )
        .route(
            "/api/oauth/windsurf/stop-proxy",
            get(oauth_routes::windsurf_stop_proxy).post(oauth_routes::windsurf_stop_proxy),
        )
        .route(
            "/api/oauth/windsurf/register-session",
            post(oauth_routes::windsurf_register_session),
        )
        .route(
            "/api/oauth/windsurf/poll-status",
            get(oauth_routes::windsurf_poll_status),
        )
        .route(
            "/api/oauth/windsurf/ide-status",
            get(oauth_routes::windsurf_ide_status),
        )
        .route(
            "/api/providers/{id}/test-models",
            post(missing_api_routes::provider_test_models_post),
        )
        .route("/api/shutdown", post(misc_routes::shutdown_post))
        .route(
            "/v1",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/v1/v1",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/v1/v1/{*path}",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/codex/{*path}",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/responses",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/systemone",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .with_state(state)
}

async fn call(
    app: &Router,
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

/// Loopback mock upstream: model list + chat completion.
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
                let payload = if text.contains("/models") && text.starts_with("GET") {
                    json!({"data": [{"id": "model-a"}, {"id": "model-b"}]}).to_string()
                } else {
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
                    .to_string()
                };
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

fn b64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[tokio::test]
async fn devin_settings_shape() {
    let app = app(state_with(empty_store()));
    let (status, text) = call(&app, "GET", "/api/cli-tools/devin-settings", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = as_json(&text);
    assert!(body["installed"].is_boolean(), "{body}");
    if body["installed"] == json!(false) {
        assert_eq!(body["installUrl"], json!("https://cli.devin.ai"));
        assert!(body["message"].as_str().unwrap().contains("not installed"));
    } else {
        assert!(body.get("source").is_some(), "{body}");
        assert!(body.get("version").is_some(), "{body}");
    }
    // Oracle route is GET-only.
    let (status, _) = call(
        &app,
        "POST",
        "/api/cli-tools/devin-settings",
        &[],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn codex_import_token_jwt_and_raw() {
    let store = empty_store();
    let app = app(state_with(store.clone()));

    let (status, text) = call(
        &app,
        "POST",
        "/api/oauth/codex/import-token",
        &[],
        Some(json!({}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert_eq!(as_json(&text)["error"], json!("Access token is required"));

    let payload = json!({
        "exp": 1893456000,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct-123",
            "chatgpt_plan_type": "plus",
        },
        "https://api.openai.com/profile": {"email": "user@example.com"},
    });
    let jwt = format!(
        "{}.{}.{}",
        b64url(br#"{"alg":"none"}"#),
        b64url(payload.to_string().as_bytes()),
        b64url(b"sig")
    );
    let (status, text) = call(
        &app,
        "POST",
        "/api/oauth/codex/import-token",
        &[],
        Some(json!({"accessToken": format!("  {jwt}  ")}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = as_json(&text);
    assert_eq!(body["success"], json!(true));
    assert_eq!(body["connection"]["provider"], json!("codex"));
    assert_eq!(body["connection"]["email"], json!("user@example.com"));
    assert_eq!(body["connection"]["name"], json!("user@example.com"));
    assert_eq!(body["connection"]["workspace"], json!("acct-123"));
    assert_eq!(body["connection"]["plan"], json!("plus"));

    let id = body["connection"]["id"].as_str().unwrap().to_string();
    let conn = store
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("connection stored");
    assert_eq!(conn["authType"], json!("access_token"));
    assert_eq!(conn["accessToken"], json!(jwt));
    assert_eq!(
        conn["providerSpecificData"]["authMethod"],
        json!("access_token")
    );
    assert_eq!(conn["providerSpecificData"]["jwtExp"], json!(1893456000));
    assert_eq!(
        conn["providerSpecificData"]["chatgptAccountId"],
        json!("acct-123")
    );

    // Non-JWT raw token still imports with the default name.
    let (status, text) = call(
        &app,
        "POST",
        "/api/oauth/codex/import-token",
        &[],
        Some(json!({"accessToken": "raw-token-abc"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = as_json(&text);
    assert_eq!(body["connection"]["name"], json!("ChatGPT Access Token"));
    assert_eq!(body["connection"]["email"], Value::Null);
    assert_eq!(body["connection"]["workspace"], Value::Null);
}

#[tokio::test]
async fn provider_test_models_compatible_mock() {
    let port = spawn_mock().await;
    let store = empty_store();
    let created = store
        .create_provider_connection(&json!({
            "provider": "openai-compatible-mock",
            "authType": "apikey",
            "name": "mock",
            "apiKey": "test-key",
            "isActive": true,
            "providerSpecificData": {
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                "apiType": "chat",
            },
        }))
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let app = app(state_with(store));

    let (status, text) = call(
        &app,
        "POST",
        "/api/providers/nope/test-models",
        &[],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(as_json(&text)["error"], json!("Connection not found"));

    let (status, text) = call(
        &app,
        "POST",
        &format!("/api/providers/{id}/test-models"),
        &[],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = as_json(&text);
    assert_eq!(body["provider"], json!("openai-compatible-mock"));
    assert_eq!(body["connectionId"], json!(id));
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{body}");
    assert_eq!(results[0]["modelId"], json!("model-a"));
    assert_eq!(results[1]["modelId"], json!("model-b"));
    for r in results {
        assert_eq!(r["ok"], json!(true), "{r}");
        assert!(r["latencyMs"].is_number(), "{r}");
    }
}

#[tokio::test]
async fn provider_test_models_no_models_400() {
    let store = empty_store();
    let created = store
        .create_provider_connection(&json!({
            "provider": "no-such-provider-xyz",
            "authType": "apikey",
            "name": "x",
            "apiKey": "k",
            "isActive": true,
            "providerSpecificData": {},
        }))
        .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let app = app(state_with(store));
    let (status, text) = call(
        &app,
        "POST",
        &format!("/api/providers/{id}/test-models"),
        &[],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert_eq!(
        as_json(&text)["error"],
        json!("No models configured for this provider")
    );
}

#[test]
fn rewrite_alias_table() {
    use missing_api_routes::rewrite_alias_path;
    assert_eq!(rewrite_alias_path("/v1").as_deref(), Some("/v1/models"));
    assert_eq!(rewrite_alias_path("/v1/v1").as_deref(), Some("/v1/models"));
    assert_eq!(
        rewrite_alias_path("/v1/v1/chat/completions").as_deref(),
        Some("/v1/chat/completions")
    );
    assert_eq!(
        rewrite_alias_path("/codex/responses").as_deref(),
        Some("/v1/responses")
    );
    assert_eq!(
        rewrite_alias_path("/responses").as_deref(),
        Some("/v1/responses")
    );
    assert_eq!(
        rewrite_alias_path("/systemone").as_deref(),
        Some("/v1/systemone")
    );
    assert_eq!(rewrite_alias_path("/codex"), None);
    assert_eq!(rewrite_alias_path("/v1/models"), None);
    assert_eq!(rewrite_alias_path("/v1beta"), None);
}

#[tokio::test]
async fn alias_routes_dispatch() {
    let port = spawn_mock().await;
    let store = empty_store();
    store
        .create_provider_connection(&json!({
            "provider": "modal",
            "authType": "apikey",
            "name": "modal-mock",
            "apiKey": "test-key",
            "isActive": true,
            "providerSpecificData": {"baseUrl": format!("http://127.0.0.1:{port}/v1")},
        }))
        .unwrap();
    store
        .create_provider_connection(&json!({
            "provider": "openai-compatible-mock",
            "authType": "apikey",
            "name": "mock",
            "apiKey": "test-key",
            "isActive": true,
            "providerSpecificData": {
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                "apiType": "chat",
            },
        }))
        .unwrap();
    let app = app(state_with(store));

    // GET /v1 == GET /v1/models; OPTIONS mirrors oracle models OPTIONS.
    let (status, text) = call(&app, "GET", "/v1", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(as_json(&text)["object"], json!("list"));
    let (status, _) = call(&app, "OPTIONS", "/v1", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, text) = call(&app, "GET", "/v1/v1/models", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(as_json(&text)["object"], json!("list"));

    // /v1/v1/chat/completions reaches the chat handler.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/v1/chat/completions",
        &[],
        Some(
            json!({
                "model": "openai-compatible-mock/model-a",
                "messages": [{"role": "user", "content": "hi"}],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("hi"), "{text}");

    // Bare /responses and /codex/* reach the responses handler.
    for uri in ["/responses", "/codex/responses", "/v1/v1/responses"] {
        let (status, text) = call(
            &app,
            "POST",
            uri,
            &[],
            Some(json!({"model": "modal/mock-model", "input": "say hi"}).to_string()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{uri} {text}");
        assert_eq!(as_json(&text)["object"], json!("response"), "{uri} {text}");
    }

    // /systemone validation comes from the canonical handler.
    let (status, text) = call(
        &app,
        "POST",
        "/systemone",
        &[],
        Some(json!({"model": "opencode/x"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
}

#[tokio::test]
async fn systemone_alias_remote_requires_api_key() {
    let app = app(state_with(empty_store()));
    // Remote peer, no key: 401 before the canonical handler.
    let req = Request::builder()
        .method("POST")
        .uri("/systemone")
        .header("content-type", "application/json")
        .extension(ConnectInfo(
            "203.0.113.9:5555".parse::<std::net::SocketAddr>().unwrap(),
        ))
        .body(axum::body::Body::from(
            json!({"model": "opencode/x", "state": {}, "questions": {}}).to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn shutdown_gates() {
    // Dry-run so the success path does not exit the test process.
    std::env::set_var("OPENPROXY_SHUTDOWN_DRY_RUN", "1");
    std::env::set_var("SHUTDOWN_SECRET", "test-secret-round6");
    std::env::remove_var("NODE_ENV");
    let app = app(state_with(empty_store()));

    let (status, text) = call(&app, "POST", "/api/shutdown", &[], Some("{}".into())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert_eq!(as_json(&text)["success"], json!(false));

    let (status, text) = call(
        &app,
        "POST",
        "/api/shutdown",
        &[("authorization", "Bearer wrong")],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");

    let (status, text) = call(
        &app,
        "POST",
        "/api/shutdown",
        &[("authorization", "Bearer test-secret-round6")],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(as_json(&text)["message"], json!("Shutting down..."));

    // Production: 403 even with the secret (oracle).
    std::env::set_var("NODE_ENV", "production");
    let (status, text) = call(
        &app,
        "POST",
        "/api/shutdown",
        &[("authorization", "Bearer test-secret-round6")],
        Some("{}".into()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert_eq!(
        as_json(&text)["message"],
        json!("Not allowed in production")
    );

    std::env::remove_var("NODE_ENV");
    std::env::remove_var("SHUTDOWN_SECRET");
    std::env::remove_var("OPENPROXY_SHUTDOWN_DRY_RUN");
}

async fn http_get_raw(url: &str, origin: Option<&str>) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let stripped = url.strip_prefix("http://").unwrap();
    let (host_port, path) = stripped.split_once('/').unwrap();
    let mut stream = tokio::net::TcpStream::connect(host_port).await.unwrap();
    let origin_line = origin
        .map(|o| format!("Origin: {o}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "GET /{path} HTTP/1.1\r\nHost: {host_port}\r\n{origin_line}Connection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

#[tokio::test]
async fn trae_windsurf_proxy_lifecycle() {
    let app = app(state_with(empty_store()));

    for (provider, callback_path) in [
        ("trae", "/callback"),
        ("windsurf", "/windsurf-auth-callback"),
    ] {
        // ide-status shape (installed depends on host).
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/ide-status"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{provider} {text}");
        let body = as_json(&text);
        assert!(body["installed"].is_boolean(), "{body}");
        assert!(body.get("path").is_some(), "{body}");

        // poll-status: missing state 400, unknown state shape.
        let (status, _) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/poll-status"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{provider}");
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/poll-status?state=nope-{provider}"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(as_json(&text)["status"], json!("unknown"));

        // start-proxy binds a dynamic loopback port.
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/start-proxy"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let body = as_json(&text);
        assert_eq!(body["success"], json!(true), "{body}");
        let callback_url = body["callbackUrl"].as_str().unwrap().to_string();
        assert!(
            callback_url.starts_with("http://127.0.0.1:") && callback_url.ends_with(callback_path),
            "{callback_url}"
        );
        // Idempotent while running.
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/start-proxy"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(as_json(&text)["callbackUrl"], json!(callback_url));

        // Callback with no session: failure page, proxy keeps running.
        let (code, page) = http_get_raw(&format!("{callback_url}?state=x"), None).await;
        assert_eq!(code, 200, "{page}");
        assert!(page.contains("No active"), "{page}");

        // Register + poll pending.
        let state = format!("state-{provider}-1");
        let (status, text) = call(
            &app,
            "POST",
            &format!("/api/oauth/{provider}/register-session?state={state}"),
            &[],
            Some("{}".into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(as_json(&text)["success"], json!(true));
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/poll-status?state={state}"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(as_json(&text)["status"], json!("pending"));

        // Cross-origin callback is rejected (login-CSRF guard).
        let (code, page) = http_get_raw(
            &format!("{callback_url}?state={state}"),
            Some("https://attacker.example"),
        )
        .await;
        assert_eq!(code, 403, "{page}");

        // State mismatch: terminal error, poll consumes the session.
        let (code, page) =
            http_get_raw(&format!("{callback_url}?state=wrong-{provider}"), None).await;
        assert_eq!(code, 200, "{page}");
        assert!(page.contains("state mismatch"), "{page}");
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/poll-status?state={state}"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let body = as_json(&text);
        assert_eq!(body["status"], json!("error"), "{body}");
        assert!(
            body["error"].as_str().unwrap().contains("state mismatch"),
            "{body}"
        );
        // Consumed: second poll is unknown.
        let (status, text) = call(
            &app,
            "GET",
            &format!("/api/oauth/{provider}/poll-status?state={state}"),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(as_json(&text)["status"], json!("unknown"));

        // stop-proxy shape (GET and POST).
        for method in ["GET", "POST"] {
            let (status, text) = call(
                &app,
                method,
                &format!("/api/oauth/{provider}/stop-proxy"),
                &[],
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{provider} {method} {text}");
            assert_eq!(as_json(&text)["success"], json!(true));
        }
    }
}
