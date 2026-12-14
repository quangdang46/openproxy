//! Round 36: Content-Security-Policy-Report-Only on HTML
//! responses (see `docs/csp-rollout.md`). Report-only never
//! blocks, so these tests pin presence/shape and the deliberate
//! absence on API/SSE/guard responses — not browser behavior.
//! Mocked/local only: in-memory store, no network.

use std::sync::Arc;

use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt as _;

const CSP_RO: &str = "content-security-policy-report-only";
const CSP: &str = "content-security-policy";

fn test_app() -> axum::Router {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            "requireLogin": true,
            "requireApiKey": true,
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
async fn csp_report_only_on_dashboard_html_not_on_api() {
    // Dashboard/login HTML shell: exact policy, report-only
    // only (no enforcing header), alongside the round-35
    // frame header it mirrors via frame-ancestors.
    let dir = std::env::temp_dir().join(format!("openproxy-r36-webdist-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("login.html"), "<html>login</html>").unwrap();
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    let app = openproxy_server::build_router_with_state(Some(dir.clone()), Some(store));
    let (status, headers, _) = call(&app, "/login", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header(&headers, CSP_RO),
        Some(openproxy_server::observability::CSP_REPORT_ONLY_POLICY)
    );
    assert!(header(&headers, CSP).is_none());
    assert_eq!(header(&headers, "x-frame-options"), Some("SAMEORIGIN"));
    let _ = std::fs::remove_dir_all(&dir);

    let app = test_app();
    // Public API JSON, guard rejection, and the public LLM
    // surface: no CSP of either kind (a policy on JSON governs
    // nothing; /v1 clients must not see dashboard policy).
    for (uri, headers_in, want) in [
        ("/api/health", &[][..], StatusCode::OK),
        (
            "/api/settings",
            &[("x-9r-via-proxy", "1")][..],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "/v1/models",
            &[("x-9r-via-proxy", "1")][..],
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let (status, headers, _) = call(&app, uri, headers_in).await;
        assert_eq!(status, want, "uri: {uri}");
        assert!(header(&headers, CSP_RO).is_none(), "uri: {uri}");
        assert!(header(&headers, CSP).is_none(), "uri: {uri}");
        // Round-35 headers still ride along.
        assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    }
}

#[tokio::test]
async fn csp_policy_admits_the_shipped_ui_loads() {
    // Shape assertions tied to audited UI behavior
    // (docs/csp-rollout.md): if a directive is tightened past
    // what the dashboard actually loads, this fails before the
    // enforcing flip breaks a page.
    let policy = openproxy_server::observability::CSP_REPORT_ONLY_POLICY;
    for needle in [
        "default-src 'self'",
        // Astro inline bootstrap/theme scripts + inline style,
        // React/Monaco runtime inline styles.
        "script-src 'self' 'unsafe-inline'",
        "style-src 'self' 'unsafe-inline'",
        // Changelog modal fetches CHANGELOG.md from GitHub raw.
        "connect-src 'self' https://raw.githubusercontent.com",
        // Monaco editor/json workers (same-origin chunks).
        "worker-src 'self' blob:",
        // Media-test data:/blob: results + provider result URLs.
        "img-src 'self' data: blob: https:",
        "media-src 'self' data: blob: https:",
        // Headroom iframe via same-origin proxy path.
        "frame-src 'self'",
        "frame-ancestors 'self'",
        "object-src 'none'",
        "base-uri 'self'",
        "form-action 'self'",
    ] {
        assert!(policy.contains(needle), "missing {needle:?} in {policy}");
    }
    // Nothing in web/src evals; keep it that way.
    assert!(!policy.contains("unsafe-eval"), "{policy}");
    // No report endpoint is operated; do not advertise one.
    assert!(!policy.contains("report-uri"), "{policy}");
    assert!(!policy.contains("report-to"), "{policy}");
}
