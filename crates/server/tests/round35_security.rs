//! Round 35 security sweep: CORS preflight, security headers,
//! SSE/WebSocket auth surface, forwarded-header trust, CSRF
//! (Sec-Fetch-Site). Mocked/local only: in-memory store, no
//! network, no real credentials.
//!
//! Remote requests are simulated two ways (see round7_security):
//! `x-9r-via-proxy: 1` makes the guard treat the caller as
//! non-local, and a `ConnectInfo` extension sets the socket peer
//! for forwarded-header trust checks (oneshot otherwise looks
//! like a loopback peer, i.e. a local tunnel/proxy hop).

use std::sync::Arc;

use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt as _;

fn test_app_with(require_login: bool) -> axum::Router {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            "requireLogin": require_login,
            "requireApiKey": true,
        }))
        .unwrap();
    openproxy_server::build_router_with_state(None, Some(store))
}

fn test_app() -> axum::Router {
    test_app_with(true)
}

/// Simulate a remote TCP peer (oneshot otherwise looks loopback).
fn with_peer(app: axum::Router, ip: &str) -> axum::Router {
    let addr: std::net::SocketAddr = format!("{ip}:43210").parse().unwrap();
    app.layer(axum::Extension(axum::extract::ConnectInfo(addr)))
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(payload) => {
            builder = builder.header("content-type", "application/json");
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

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

const REMOTE: &[(&str, &str)] = &[("x-9r-via-proxy", "1")];

// ---------------------------------------------------------------------------
// Security headers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_headers_on_api_guard_rejection_and_html() {
    let app = test_app();
    // Public API JSON: nosniff + referrer, no frame header needed
    // (not HTML), no credentialed CORS ever.
    let (status, headers, _) = call(&app, "GET", "/api/health", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(&headers, "referrer-policy"), Some("same-origin"));
    assert!(header(&headers, "x-frame-options").is_none());
    assert!(header(&headers, "access-control-allow-credentials").is_none());

    // Guard rejection (remote, unauthenticated) carries them too:
    // the middleware wraps the guard.
    let (status, headers, _) = call(&app, "GET", "/api/settings", REMOTE, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(&headers, "referrer-policy"), Some("same-origin"));

    // Dashboard HTML: clickjacking protection. Same-origin framing
    // (headroom dashboard iframe) stays allowed.
    let dir = std::env::temp_dir().join(format!("openproxy-r35-webdist-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("login.html"), "<html>login</html>").unwrap();
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    let app = openproxy_server::build_router_with_state(Some(dir.clone()), Some(store));
    let (status, headers, _) = call(&app, "GET", "/login", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "x-frame-options"), Some("SAMEORIGIN"));
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(&headers, "referrer-policy"), Some("same-origin"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// CORS: remote preflight + Authorization allow-header + readable 401
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cors_preflight_remote_without_key() {
    let app = test_app();
    // Browsers never send Authorization on a preflight, so the
    // guard must not demand an API key for OPTIONS on the public
    // LLM surface; the OPTIONS handlers return CORS headers only.
    for (uri, method) in [
        ("/v1/chat/completions", "POST"),
        ("/v1/messages", "POST"),
        ("/v1/responses", "POST"),
        ("/v1/embeddings", "POST"),
        ("/v1/audio/speech", "POST"),
        ("/v1/audio/transcriptions", "POST"),
        ("/v1/images/generations", "POST"),
        ("/v1/systemone", "POST"),
        ("/v1/search", "POST"),
        ("/v1/models", "GET"),
        ("/v1beta/models", "GET"),
        ("/responses", "POST"),
        ("/systemone", "POST"),
        ("/v1/v1/embeddings", "POST"),
        ("/codex/responses", "POST"),
    ] {
        let (status, headers, body) = call(
            &app,
            "OPTIONS",
            uri,
            &[
                ("x-9r-via-proxy", "1"),
                ("origin", "https://client.example"),
                ("access-control-request-method", method),
                (
                    "access-control-request-headers",
                    "authorization,content-type",
                ),
            ],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "uri: {uri} body: {body}");
        assert_eq!(
            header(&headers, "access-control-allow-origin"),
            Some("*"),
            "uri: {uri}"
        );
        // Origin is never reflected and credentials never allowed:
        // the API key rides in a header, not a cookie.
        assert!(
            header(&headers, "access-control-allow-credentials").is_none(),
            "uri: {uri}"
        );
        let methods = header(&headers, "access-control-allow-methods")
            .unwrap_or_default()
            .to_ascii_uppercase();
        assert!(methods.contains(method), "uri: {uri} methods: {methods}");
        // `Access-Control-Allow-Headers: *` does not cover
        // Authorization (Fetch spec), so it must be named.
        let allow_headers = header(&headers, "access-control-allow-headers")
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(
            allow_headers.contains("authorization"),
            "uri: {uri} allow-headers: {allow_headers}"
        );
    }
}

#[tokio::test]
async fn remote_v1_401_is_cors_readable() {
    let app = test_app();
    let (status, headers, body) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[
            ("x-9r-via-proxy", "1"),
            ("origin", "https://client.example"),
        ],
        Some(r#"{"model":"openai/gpt-4o","messages":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    // Guard string envelope unchanged (oracle parity), but a
    // browser client must be able to read the error.
    assert!(body.contains("API key required for remote API access"));
    assert_eq!(header(&headers, "access-control-allow-origin"), Some("*"));
    assert!(header(&headers, "access-control-allow-credentials").is_none());
}

// ---------------------------------------------------------------------------
// SSE / WebSocket auth surface
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sse_endpoints_require_auth_and_websocket_is_not_served() {
    let app = test_app();
    for (uri, want) in [
        ("/api/usage/stream", StatusCode::UNAUTHORIZED),
        (
            "/api/translator/console-logs/stream",
            StatusCode::UNAUTHORIZED,
        ),
        // MCP SSE is local-only on top of authenticated.
        ("/api/mcp/browsermcp/sse", StatusCode::FORBIDDEN),
    ] {
        let (status, headers, _) = call(&app, "GET", uri, REMOTE, None).await;
        assert_eq!(status, want, "uri: {uri}");
        // No credentialed-CORS back door on cookie-auth SSE.
        assert!(header(&headers, "access-control-allow-origin").is_none());
    }

    // Authenticated (login not required) local SSE: event-stream,
    // nosniff, still no CORS grant.
    let app = test_app_with(false);
    let (status, headers, body) = call(&app, "GET", "/api/usage/stream", &[], None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(header(&headers, "content-type"), Some("text/event-stream"));
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert!(header(&headers, "access-control-allow-origin").is_none());

    // No inbound WebSocket server exists: an Upgrade attempt is
    // just an unauthenticated/unsupported request, never 101.
    let app = test_app();
    let (status, _, _) = call(
        &app,
        "GET",
        "/v1/chat/completions",
        &[
            ("x-9r-via-proxy", "1"),
            ("upgrade", "websocket"),
            ("connection", "Upgrade"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("sec-websocket-version", "13"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = call(
        &app,
        "GET",
        "/v1/chat/completions",
        &[
            ("upgrade", "websocket"),
            ("connection", "Upgrade"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("sec-websocket-version", "13"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

// ---------------------------------------------------------------------------
// Forwarded-header trust (host/proto reflection into SSO redirects)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn forwarded_host_proto_only_from_trusted_hop() {
    // Direct remote peer spoofing X-Forwarded-Host/Proto must not
    // poison the OIDC error redirect (open redirect / redirect_uri
    // host poisoning). OIDC is unconfigured by default, so login
    // redirects to {origin}/login?error=oidc_not_configured.
    let app = with_peer(test_app(), "203.0.113.9");
    let (status, headers, _) = call(
        &app,
        "GET",
        "/api/auth/oidc/login",
        &[
            ("host", "real.example:20128"),
            ("x-forwarded-host", "evil.example"),
            ("x-forwarded-proto", "https"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    let location = header(&headers, "location").unwrap_or_default();
    assert!(
        location.starts_with("http://real.example:20128/login?error="),
        "location: {location}"
    );

    // Loopback peer = local tunnel/reverse-proxy hop: forwarded
    // host/proto are the public origin and stay honored.
    let app = test_app();
    let (status, headers, _) = call(
        &app,
        "GET",
        "/api/auth/oidc/login",
        &[
            ("host", "localhost:20128"),
            ("x-forwarded-host", "tunnel.example"),
            ("x-forwarded-proto", "https"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    let location = header(&headers, "location").unwrap_or_default();
    assert!(
        location.starts_with("https://tunnel.example/login?error="),
        "location: {location}"
    );

    // Even from a trusted hop, a malformed forwarded host/proto
    // (userinfo, path, non-http scheme) is dropped, never
    // reflected into a Location header.
    for (fwd_host, fwd_proto) in [
        ("evil.example@real.example", "https"),
        ("evil.example/path", "https"),
        ("tunnel.example", "javascript"),
        ("tunnel.example", "https://evil.example"),
    ] {
        let (status, headers, _) = call(
            &app,
            "GET",
            "/api/auth/oidc/login",
            &[
                ("host", "localhost:20128"),
                ("x-forwarded-host", fwd_host),
                ("x-forwarded-proto", fwd_proto),
            ],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FOUND, "fwd: {fwd_host} {fwd_proto}");
        let location = header(&headers, "location").unwrap_or_default();
        assert!(
            !location.contains("evil.example") && !location.contains("javascript"),
            "fwd: {fwd_host} {fwd_proto} location: {location}"
        );
    }
}

// ---------------------------------------------------------------------------
// CSRF: cross-site browser mutations on cookie/no-login /api surface
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_site_browser_mutations_are_rejected() {
    // requireLogin=false local instance: any website could otherwise
    // fire simple cross-origin POSTs at the dashboard API (the
    // cookie is SameSite=Lax, but no-login mode has no cookie to
    // withhold). Sec-Fetch-Site is browser-stamped and cannot be
    // forged by web content.
    let app = test_app_with(false);
    let (status, _, body) = call(
        &app,
        "PATCH",
        "/api/settings",
        &[("sec-fetch-site", "cross-site")],
        Some(r#"{"requireLogin":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");

    // Same-origin dashboard and non-browser clients (no header)
    // are unaffected.
    for headers in [
        vec![("sec-fetch-site", "same-origin")],
        vec![("sec-fetch-site", "same-site")],
        vec![],
    ] {
        let (status, _, body) = call(
            &app,
            "PATCH",
            "/api/settings",
            &headers,
            Some(r#"{"requireLogin":false}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "headers: {headers:?} body: {body}");
    }

    // SAML ACS is a cross-site POST from the IdP by design: it must
    // reach its handler (which rejects the bogus assertion), not
    // the CSRF gate.
    let (status, _, body) = call(
        &app,
        "POST",
        "/api/auth/saml/acs",
        &[("sec-fetch-site", "cross-site")],
        Some("{}"),
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert!(!body.contains("Cross-site"), "body: {body}");

    // Public LLM API is API-key auth with CORS `*`: cross-site
    // browser clients are the point, no CSRF gate there.
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("sec-fetch-site", "cross-site")],
        Some(r#"{"model":"openai/gpt-4o","messages":[]}"#),
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}
