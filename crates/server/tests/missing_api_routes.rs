//! Integration tests for subagent B's missing `/api` families.
//!
//! These tests exercise only handlers that do not touch real upstream APIs:
//! no-connection TTS paths return 400, MITM start/stop run the real
//! lifecycle (runtime privilege/server errors, never 501), OIDC/SAML
//! redirect shapes are checked without a configured IdP, and the
//! quota tick runs with no opted-in accounts (no network).
//! Live-network paths (cowork MCP registry fetch, edge-TTS fetch, headroom
//! proxy) are intentionally NOT tested here.

use tower::ServiceExt;

/// Same setup as `smoke.rs::open_app`: `requireLogin=false` so the guard
/// does not 401 the routes under test.
async fn open_app() -> axum::Router {
    let app = openproxy_server::build_router(None);
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"requireLogin":false}"#),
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
                    .body(axum::body::Body::from(r#"{"requireLogin":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    } else {
        assert_eq!(status, axum::http::StatusCode::OK, "setup flip: {text}");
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

async fn call_raw(
    app: &axum::Router,
    method: &str,
    uri: &str,
) -> (axum::http::StatusCode, axum::http::HeaderMap, String) {
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn mitm_config_reports_disabled_by_default() {
    let app = open_app().await;
    let (status, text) = call(&app, "GET", "/api/mitm-config", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v.get("enabled"), Some(&serde_json::Value::Bool(false)));
    assert_eq!(v.get("port"), Some(&serde_json::json!(443)));
}

#[tokio::test]
async fn mitm_start_stop_real_lifecycle_not_501() {
    let app = open_app().await;
    // Start generates the Root CA, probes port 443 and spawns the
    // oracle server.js when present; in the test environment it
    // legitimately ends in a runtime error (privilege / server.js
    // absent) or, as root with the repo present, actually running.
    let (status, text) = call(&app, "POST", "/api/mitm/start", None).await;
    assert_ne!(status, axum::http::StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(
        matches!(status.as_u16(), 200 | 403 | 409 | 500),
        "{status} {text}"
    );
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(
        v.get("instructions").is_some() || v.get("running").is_some(),
        "{text}"
    );
    // Stop always succeeds with oracle shape (also cleans up if the
    // start above really spawned the proxy).
    let (status, text) = call(&app, "POST", "/api/mitm/stop", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v.get("running"), Some(&serde_json::Value::Bool(false)));
    assert_eq!(v.get("pid"), Some(&serde_json::Value::Null));
}

#[tokio::test]
async fn observability_logs_empty_shape() {
    let app = open_app().await;
    let (status, text) = call(&app, "GET", "/api/observability/logs", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v.get("logs"), Some(&serde_json::json!([])));
}

#[tokio::test]
async fn quota_tick_wired_no_opted_in_accounts() {
    let app = open_app().await;
    let (status, text) = call(&app, "POST", "/api/quota/auto-ping/tick", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v.get("success"), Some(&serde_json::Value::Bool(true)));
    assert_eq!(v.get("warmPing"), Some(&serde_json::json!("wired")));
    assert_eq!(v.get("ticked"), Some(&serde_json::json!([])));
}

#[tokio::test]
async fn tts_provider_voices_400_without_connection() {
    let app = open_app().await;
    for path in [
        "/api/media-providers/tts/deepgram/voices",
        "/api/media-providers/tts/elevenlabs/voices",
        "/api/media-providers/tts/inworld/voices",
        "/api/media-providers/tts/minimax/voices",
    ] {
        let (status, text) = call(&app, "GET", path, None).await;
        assert_eq!(
            status,
            axum::http::StatusCode::BAD_REQUEST,
            "{path}: {text}"
        );
    }
}

#[tokio::test]
async fn tts_generic_unknown_provider_400() {
    let app = open_app().await;
    let (status, _) = call(
        &app,
        "GET",
        "/api/media-providers/tts/voices?provider=nope",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tts_generic_local_device_empty() {
    let app = open_app().await;
    let (status, text) = call(
        &app,
        "GET",
        "/api/media-providers/tts/voices?provider=local-device",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v.get("voices"), Some(&serde_json::json!([])));
}

#[tokio::test]
async fn translator_log_stream_init_frame() {
    use futures_util::StreamExt;
    let app = open_app().await;
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/api/translator/console-logs/stream")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    assert!(resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("text/event-stream"));
    // The stream stays open forever (keepalive); read only the first frame.
    let mut stream = resp.into_body().into_data_stream();
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
        .await
        .expect("first SSE frame within 10s")
        .expect("stream yields a frame")
        .expect("frame bytes");
    let text = String::from_utf8_lossy(&first).into_owned();
    assert!(text.contains(r#"{"type":"init","logs":[]}"#), "{text}");
}

#[tokio::test]
async fn oauth_start_proxy_validation_then_wired() {
    let app = open_app().await;
    let (status, _) = call(&app, "GET", "/api/oauth/codex/start-proxy", None).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "GET",
        "/api/oauth/codex/start-proxy?app_port=1234",
        None,
    )
    .await;
    // Round-2 OAuth implementation: no longer 501.
    assert_ne!(status, axum::http::StatusCode::NOT_IMPLEMENTED);
    let (status, _) = call(&app, "GET", "/api/oauth/xai/start-proxy", None).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "GET",
        "/api/oauth/xai/start-proxy?app_port=1234",
        None,
    )
    .await;
    // Round-2 OAuth implementation: no longer 501.
    assert_ne!(status, axum::http::StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn oauth_zed_authorize_validation_then_wired() {
    let app = open_app().await;
    let (status, _) = call(&app, "GET", "/api/oauth/zed/authorize", None).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "GET",
        "/api/oauth/zed/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A1234%2Fcallback",
        None,
    )
    .await;
    // Round-2 OAuth implementation: no longer 501.
    assert_ne!(status, axum::http::StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn oidc_login_redirects_when_not_configured() {
    let app = open_app().await;
    let (status, headers, _) = call_raw(&app, "GET", "/api/auth/oidc/login").await;
    assert_eq!(status, axum::http::StatusCode::FOUND);
    let loc = headers
        .get(axum::http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(loc.contains("/login?error=oidc_not_configured"), "{loc}");
}

#[tokio::test]
async fn saml_start_redirects_when_not_configured() {
    let app = open_app().await;
    let (status, headers, _) = call_raw(&app, "GET", "/api/auth/saml/start").await;
    assert_eq!(status, axum::http::StatusCode::FOUND);
    let loc = headers
        .get(axum::http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(loc.contains("/login?error=saml_not_configured"), "{loc}");
}

#[tokio::test]
async fn saml_metadata_returns_sp_xml() {
    let app = open_app().await;
    let (status, headers, text) = call_raw(&app, "GET", "/api/auth/saml/metadata").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    assert!(headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("application/xml"));
    assert!(text.contains("EntityDescriptor"), "{text}");
    assert!(text.contains("AssertionConsumerService"), "{text}");
}

#[tokio::test]
async fn cli_tools_settings_get_shapes() {
    let app = open_app().await;
    for path in [
        "/api/cli-tools/codewhale-settings",
        "/api/cli-tools/crush-settings",
        "/api/cli-tools/deepseek-tui-settings",
        "/api/cli-tools/forge-settings",
        "/api/cli-tools/grok-build-settings",
        "/api/cli-tools/hermes-settings",
        "/api/cli-tools/omp-settings",
        "/api/cli-tools/pi-settings",
        "/api/cli-tools/smelt-settings",
    ] {
        let (status, text) = call(&app, "GET", path, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{path}: {text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(v.get("installed").is_some(), "{path}: {text}");
    }
    let (status, text) = call(&app, "GET", "/api/cli-tools/cowork-settings", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
}

#[tokio::test]
async fn cowork_mcp_tools_requires_url() {
    let app = open_app().await;
    let (status, _) = call(&app, "POST", "/api/cli-tools/cowork-mcp-tools", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
}
