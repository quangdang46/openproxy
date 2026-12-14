//! Round 38: CSP soak sweep fixes (see docs/csp-rollout.md and
//! scripts/csp-soak-sweep.mjs). The sweep of all 249 built pages
//! found the phase-2 hash policy was per-page, but Astro's
//! ClientRouter soft navigation clones inline scripts from the
//! destination page and executes them under the initial
//! document's policy — so phase 2 now carries the dist-wide
//! union of inline-script hashes. It also found the raw OAuth
//! callback listeners served HTML with no policy at all; the
//! header-line helper they now share is pinned here (the
//! listeners themselves need a live login session to reach).

use std::sync::Arc;

use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt as _;

const CSP_RO: &str = "content-security-policy-report-only";
const CSP: &str = "content-security-policy";
// SHA-256/base64 of `alert(1)` / `alert(2)`, computed
// independently of the server code.
const ALERT1_HASH: &str = "'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='";
const ALERT2_HASH: &str = "'sha256-4axlHpxgDbFzJObpXPFZgZhULrEGgJiud3OwxN9unHg='";

fn ro_values(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CSP_RO)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn phase2_covers_dist_wide_union_for_soft_navigation() {
    // Two pages with different inline scripts, like index.html
    // (no island loader) vs the dashboard pages: each page's
    // phase-2 policy must carry BOTH hashes, because a
    // ClientRouter clone of the other page's script executes
    // under this document's policy.
    let dir = std::env::temp_dir().join(format!("openproxy-r38-webdist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dashboard")).unwrap();
    std::fs::write(
        dir.join("login.html"),
        "<!DOCTYPE html><html><head><script>alert(1)</script></head><body>login</body></html>",
    )
    .unwrap();
    std::fs::write(
        dir.join("dashboard").join("usage.html"),
        "<!DOCTYPE html><html><head><script>alert(2)</script></head><body>usage</body></html>",
    )
    .unwrap();
    // Non-HTML dist files must not contribute hashes.
    std::fs::write(dir.join("chunk.js"), "alert(3)").unwrap();

    // The union scan itself: both hashes, sorted, nothing else.
    let union = openproxy_server::observability::csp_dist_inline_script_hashes(&dir);
    // Sorted (BTreeSet): 'sha256-4…' precedes 'sha256-b…'.
    assert_eq!(union, [ALERT2_HASH.to_string(), ALERT1_HASH.to_string()]);

    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            "requireLogin": false,
            "requireApiKey": false,
        }))
        .unwrap();
    let app = openproxy_server::build_router_with_state(Some(dir.clone()), Some(store));
    for uri in ["/login", "/dashboard/usage"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(resp.headers().get(CSP).is_none(), "{uri}");
        let values = ro_values(resp.headers());
        assert_eq!(values.len(), 2, "{uri}: {values:?}");
        assert_eq!(
            values[0],
            openproxy_server::observability::CSP_REPORT_ONLY_POLICY,
            "{uri}"
        );
        for hash in [ALERT1_HASH, ALERT2_HASH] {
            assert!(
                values[1].contains(hash),
                "{uri}: phase 2 missing union hash {hash}: {}",
                values[1]
            );
        }
        assert!(!values[1].contains("'unsafe-inline'; style-src"), "{uri}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dist_union_abstains_on_missing_or_unscannable_dist() {
    let missing = std::env::temp_dir().join("openproxy-r38-no-such-dist");
    assert!(openproxy_server::observability::csp_dist_inline_script_hashes(&missing).is_empty());

    // A page the scanner abstains on (unterminated script) voids
    // the union rather than emitting a partial allowlist.
    let dir = std::env::temp_dir().join(format!("openproxy-r38-baddist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.html"), "<script>alert(1)").unwrap();
    assert!(openproxy_server::observability::csp_dist_inline_script_hashes(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn raw_callback_header_lines_carry_both_policies() {
    // Shape of the IDE/Zed result pages: inline countdown script
    // + inline style attributes.
    let page = "<!DOCTYPE html><html><body style=\"margin:0\">\
                <script>alert(1)</script></body></html>";
    let lines = openproxy_server::observability::csp_report_only_header_lines(page, true);
    let values: Vec<&str> = lines
        .split("\r\n")
        .filter(|l| !l.is_empty())
        .map(|l| {
            l.strip_prefix("Content-Security-Policy-Report-Only: ")
                .expect("every line is a report-only header")
        })
        .collect();
    assert_eq!(values.len(), 2, "{lines:?}");
    assert_eq!(
        values[0],
        openproxy_server::observability::CSP_REPORT_ONLY_POLICY
    );
    assert!(
        values[1].contains(&format!("script-src 'self' {ALERT1_HASH};")),
        "{}",
        values[1]
    );
    assert!(lines.ends_with("\r\n"));

    // Non-200 result pages mirror the middleware: phase 1 only.
    let lines = openproxy_server::observability::csp_report_only_header_lines(page, false);
    assert_eq!(
        lines
            .matches("Content-Security-Policy-Report-Only:")
            .count(),
        1
    );
    assert!(!lines.contains("sha256-"));
}
