//! Round 37: headroom third-party HTML isolation (see
//! `docs/headroom-isolation.md`). The headroom dashboard is
//! proxied same-origin (`/api/headroom/proxy/dashboard`) and
//! embedded in an iframe; these tests pin the minimal safe step
//! implemented this round against a mock loopback upstream:
//!
//! - proxied HTML carries the enforcing confinement CSP
//!   (`HEADROOM_HTML_CSP`), overriding any upstream CSP/XFO;
//! - upstream `Set-Cookie` never reaches the browser (no cookie
//!   tossing onto the OpenProxy origin);
//! - the dashboard JWT / internal `x-9r-*` headers are not
//!   forwarded to the headroom process, other cookies are;
//! - the dashboard fetch rewrites and non-HTML proxying still
//!   work unchanged.
//!
//! Mocked/local only: in-memory store, loopback mock upstream,
//! no real headroom binary, no credentials.

use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt as _;

const CSP: &str = "content-security-policy";
const CSP_RO: &str = "content-security-policy-report-only";

struct MockHeadroom {
    base: String,
    /// Raw request heads seen by the upstream, in order.
    seen: Arc<Mutex<Vec<String>>>,
}

/// Loopback mock headroom: `/dashboard` serves HTML with hostile
/// upstream headers (permissive CSP, ALLOWALL framing, a tossed
/// `auth_token` cookie) and the fetch patterns the proxy
/// rewrites; `/stats` serves JSON with a `Set-Cookie`.
fn spawn_mock_headroom() -> MockHeadroom {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_thread = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen_thread.clone();
            std::thread::spawn(move || {
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let head = loop {
                    if let Some(hend) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break String::from_utf8_lossy(&raw[..hend]).into_owned();
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break String::new(),
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                };
                let path = head
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                seen.lock().unwrap().push(head);
                let response = if path.starts_with("/dashboard") {
                    let body = "<html><script>fetch('/stats');fetch(\"/health\");\
                                fetch('/stats-history');fetch('/transformations/feed')</script></html>";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                         Content-Security-Policy: default-src *\r\n\
                         X-Frame-Options: ALLOWALL\r\n\
                         Set-Cookie: auth_token=tossed; Path=/\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    let body = r#"{"ok":true}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Set-Cookie: auth_token=tossed; Path=/\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    MockHeadroom {
        base: format!("http://127.0.0.1:{port}"),
        seen,
    }
}

fn test_app(headroom_url: &str) -> axum::Router {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            // Guard: proxy path is authenticated; no-login mode
            // lets the oneshot call reach the handler without a
            // real JWT. The cookie-forwarding assertions below
            // still exercise the header filter.
            "requireLogin": false,
            "headroomUrl": headroom_url,
        }))
        .unwrap();
    openproxy_server::build_router_with_state(None, Some(store))
}

async fn call(
    app: &axum::Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder().method("GET").uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(axum::body::Body::empty()).unwrap())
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

#[tokio::test]
async fn proxied_dashboard_html_is_confined_and_cookie_tossing_closed() {
    let mock = spawn_mock_headroom();
    let app = test_app(&mock.base);
    let (status, headers, body) = call(
        &app,
        "/api/headroom/proxy/dashboard",
        &[
            (
                "cookie",
                "auth_token=dashboard-jwt; headroom_pref=dark; oidc_state=s",
            ),
            ("x-9r-cli-token", "cli-secret"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    // Enforcing confinement CSP, overriding the upstream
    // `default-src *`; report-only pinned to the same policy so
    // the first-party report-only policy is not layered on
    // third-party markup.
    let policy = openproxy_server::missing_api_routes::HEADROOM_HTML_CSP;
    assert_eq!(header(&headers, CSP), Some(policy));
    assert_eq!(header(&headers, CSP_RO), Some(policy));
    // Upstream ALLOWALL framing does not survive.
    assert_eq!(header(&headers, "x-frame-options"), Some("SAMEORIGIN"));
    // No cookie tossing onto the OpenProxy origin.
    assert!(header(&headers, "set-cookie").is_none());

    // Dashboard fetch rewrites unchanged (the confined
    // connect-src path is exactly where they now point).
    for needle in [
        "fetch('/api/headroom/proxy/stats')",
        "fetch(\"/api/headroom/proxy/health\")",
        "fetch('/api/headroom/proxy/stats-history')",
        "fetch('/api/headroom/proxy/transformations/feed')",
    ] {
        assert!(body.contains(needle), "missing {needle} in {body}");
    }

    // Upstream saw neither the dashboard JWT nor the CLI token,
    // but unrelated cookies still pass through.
    let seen = mock.seen.lock().unwrap().join("\n").to_ascii_lowercase();
    assert!(!seen.contains("dashboard-jwt"), "JWT forwarded: {seen}");
    assert!(
        !seen.contains("auth_token"),
        "auth cookie forwarded: {seen}"
    );
    assert!(
        !seen.contains("oidc_state"),
        "OIDC cookie forwarded: {seen}"
    );
    assert!(!seen.contains("cli-secret"), "CLI token forwarded: {seen}");
    assert!(
        seen.contains("headroom_pref=dark"),
        "unrelated cookie dropped: {seen}"
    );
}

#[tokio::test]
async fn proxied_stats_json_drops_set_cookie_and_gets_no_csp() {
    let mock = spawn_mock_headroom();
    let app = test_app(&mock.base);
    let (status, headers, body) = call(&app, "/api/headroom/proxy/stats", &[]).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body, r#"{"ok":true}"#);
    assert!(header(&headers, "set-cookie").is_none());
    // JSON governs nothing; no CSP of either kind is invented.
    assert!(header(&headers, CSP).is_none());
    assert!(header(&headers, CSP_RO).is_none());
}
