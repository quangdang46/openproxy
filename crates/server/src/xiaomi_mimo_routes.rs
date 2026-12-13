//! Xiaomi MiMo cookie-session login routes + account cookie relay (U1).
//!
//! Oracle: `js/9router/src/app/api/oauth/xiaomi-mimo/login/start/route.js`,
//! `.../login/status/route.js`, `js/9router/src/lib/mimoLoginSession.js`,
//! `js/9router/src/proxy.js`, modal
//! `js/9router/src/shared/components/XiaomiMimoAuthModal.js:130-189`.
//! This sits *alongside* the ECDH `authorize/poll-status/exchange` +
//! `api-key` + `auto-import` routes in `oauth_extra_routes.rs`; the weekly-
//! quota credential captured here (`mimoPassToken`) is persisted by the modal
//! through that existing session-only `api-key` import
//! (`api-key/route.js:16,105-130`).
//!
//! Registration (coordinator, `crates/server/src/lib.rs`): declare
//! `pub mod xiaomi_mimo_routes;`, add the two `login/*` routes next to the
//! other xiaomi-mimo routes, and layer [`mimo_login_proxy`] *inside* the
//! dashboard guard (i.e. `.layer(from_fn(mimo_login_proxy))` before the
//! guard layer is added, `Extension<AppState>` outermost) so account-SPA
//! paths (`/fe/…`, `/pass/…`, `/__mimo_login/mimo/…`) are relayed only for
//! dashboard-authenticated requests carrying a live login session
//! (`src/proxy.js:18-49`). Exact snippet: `~/workspace/openproxy-work/A2-routes.txt`.
//!
//! Security / SSRF notes:
//! - Upstream hosts are allow-listed: mimo-server base comes from the region
//!   table (`mimoLoginSession.js:30-36`), account host is fixed
//!   `account.xiaomi.com`. Redirect hops are re-validated against those hosts
//!   (the oracle only substring-matched `account.xiaomi.com`,
//!   `login/start/route.js:100`).
//! - The jar (incl. `passToken`) stays server-side in
//!   `openproxy_providers::mimo_login_status::MimoLoginStore` (15 min TTL);
//!   the browser cookie carries only the opaque state. The oracle carried the
//!   unsigned jar in the cookie (`mimoLoginSession.js:63-66`).
//! - Relay strips `authorization`/`proxy-authorization`/`cookie`/`host` and
//!   hop-by-hop headers (`mimoLoginSession.js:447-452`) and never replays
//!   upstream `Set-Cookie` to the browser (`:566-569`). Unlike the oracle
//!   (`:528`) it never falls back to forwarding the browser's own Cookie
//!   header upstream — that would leak the dashboard `auth_token` to Xiaomi.
//! - Secrets (passToken, jar values, proxy credentials, callback signatures)
//!   are never logged; upstream error bodies are not echoed.
//! - Test/operator seams (env, operator-trusted like
//!   `COMMAND_CODE_API_BASE_URL` in `usage_routes.rs`):
//!   `OPENPROXY_MIMO_LOGIN_UPSTREAM_BASE` and
//!   `OPENPROXY_MIMO_LOGIN_ACCOUNT_BASE` override the mimo/account bases
//!   (mocked upstreams in tests; shape-validated, no credentials in URL),
//!   `MIMO_LOGIN_PROXY` sets the egress proxy (`login/start/route.js:14-16`).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    body::Body,
    extract::{Extension, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Json, Response},
};
use openproxy_providers::mimo_login_status as mimo;
use serde_json::{json, Value};

use crate::AppState;

pub const ENV_UPSTREAM_BASE: &str = "OPENPROXY_MIMO_LOGIN_UPSTREAM_BASE";
pub const ENV_ACCOUNT_BASE: &str = "OPENPROXY_MIMO_LOGIN_ACCOUNT_BASE";
pub const ENV_PROXY: &str = "MIMO_LOGIN_PROXY";

/// Local HTTP proxy ports probed for non-CN egress (`login/start/route.js:22`).
const LOCAL_PROXY_PORTS: [u16; 8] = [10808, 10809, 7890, 7891, 1080, 1081, 8080, 8888];
/// Relay request-body cap (oracle buffers unbounded, `mimoLoginSession.js:506`).
const MAX_RELAY_BODY: usize = 16 * 1024 * 1024;

fn store() -> &'static mimo::MimoLoginStore {
    static STORE: OnceLock<mimo::MimoLoginStore> = OnceLock::new();
    STORE.get_or_init(mimo::MimoLoginStore::new)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Opaque session state (`crypto.randomUUID()`, `mimoLoginSession.js:71`).
/// 128 bits from the OS RNG, hex-encoded; never derived from secrets.
fn random_state() -> String {
    use std::io::Read;
    let mut buf = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    // Fallback: time + pid + counter through a simple xorshift expansion.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut x = (now_ms() as u64)
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, std::sync::atomic::Ordering::Relaxed);
    for b in &mut buf {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Browser-facing origin (`originOf`, `mimoLoginSession.js:56-61`): Host
/// header wins so start and relay agree; never leak a bind address.
fn origin_of(headers: &HeaderMap) -> String {
    let proto = header_str(headers, "x-forwarded-proto").unwrap_or("http");
    match header_str(headers, "host") {
        Some(host) if !host.is_empty() => format!("{proto}://{host}"),
        _ => "http://localhost:20131".to_string(),
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = header_str(headers, "cookie")?;
    raw.split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_string())
    })
}

fn session_cookie(state: &str) -> String {
    // `login/start/route.js:129-134` / `attachSessionCookie` (:150-161).
    format!(
        "{}={state}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        mimo::SESSION_COOKIE,
        mimo::SESSION_TTL_MS / 1000
    )
}

fn cleared_cookie() -> String {
    // `login/status/route.js:43`, `src/proxy.js:29`.
    format!(
        "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0",
        mimo::SESSION_COOKIE
    )
}

fn with_cookie(mut resp: Response, cookie: String) -> Response {
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

/// Shape-validate an env base override: http(s), host present, no embedded
/// credentials, no path/query/fragment (bases are origins in the oracle).
pub fn validate_base_override(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_string())
}

fn env_base(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .and_then(|v| validate_base_override(&v))
}

fn upstream_base_for(region: &str) -> String {
    env_base(ENV_UPSTREAM_BASE)
        .unwrap_or_else(|| mimo::resolve_region_base(Some(region)).to_string())
}

fn account_base() -> String {
    env_base(ENV_ACCOUNT_BASE).unwrap_or_else(|| mimo::ACCOUNT_BASE.to_string())
}

/// Extra rewrite bases: the session's upstream base when it is not one of the
/// five cluster bases (env override / mock), so callback URLs still rewrite
/// into takeover space.
fn extra_bases(sess: &mimo::MimoLoginSession) -> Vec<String> {
    if mimo::MIMO_BASES
        .iter()
        .any(|(_, b)| *b == sess.upstream_base)
    {
        Vec::new()
    } else {
        vec![sess.upstream_base.clone()]
    }
}

fn build_client(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20)); // `mimoLoginSession.js:439`
    if let Some(proxy) = proxy_url {
        // Only http(s)/socks egress (oracle: undici ProxyAgent + socks agent,
        // `mimoLoginSession.js:356-429`); reqwest covers both.
        let parsed = reqwest::Url::parse(proxy).map_err(|_| "invalid egress proxy".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
            return Err("invalid egress proxy scheme".to_string());
        }
        builder = builder
            .proxy(reqwest::Proxy::all(proxy).map_err(|_| "invalid egress proxy".to_string())?);
    }
    builder
        .build()
        .map_err(|_| "http client build failed".to_string())
}

fn set_cookie_values(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect()
}

/// Validate a redirect `Location` hop target: must resolve to the session's
/// account origin (scheme + host + port). Returns the absolute URL string.
/// Stronger than the oracle's substring check (`login/start/route.js:100`).
pub fn validate_account_location(location: &str, account_base: &str) -> Option<String> {
    let base = reqwest::Url::parse(account_base).ok()?;
    let url = base.join(location).ok()?;
    (url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default())
    .then(|| url.to_string())
}

/// First local port answering a CONNECT to account.xiaomi.com
/// (`probeLocalHttpProxy`, `login/start/route.js:24-61`).
async fn probe_local_http_proxy() -> Option<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(LOCAL_PROXY_PORTS.len());
    for port in LOCAL_PROXY_PORTS {
        let tx = tx.clone();
        tokio::spawn(async move {
            let attempt = async {
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .ok()?;
                stream
                    .write_all(
                        b"CONNECT account.xiaomi.com:443 HTTP/1.1\r\nHost: account.xiaomi.com:443\r\n\r\n",
                    )
                    .await
                    .ok()?;
                let mut buf = [0u8; 128];
                let n = stream.read(&mut buf).await.ok()?;
                let head = String::from_utf8_lossy(&buf[..n]);
                let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
                (status == 200 || status == 202).then(|| format!("http://127.0.0.1:{port}"))
            };
            if let Ok(Some(found)) = tokio::time::timeout(Duration::from_millis(500), attempt).await
            {
                let _ = tx.send(found).await;
            }
        });
    }
    drop(tx);
    tokio::time::timeout(Duration::from_millis(700), rx.recv())
        .await
        .ok()
        .flatten()
}

async fn hop(
    client: &reqwest::Client,
    sess: &mut mimo::MimoLoginSession,
    url: &str,
    ua: &str,
) -> Result<(u16, Option<String>), String> {
    // `hop` (`login/start/route.js:63-69`): manual redirects, 15s timeout.
    let mut req = client
        .get(url)
        .header(header::USER_AGENT, ua)
        .header(header::ACCEPT, "text/html,application/json,*/*")
        .timeout(Duration::from_secs(15));
    let cookies = mimo::cookie_header_for(&sess.jar, url);
    if !cookies.is_empty() {
        req = req.header(header::COOKIE, cookies);
    }
    let resp = req
        .send()
        .await
        .map_err(|_| "upstream request failed".to_string())?;
    let status = resp.status().as_u16();
    let location = resp
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let set_cookies = set_cookie_values(resp.headers());
    mimo::absorb_set_cookies(&mut sess.jar, &set_cookies, url, now_ms());
    Ok((status, location))
}

/// `POST /api/oauth/xiaomi-mimo/login/start` (`login/start/route.js:71-140`).
/// Body: `{ region: "cn" | "sgp" | "ams" | "ru" | "in" }` (default cn).
pub async fn xiaomi_mimo_login_start(
    State(_state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let region = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("region").and_then(Value::as_str).map(str::to_string));
    let region = mimo::start_region(region.as_deref());

    // Egress: MIMO_LOGIN_PROXY env > local-probe (non-CN) > direct
    // (`login/start/route.js:14-16,83-94`). Probe skipped when an upstream
    // override is configured (mock/local upstream needs no egress).
    let mut egress = std::env::var(ENV_PROXY)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    if egress.is_none() && region != "cn" && env_base(ENV_UPSTREAM_BASE).is_none() {
        egress = probe_local_http_proxy().await;
    }

    let mut sess = mimo::MimoLoginSession::new(
        random_state(),
        region,
        upstream_base_for(region),
        account_base(),
        now_ms(),
    );
    sess.proxy_url = egress;

    let client = match build_client(sess.proxy_url.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e })),
            )
                .into_response()
        }
    };

    // Hop 1: me -> account SSO (callback carries the sts callback for THIS
    // cluster) (`login/start/route.js:96-105`).
    let me_url = format!("{}/api/user/xiaomi/me", sess.upstream_base);
    let (me_status, sso_loc) = match hop(&client, &mut sess, &me_url, mimo::API_UA).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e })),
            )
                .into_response()
        }
    };
    let Some(sso_url) = sso_loc
        .as_deref()
        .and_then(|loc| validate_account_location(loc, &sess.account_base))
    else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": format!("Unexpected me response ({me_status}) — no account redirect")
            })),
        )
            .into_response();
    };

    // Hop 2: serviceLogin -> /fe/service/login SPA, seeds deviceId cookies
    // (`login/start/route.js:107-116`).
    let (login_status, page_loc) = match hop(&client, &mut sess, &sso_url, mimo::SSO_UA).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e })),
            )
                .into_response()
        }
    };
    let Some(page_url_abs) = page_loc
        .as_deref()
        .and_then(|loc| validate_account_location(loc, &sess.account_base))
    else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": format!("Unexpected serviceLogin response ({login_status})")
            })),
        )
            .into_response();
    };

    // Same-origin path for the SPA (`login/start/route.js:118-128`); the
    // session travels only in the httpOnly cookie, never in the URL.
    let origin = origin_of(&headers);
    let page = reqwest::Url::parse(&page_url_abs).expect("validated above");
    let path_and_query = match page.query() {
        Some(q) => format!("{}?{q}", page.path()),
        None => page.path().to_string(),
    };
    let extra = extra_bases(&sess);
    let extra_refs: Vec<&str> = extra.iter().map(String::as_str).collect();
    let proxied_path = mimo::rewrite_mimo_bases(
        &path_and_query,
        mimo::RewriteDirection::ToProxy,
        &origin,
        None,
        &sess.account_base,
        &extra_refs,
    );

    let state = sess.state.clone();
    store().insert(sess, now_ms());
    with_cookie(
        Json(json!({
            "success": true,
            "state": state,
            "pageUrl": proxied_path,
            "region": region,
        }))
        .into_response(),
        session_cookie(&state),
    )
}

/// `GET /api/oauth/xiaomi-mimo/login/status?state=…`
/// (`login/status/route.js:11-45`). One-shot: a `done` read consumes the
/// session and clears the cookie; the modal then persists the identity via
/// the session-only `api-key` import.
pub async fn xiaomi_mimo_login_status(
    State(_state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query_state = q.get("state").map(String::as_str).unwrap_or("");
    let cookie_state = cookie_value(&headers, mimo::SESSION_COOKIE).unwrap_or_default();
    let sess = store().get_clone(&cookie_state, now_ms());
    let Some(mut sess) = sess.filter(|s| query_state.is_empty() || s.state == query_state) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "status": "expired" }))).into_response();
    };

    // AUTHORIZATION = passToken in the jar (`login/status/route.js:19-23`).
    if sess.status != mimo::SessionStatus::Done && sess.identity().is_some() {
        sess.status = mimo::SessionStatus::Done;
        store().merge_back(sess.clone(), now_ms());
    }

    if sess.status != mimo::SessionStatus::Done {
        // Re-arm the cookie on every poll (`login/status/route.js:25-30`).
        return with_cookie(
            Json(json!({ "status": "pending", "region": sess.region })).into_response(),
            session_cookie(&sess.state),
        );
    }

    let Some(identity) = sess.identity() else {
        return with_cookie(
            Json(json!({
                "status": "error",
                "error": "session captured but passToken missing",
            }))
            .into_response(),
            session_cookie(&sess.state),
        );
    };

    // One-shot: don't let the identity linger (`login/status/route.js:40-44`).
    store().remove(&sess.state);
    with_cookie(
        Json(identity.status_payload(&sess.region)).into_response(),
        cleared_cookie(),
    )
}

/// Dashboard authentication for the relay gate (`src/proxy.js:25`,
/// `dashboardGuard.js:188-193`): valid JWT cookie or `requireLogin === false`.
async fn is_dashboard_authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    if let Some(token) = cookie_value(headers, "auth_token") {
        // Same check as auth_routes::session_from: a valid JWT is
        // not enough — password rotation bumps the session epoch,
        // and a token minted before it must not authenticate the
        // cookie relay either.
        let session = openproxy_core::lib_auth::get_dashboard_auth_session(Value::String(token))
            .await
            .unwrap_or(Value::Null);
        if !session.is_null() && crate::auth_extra_routes::session_epoch_valid(&session, &settings)
        {
            return true;
        }
    }
    settings.get("requireLogin") == Some(&Value::Bool(false))
}

/// Cookie-relay middleware (`src/proxy.js:13-69`). Only acts when the
/// `9r_mimo_login` cookie is present; everything else falls through to the
/// normal router/guard. A forged/stale cookie without dashboard auth is
/// cleared and never turns the app into an unauthenticated forwarder.
pub async fn mimo_login_proxy(
    Extension(state): Extension<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let pathname = req.uri().path().to_string();
    let Some(cookie_state) = cookie_value(req.headers(), mimo::SESSION_COOKIE) else {
        return next.run(req).await;
    };

    if !is_dashboard_authenticated(&state, req.headers()).await {
        let resp = next.run(req).await;
        return with_cookie(resp, cleared_cookie());
    }

    let Some(mut sess) = store().get_clone(&cookie_state, now_ms()) else {
        // Cookie present but expired/unknown — clear it on the way past
        // (`src/proxy.js:60-66`).
        let resp = next.run(req).await;
        return with_cookie(resp, cleared_cookie());
    };

    let origin = origin_of(req.headers());
    if mimo::is_mimo_takeover_path(&pathname) {
        // `runTakeover` (`mimoLoginSession.js:598-617`): passToken captured
        // is completion; no upstream fetch in the current oracle.
        if sess.identity().is_some() {
            sess.status = mimo::SessionStatus::Done;
        }
        let done = sess.status == mimo::SessionStatus::Done;
        store().merge_back(sess.clone(), now_ms());
        return with_cookie(takeover_page(done), session_cookie(&sess.state));
    }

    if mimo::is_account_proxy_path(&pathname) {
        return match proxy_account_request(&mut sess, req, &origin).await {
            Ok(resp) => {
                store().merge_back(sess.clone(), now_ms());
                with_cookie(resp, session_cookie(&sess.state))
            }
            Err(()) => {
                // Still merge any cookies captured before the failure.
                store().merge_back(sess, now_ms());
                (StatusCode::BAD_GATEWAY, "mimo login proxy error").into_response()
            }
        };
    }

    next.run(req).await
}

fn takeover_page(done: bool) -> Response {
    // `donePage`/`pendingPage` (`mimoLoginSession.js:619-636`).
    let (title, lines, auto_close) = if done {
        (
            "登录成功 ✅",
            vec![
                "账号会话已捕获，可以关闭此窗口。",
                "回到 9router 弹窗继续。",
            ],
            true,
        )
    } else {
        ("登录未完成", vec!["未检测到有效会话，请重试。"], false)
    };
    let paragraphs: String = lines.iter().map(|l| format!("<p>{l}</p>")).collect();
    let close = if auto_close {
        "setTimeout(function(){try{window.close()}catch(e){}},1600);"
    } else {
        ""
    };
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title}</title>\
<style>body{{font-family:system-ui,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#111;color:#eee}}\
.card{{padding:2rem 2.5rem;border-radius:12px;background:#1b1b1f;text-align:center;max-width:420px}}\
h1{{font-size:1.1rem;margin:.2rem 0 .6rem}}p{{opacity:.8;font-size:.9rem;line-height:1.6}}</style></head>\
<body><div class=\"card\"><h1>{title}</h1>{paragraphs}</div>\
<script>setTimeout(function(){{try{{window.opener&&window.opener.postMessage({{mimoSession:\"ok\"}},location.origin)}}catch(e){{}}}},300);{close}</script>\
</body></html>"
    );
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

/// Proxy one account.xiaomi.com request from the browser
/// (`proxyAccountRequest`, `mimoLoginSession.js:459-552`).
async fn proxy_account_request(
    sess: &mut mimo::MimoLoginSession,
    req: Request<Body>,
    origin: &str,
) -> Result<Response, ()> {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let req_headers = req.headers().clone();
    let body_bytes = axum::body::to_bytes(req.into_body(), MAX_RELAY_BODY)
        .await
        .map_err(|_| ())?;

    // Upstream URL on the fixed account origin; never forward our session
    // param (`mimoLoginSession.js:460-466`).
    let mut query_pairs: Vec<String> = Vec::new();
    if let Some(q) = uri.query() {
        for pair in q.split('&') {
            if pair.split('=').next() != Some("__9r_sess") {
                query_pairs.push(pair.to_string());
            }
        }
    }
    let path_and_query = if query_pairs.is_empty() {
        uri.path().to_string()
    } else {
        format!("{}?{}", uri.path(), query_pairs.join("&"))
    };
    let extra = extra_bases(sess);
    let extra_refs: Vec<&str> = extra.iter().map(String::as_str).collect();
    let upstream = mimo::de_rewrite_url(
        &format!("{}{path_and_query}", sess.account_base),
        origin,
        Some(&sess.upstream_base),
        &sess.account_base,
        &extra_refs,
    );
    // SSRF guard: de-rewriting must not move the request off the account host.
    if validate_account_location(&upstream, &sess.account_base).is_none() {
        return Err(());
    }

    // Forward browser headers minus the strip set; fix Origin/Referer to the
    // account origin (`mimoLoginSession.js:468-502`).
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut raw_origin: Option<String> = None;
    let mut raw_referer: Option<String> = None;
    for (name, value) in req_headers.iter() {
        let lower = name.as_str().to_lowercase();
        if mimo::is_stripped_upstream_header(&lower) {
            continue;
        }
        let Ok(value) = value.to_str() else { continue };
        match lower.as_str() {
            "origin" => raw_origin = Some(value.to_string()),
            "referer" => raw_referer = Some(value.to_string()),
            _ => headers.push((name.as_str().to_string(), value.to_string())),
        }
    }
    if raw_origin.is_some() {
        headers.push(("Origin".into(), sess.account_base.clone()));
    }
    let fixed_referer = raw_referer
        .as_deref()
        .and_then(|r| fix_origin_url(r, origin, &sess.account_base))
        .map(|r| {
            mimo::de_rewrite_url(
                &r,
                origin,
                Some(&sess.upstream_base),
                &sess.account_base,
                &extra_refs,
            )
        })
        .unwrap_or_else(|| format!("{}/fe/service/login", sess.account_base));
    headers.push(("Referer".into(), fixed_referer));

    // Reverse proxy-space callback params echoed in text bodies
    // (`mimoLoginSession.js:504-523`); body contents are never logged.
    let mut body = body_bytes.to_vec();
    if !body.is_empty() && method != Method::GET && method != Method::HEAD {
        let content_type = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.to_lowercase())
            .unwrap_or_default();
        if content_type.contains("urlencoded")
            || content_type.contains("json")
            || content_type.contains("text")
        {
            if let Ok(text) = std::str::from_utf8(&body) {
                let rewritten = mimo::rewrite_mimo_bases(
                    text,
                    mimo::RewriteDirection::ToUpstream,
                    origin,
                    Some(&sess.upstream_base),
                    &sess.account_base,
                    &extra_refs,
                );
                body = rewritten.into_bytes();
            }
        }
    }

    let client = build_client(sess.proxy_url.as_deref()).map_err(|_| ())?;

    // Follow same-host redirects server-side (they carry Set-Cookie we must
    // keep), max 8 hops (`mimoLoginSession.js:525-549`). Cookie header is
    // recomputed per hop from the jar (oracle computed it once, `:528`).
    let mut current = upstream;
    for hop_idx in 0..8 {
        let mut builder = client.request(
            reqwest::Method::from_bytes(method.as_str().as_bytes()).map_err(|_| ())?,
            &current,
        );
        for (k, v) in &headers {
            builder = builder.header(k, v);
        }
        let cookies = mimo::cookie_header_for(&sess.jar, &current);
        if !cookies.is_empty() {
            builder = builder.header(header::COOKIE, cookies);
        }
        if hop_idx == 0 && method != Method::GET && method != Method::HEAD {
            builder = builder.body(body.clone());
        }
        let resp = builder.send().await.map_err(|_| ())?;
        let status = resp.status();
        let set_cookies = set_cookie_values(resp.headers());
        mimo::absorb_set_cookies(&mut sess.jar, &set_cookies, &current, now_ms());
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        if status.is_redirection() {
            if let Some(loc) = location {
                if let Some(next) = validate_account_location(&loc, &sess.account_base) {
                    current = next;
                    continue;
                }
                // Cross-host redirect to mimo-server: rewrite into takeover
                // space so the browser stays on our origin (`:539-544`).
                let resolved = reqwest::Url::parse(&current)
                    .ok()
                    .and_then(|base| base.join(&loc).ok());
                if let Some(next) = resolved {
                    let host = next.host_str().unwrap_or_default();
                    let upstream_host = reqwest::Url::parse(&sess.upstream_base)
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_string))
                        .unwrap_or_default();
                    if mimo::is_mimo_server_host(host) || host == upstream_host {
                        let proxied = mimo::rewrite_mimo_bases(
                            next.as_str(),
                            mimo::RewriteDirection::ToProxy,
                            origin,
                            None,
                            &sess.account_base,
                            &extra_refs,
                        );
                        return Ok((
                            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::FOUND),
                            [
                                (header::LOCATION, proxied),
                                (header::CACHE_CONTROL, "no-store".to_string()),
                            ],
                        )
                            .into_response());
                    }
                }
                // Any other host: pass through for the browser to follow
                // (`:545-546`); the server does not fetch it.
                return Ok((
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::FOUND),
                    [(header::LOCATION, loc)],
                )
                    .into_response());
            }
        }
        return build_browser_response(sess, resp, origin, &extra_refs).await;
    }
    Err(())
}

/// `fixOriginUrl` (`mimoLoginSession.js:479-491`): same-origin referers move
/// to the account origin keeping path/query; account referers pass; others
/// are dropped in favour of the forced account referer.
fn fix_origin_url(value: &str, origin: &str, account_base: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    let our = reqwest::Url::parse(origin).ok()?;
    let account = reqwest::Url::parse(account_base).ok()?;
    if url.scheme() == our.scheme()
        && url.host_str() == our.host_str()
        && url.port_or_known_default() == our.port_or_known_default()
    {
        let mut fixed = url.clone();
        fixed.set_scheme(account.scheme()).ok()?;
        fixed.set_host(account.host_str()).ok()?;
        fixed.set_port(account.port()).ok()?;
        return Some(fixed.to_string());
    }
    if url.host_str() == account.host_str() {
        return Some(url.to_string());
    }
    None
}

/// `buildBrowserResponse` (`mimoLoginSession.js:554-592`): pass a small
/// header allow-list, force `Cache-Control: no-store`, never replay upstream
/// `Set-Cookie`, rewrite mimo/account bases in text bodies into proxy space.
async fn build_browser_response(
    sess: &mimo::MimoLoginSession,
    resp: reqwest::Response,
    origin: &str,
    extra_refs: &[&str],
) -> Result<Response, ()> {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out_headers: Vec<(String, String)> = Vec::new();
    for name in ["content-type", "etag", "last-modified", "date"] {
        if let Some(v) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
            out_headers.push((name.to_string(), v.to_string()));
        }
    }
    out_headers.push(("cache-control".into(), "no-store".into()));
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_lowercase();
    let bytes = resp.bytes().await.map_err(|_| ())?;
    let is_text = content_type.contains("text/")
        || content_type.contains("javascript")
        || content_type.contains("json");
    let body: Vec<u8> = if is_text {
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        // JSON `\/` unescape so escaped mimo bases still rewrite (`:576-581`).
        let unescaped = if content_type.contains("json") {
            raw.replace("\\/", "/")
        } else {
            raw
        };
        mimo::rewrite_mimo_bases(
            &unescaped,
            mimo::RewriteDirection::ToProxy,
            origin,
            None,
            &sess.account_base,
            extra_refs,
        )
        .into_bytes()
    } else {
        bytes.to_vec()
    };
    let mut response = (status, body).into_response();
    for (k, v) in out_headers {
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_override_validation() {
        assert_eq!(
            validate_base_override("http://127.0.0.1:9999/").as_deref(),
            Some("http://127.0.0.1:9999")
        );
        assert_eq!(
            validate_base_override("https://mimo-server-cn.xiaomimimo.com").as_deref(),
            Some("https://mimo-server-cn.xiaomimimo.com")
        );
        assert!(validate_base_override("ftp://evil.example").is_none());
        assert!(validate_base_override("https://user:pass@evil.example").is_none());
        assert!(validate_base_override("https://evil.example/path").is_none());
        assert!(validate_base_override("not a url").is_none());
    }

    #[test]
    fn account_location_validation() {
        let base = "https://account.xiaomi.com";
        assert!(validate_account_location("/fe/service/login", base).is_some());
        assert!(
            validate_account_location("https://account.xiaomi.com/pass/serviceLogin", base)
                .is_some()
        );
        // Substring lookalikes the oracle regex would have accepted:
        assert!(
            validate_account_location("https://account.xiaomi.com.evil.example/x", base).is_none()
        );
        assert!(
            validate_account_location("https://evil.example/account.xiaomi.com", base).is_none()
        );
        assert!(validate_account_location("http://account.xiaomi.com/x", base).is_none());
    }
}
