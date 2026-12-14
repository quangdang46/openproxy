//! Mocked-upstream integration tests for Xiaomi MiMo cookie-session login
//! (U1): login/start + login/status lifecycle, region validation, cookie
//! relay to a mock account upstream, passToken extraction, session-only
//! persistence through the existing api-key import, and error paths.
//!
//! Oracle: js/9router/src/app/api/oauth/xiaomi-mimo/login/{start,status}/route.js,
//! src/lib/mimoLoginSession.js, src/proxy.js,
//! src/shared/components/XiaomiMimoAuthModal.js:130-189.
//!

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use openproxy_server::{oauth_extra_routes, xiaomi_mimo_routes, AppState};

#[derive(Debug, Clone)]
#[allow(dead_code)] // method recorded for debugging failed assertions
struct Recorded {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

type RecordedLog = Arc<Mutex<Vec<Recorded>>>;

/// Tiny scripted HTTP mock. `role` is "mimo" or "account"; cross-base URLs
/// are filled from the shared config once both listeners are bound.
fn spawn_mock(
    role: &'static str,
    bases: Arc<Mutex<HashMap<String, String>>>,
    log: RecordedLog,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let bases = bases.clone();
            let log = log.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read headers, then body per Content-Length.
                let header_end;
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = find(&buf, b"\r\n\r\n") {
                                header_end = pos + 4;
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut headers = HashMap::new();
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        let k = k.trim().to_lowercase();
                        let v = v.trim().to_string();
                        if k == "content-length" {
                            content_length = v.parse().unwrap_or(0);
                        }
                        headers.insert(k, v);
                    }
                }
                while buf.len() - header_end < content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(_) => break,
                    }
                }
                let body = String::from_utf8_lossy(&buf[header_end..]).to_string();
                log.lock().unwrap().push(Recorded {
                    method: method.clone(),
                    path: path.clone(),
                    headers,
                    body,
                });

                let (mimo_base, account_base) = {
                    let b = bases.lock().unwrap();
                    (
                        b.get("mimo").cloned().unwrap_or_default(),
                        b.get("account").cloned().unwrap_or_default(),
                    )
                };
                let enc = |s: &str| {
                    s.replace(':', "%3A")
                        .replace('/', "%2F")
                        .replace('?', "%3F")
                        .replace('=', "%3D")
                };
                let pathname = path.split('?').next().unwrap_or_default();
                let (status, extra_headers, resp_body): (u16, Vec<String>, String) =
                    match (role, method.as_str(), pathname) {
                        // Hop 1: me -> account SSO (login/start/route.js:97-99)
                        ("mimo", "GET", "/api/user/xiaomi/me") => (
                            302,
                            vec![
                                format!(
                                "Location: {account_base}/pass/serviceLogin?sid=mimopc&callback={}",
                                enc(&format!("{mimo_base}/api/sts"))
                            ),
                                "Set-Cookie: mimoSeed=seed1; Path=/".into(),
                            ],
                            String::new(),
                        ),
                        // Hop 2: serviceLogin -> SPA (login/start/route.js:108-110)
                        ("account", "GET", "/pass/serviceLogin") => (
                            302,
                            vec![
                                format!(
                                    "Location: /fe/service/login?callback={}",
                                    enc(&format!("{mimo_base}/api/sts"))
                                ),
                                "Set-Cookie: deviceId=dev1; Path=/".into(),
                            ],
                            String::new(),
                        ),
                        ("account", "GET", "/fe/service/login") => (
                            200,
                            vec![
                                "Content-Type: text/html".into(),
                                "Set-Cookie: feCookie=fe1; Path=/".into(),
                                "X-Frame-Options: DENY".into(),
                            ],
                            format!(
                            "<html>login cb={mimo_base}/api/sts acct={account_base}/pass/x</html>"
                        ),
                        ),
                        // SPA login XHR sets the identity cookies.
                        ("account", "POST", "/pass/login") => (
                            200,
                            vec![
                                "Content-Type: application/json".into(),
                                "Set-Cookie: passToken=pt-xyz; Path=/; HttpOnly".into(),
                                "Set-Cookie: userId=u42; Path=/".into(),
                                "Set-Cookie: cUserId=c42; Path=/".into(),
                            ],
                            format!(
                                "{{\"code\":0,\"next\":\"{}\"}}",
                                format!("{mimo_base}/api/sts").replace('/', "\\/")
                            ),
                        ),
                        // Cross-host sts redirect -> takeover rewrite.
                        ("account", "GET", "/pass/redirect-sts") => (
                            302,
                            vec![format!("Location: {mimo_base}/api/sts?ticket=t1")],
                            String::new(),
                        ),
                        _ => (
                            404,
                            vec!["Content-Type: text/plain".into()],
                            "mock 404".into(),
                        ),
                    };
                let mut resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp_body.len()
                );
                for h in extra_headers {
                    resp.push_str(&h);
                    resp.push_str("\r\n");
                }
                resp.push_str("\r\n");
                resp.push_str(&resp_body);
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    base
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(
            body.map(|b| Body::from(b.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

fn set_cookie(headers: &axum::http::HeaderMap) -> String {
    headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn mimo_cookie_session_login_end_to_end_mocked() {
    let bases = Arc::new(Mutex::new(HashMap::new()));
    let mimo_log: RecordedLog = Arc::new(Mutex::new(Vec::new()));
    let account_log: RecordedLog = Arc::new(Mutex::new(Vec::new()));
    let mimo_base = spawn_mock("mimo", bases.clone(), mimo_log.clone());
    let account_base = spawn_mock("account", bases.clone(), account_log.clone());
    bases
        .lock()
        .unwrap()
        .insert("mimo".into(), mimo_base.clone());
    bases
        .lock()
        .unwrap()
        .insert("account".into(), account_base.clone());
    // SAFETY: single test in this binary; env seams read per request.
    unsafe {
        std::env::set_var(xiaomi_mimo_routes::ENV_UPSTREAM_BASE, &mimo_base);
        std::env::set_var(xiaomi_mimo_routes::ENV_ACCOUNT_BASE, &account_base);
        std::env::remove_var(xiaomi_mimo_routes::ENV_PROXY);
    }

    let td = std::env::temp_dir().join(format!("op-mimo-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&td);
    std::fs::create_dir_all(&td).unwrap();
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap());
    store
        .update_settings(&json!({ "requireLogin": false }))
        .unwrap();
    let state = AppState {
        store: store.clone(),
        data_dir: Some(td.clone()),
    };
    let app = axum::Router::new()
        .route(
            "/api/oauth/xiaomi-mimo/login/start",
            axum::routing::post(xiaomi_mimo_routes::xiaomi_mimo_login_start),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/status",
            axum::routing::get(xiaomi_mimo_routes::xiaomi_mimo_login_status),
        )
        .route(
            "/api/oauth/xiaomi-mimo/api-key",
            axum::routing::post(oauth_extra_routes::xiaomi_mimo_api_key),
        )
        .fallback(|| async { "app-fallback" })
        .layer(axum::middleware::from_fn(
            xiaomi_mimo_routes::mimo_login_proxy,
        ))
        .layer(axum::Extension(state.clone()))
        .with_state(state);

    // --- login/start: region validation (unknown -> cn) + hops + cookie ---
    let (status, headers, body) = call(
        &app,
        "POST",
        "/api/oauth/xiaomi-mimo/login/start",
        &[
            ("host", "localhost:20131"),
            ("content-type", "application/json"),
        ],
        Some(r#"{"region":"bogus"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let start: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(start["success"], true);
    assert_eq!(start["region"], "cn");
    let state_id = start["state"].as_str().unwrap().to_string();
    let page_url = start["pageUrl"].as_str().unwrap().to_string();
    assert!(
        page_url.starts_with("/fe/service/login?callback="),
        "{page_url}"
    );
    assert!(
        page_url.contains("__mimo_login"),
        "callback rewritten: {page_url}"
    );
    assert!(
        !page_url.contains("127.0.0.1"),
        "no upstream leak: {page_url}"
    );
    let cookie = set_cookie(&headers);
    assert!(
        cookie.contains(&format!("9r_mimo_login={state_id}")),
        "{cookie}"
    );
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("Max-Age=900"),
        "{cookie}"
    );
    assert!(!cookie.contains("passToken"), "jar not in cookie: {cookie}");

    // Upstream hops carried the right UAs.
    {
        let mimo_reqs = mimo_log.lock().unwrap();
        assert_eq!(mimo_reqs.len(), 1);
        assert!(mimo_reqs[0].headers["user-agent"].contains("miaccount_desktop"));
        let acct_reqs = account_log.lock().unwrap();
        assert_eq!(acct_reqs[0].headers["user-agent"], "MiClaw/1.0");
    }

    let session_cookie = format!("9r_mimo_login={state_id}");
    let authed: Vec<(&str, &str)> = vec![
        ("host", "localhost:20131"),
        ("cookie", session_cookie.as_str()),
    ];

    // --- status pending + cookie re-arm; state mismatch -> expired ---
    let (status, headers, body) = call(
        &app,
        "GET",
        &format!("/api/oauth/xiaomi-mimo/login/status?state={state_id}"),
        &authed,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["status"],
        "pending"
    );
    assert!(set_cookie(&headers).contains("Max-Age=900"));
    let (status, _, body) = call(
        &app,
        "GET",
        "/api/oauth/xiaomi-mimo/login/status?state=wrong",
        &authed,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["status"],
        "expired"
    );
    // No session cookie at all -> expired.
    let (status, _, _) = call(
        &app,
        "GET",
        &format!("/api/oauth/xiaomi-mimo/login/status?state={state_id}"),
        &[("host", "localhost:20131")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // --- relay: SPA page, bases rewritten, Set-Cookie absorbed not replayed ---
    let (status, headers, body) = call(&app, "GET", &page_url, &authed, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("http://localhost:20131/__mimo_login/mimo/api/sts"),
        "{body}"
    );
    assert!(
        body.contains("acct=http://localhost:20131/pass/x"),
        "{body}"
    );
    assert!(!body.contains("127.0.0.1"), "{body}");
    let relay_cookie = set_cookie(&headers);
    assert!(
        !relay_cookie.contains("feCookie"),
        "upstream cookie replayed: {relay_cookie}"
    );
    // Upstream `X-Frame-Options: DENY` is not replayed (this
    // bare test router has no edge security-headers layer; the
    // real router stamps SAMEORIGIN on HTML — round35 tests).
    assert!(headers.get("x-frame-options").is_none());

    // --- relay: login POST captures passToken; auth headers stripped ---
    let mut login_headers = authed.clone();
    login_headers.push(("content-type", "application/json"));
    login_headers.push(("authorization", "Bearer dashboard-secret"));
    login_headers.push(("origin", "http://localhost:20131"));
    let (status, _, body) = call(
        &app,
        "POST",
        "/pass/login",
        &login_headers,
        Some(r#"{"callback":"http://localhost:20131/__mimo_login/mimo/api/sts"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("__mimo_login"), "json next rewritten: {body}");
    {
        let acct_reqs = account_log.lock().unwrap();
        let login = acct_reqs.iter().find(|r| r.path == "/pass/login").unwrap();
        let cookie_hdr = login.headers.get("cookie").cloned().unwrap_or_default();
        assert!(
            cookie_hdr.contains("deviceId=dev1"),
            "jar forwarded: {cookie_hdr}"
        );
        assert!(
            cookie_hdr.contains("feCookie=fe1"),
            "jar forwarded: {cookie_hdr}"
        );
        assert!(
            !cookie_hdr.contains("9r_mimo_login"),
            "session cookie leaked: {cookie_hdr}"
        );
        assert!(
            !login.headers.contains_key("authorization"),
            "auth forwarded upstream"
        );
        assert_eq!(
            login.headers.get("origin").map(String::as_str),
            Some(account_base.as_str())
        );
        // Callback in body de-rewritten to the real mimo base for _sign checks.
        assert!(
            login.body.contains(&mimo_base),
            "body de-rewrite: {}",
            login.body
        );
    }

    // --- takeover page once identity captured ---
    let (status, _, body) = call(
        &app,
        "GET",
        "/__mimo_login/mimo/api/sts?ticket=t1",
        &authed,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("登录成功"), "{body}");

    // --- cross-host sts redirect rewritten into takeover space ---
    let (status, headers, _) = call(&app, "GET", "/pass/redirect-sts", &authed, None).await;
    assert_eq!(status, StatusCode::FOUND);
    let loc = headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(
        loc,
        "http://localhost:20131/__mimo_login/mimo/api/sts?ticket=t1"
    );

    // --- status done: identity one-shot + cookie cleared ---
    let (status, headers, body) = call(
        &app,
        "GET",
        &format!("/api/oauth/xiaomi-mimo/login/status?state={state_id}"),
        &authed,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(done["status"], "done");
    assert_eq!(done["region"], "cn");
    assert_eq!(done["passToken"], "pt-xyz");
    assert_eq!(done["userId"], "u42");
    assert_eq!(done["cUserId"], "c42");
    assert!(set_cookie(&headers).contains("Max-Age=0"));
    // Second read: consumed.
    let (status, _, _) = call(
        &app,
        "GET",
        &format!("/api/oauth/xiaomi-mimo/login/status?state={state_id}"),
        &authed,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // --- persistence: modal posts identity to session-only api-key import ---
    let payload = json!({
        "apiKey": "",
        "uid": done["userId"],
        "mimoPassToken": done["passToken"],
        "mimoUserId": done["userId"],
        "mimoCUserId": done["cUserId"],
        "region": done["region"],
    });
    let (status, _, body) = call(
        &app,
        "POST",
        "/api/oauth/xiaomi-mimo/api-key",
        &[
            ("host", "localhost:20131"),
            ("content-type", "application/json"),
        ],
        Some(&payload.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["success"], true);
    let conns = store
        .get_provider_connections(Some("xiaomi-mimo"), None)
        .unwrap();
    assert_eq!(conns.len(), 1);
    let psd = &conns[0]["providerSpecificData"];
    assert_eq!(psd["mimoPassToken"], "pt-xyz");
    assert_eq!(psd["mimoUserId"], "u42");
    assert_eq!(psd["mimoCUserId"], "c42");
    assert_eq!(psd["region"], "cn");
    assert_eq!(psd["authMethod"], "session");
    assert_eq!(conns[0]["authType"], "oauth");

    // --- valid region accepted ---
    let (status, _, body) = call(
        &app,
        "POST",
        "/api/oauth/xiaomi-mimo/login/start",
        &[
            ("host", "localhost:20131"),
            ("content-type", "application/json"),
        ],
        Some(r#"{"region":"SGP"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["region"],
        "sgp"
    );

    // --- unauthenticated relay: forged cookie cleared, never forwarded ---
    store
        .update_settings(&json!({ "requireLogin": true }))
        .unwrap();
    let before = account_log.lock().unwrap().len();
    let (status, headers, body) = call(
        &app,
        "GET",
        "/fe/service/login",
        &[
            ("host", "localhost:20131"),
            ("cookie", "9r_mimo_login=forged-state"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "app-fallback");
    assert!(set_cookie(&headers).contains("Max-Age=0"));
    assert_eq!(
        account_log.lock().unwrap().len(),
        before,
        "unauthenticated request reached upstream"
    );

    let _ = std::fs::remove_dir_all(&td);
}
