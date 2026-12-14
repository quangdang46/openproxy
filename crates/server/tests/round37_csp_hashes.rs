//! Round 37: CSP phase-2 preparation — serve-time inline
//! script hashes in a second report-only policy (see
//! `docs/csp-rollout.md`). Enforcement stays OFF: both policies
//! ride `Content-Security-Policy-Report-Only`, and no
//! `Content-Security-Policy` header is ever emitted. Mocked/
//! local only: temp web-dist fixture, in-memory store.

use std::sync::Arc;

use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt as _;

const CSP_RO: &str = "content-security-policy-report-only";
const CSP: &str = "content-security-policy";
// SHA-256/base64 of the exact bytes `alert(1)`, computed
// independently of the server code.
const ALERT_HASH: &str = "'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='";

fn ro_values(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CSP_RO)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn phase2_hash_policy_alongside_phase1_on_dashboard_html() {
    let dir = std::env::temp_dir().join(format!("openproxy-r37-webdist-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Fixture shaped like a shipped Astro page: inline theme
    // script, external module chunk, inline style.
    let page = "<!DOCTYPE html><html><head><style>body{margin:0}</style>\
                <script>alert(1)</script>\
                <script type=\"module\" src=\"/_astro/app.js\"></script>\
                </head><body>login</body></html>";
    std::fs::write(dir.join("login.html"), page).unwrap();
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            "requireLogin": true,
            "requireApiKey": true,
        }))
        .unwrap();
    let app = openproxy_server::build_router_with_state(Some(dir.clone()), Some(store));
    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/login")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    // Body served byte-identical; hashing must not rewrite it.
    assert_eq!(String::from_utf8_lossy(&bytes), page);
    // Report-only only, twice: phase 1 unchanged first, then
    // the stricter phase-2 policy. No enforcing header.
    assert!(headers.get(CSP).is_none());
    let values = ro_values(&headers);
    assert_eq!(values.len(), 2, "{values:?}");
    assert_eq!(
        values[0],
        openproxy_server::observability::CSP_REPORT_ONLY_POLICY
    );
    let phase2 = &values[1];
    // script-src: 'self' + the hash of the actual inline
    // script, no 'unsafe-inline'. style-src keeps it (React/
    // Monaco runtime styles); nothing else moved.
    assert!(
        phase2.contains(&format!("script-src 'self' {ALERT_HASH};")),
        "{phase2}"
    );
    assert!(
        phase2.contains("style-src 'self' 'unsafe-inline'"),
        "{phase2}"
    );
    for needle in [
        "default-src 'self'",
        "connect-src 'self' https://raw.githubusercontent.com",
        "worker-src 'self' blob:",
        "frame-ancestors 'self'",
        "object-src 'none'",
    ] {
        assert!(phase2.contains(needle), "missing {needle:?} in {phase2}");
    }
    assert!(!phase2.contains("unsafe-eval"), "{phase2}");
    assert!(!phase2.contains("report-uri"), "{phase2}");
    assert!(!phase2.contains("report-to"), "{phase2}");
}

#[tokio::test]
async fn phase2_absent_on_api_and_guard_responses() {
    // The hash pass is HTML-only, like phase 1: API JSON and
    // guard rejections carry neither policy.
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            "requireLogin": true,
            "requireApiKey": true,
        }))
        .unwrap();
    let app = openproxy_server::build_router_with_state(None, Some(store));
    for uri in ["/api/health", "/api/settings", "/v1/models"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("x-9r-via-proxy", "1")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(ro_values(resp.headers()).is_empty(), "uri: {uri}");
        assert!(resp.headers().get(CSP).is_none(), "uri: {uri}");
    }
}

#[test]
fn shipped_dist_pages_all_inventory_cleanly_when_built() {
    // `web/dist` is gitignored and built separately, so this
    // only bites where a build exists (developer machines,
    // release packaging): every shipped page must inventory
    // without abstention, and the distinct inline-script set
    // must stay small enough for one header. The fixture and
    // unit tests above carry the always-on coverage.
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    if !dist.is_dir() {
        eprintln!("skipping dist inventory: {} not built", dist.display());
        return;
    }
    let mut pages = 0usize;
    let mut distinct = std::collections::BTreeSet::new();
    let mut stack = vec![dist];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "html") {
                pages += 1;
                let html = std::fs::read(&path).unwrap();
                let hashes = openproxy_server::observability::csp_inline_script_hashes(&html)
                    .unwrap_or_else(|| panic!("inventory abstained on {}", path.display()));
                assert!(
                    !hashes.is_empty(),
                    "no inline scripts in {}",
                    path.display()
                );
                distinct.extend(hashes);
            }
        }
    }
    assert!(pages > 0, "dist exists but has no HTML pages");
    // Round-36 audit: 5 distinct bodies across 249 pages. The
    // bound is loose enough for web churn, tight enough to
    // catch a per-page inline-script explosion.
    assert!(
        distinct.len() <= 16,
        "{} distinct inline scripts across {pages} pages: {distinct:?}",
        distinct.len()
    );
}
