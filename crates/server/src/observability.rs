//! Request-id propagation + access logging (outermost
//! middleware).
//!
//! Before this layer the server had no correlation id at all:
//! a client reporting a failed request could not be matched to
//! anything server-side, and the only log lines were scattered
//! `eprintln!`s with no request context.
//!
//! Behavior:
//! - Inbound `x-request-id` is honored when it is safe to echo
//!   and log (1–128 visible ASCII chars, no spaces/quotes —
//!   anything else could inject fake fields into the log line
//!   or split the response header); otherwise a fresh UUID v4
//!   is generated.
//! - The id is stamped onto the request headers (replacing an
//!   invalid inbound value) and stored as a [`RequestId`]
//!   extension, so handlers that build upstream calls can
//!   propagate it. It is deliberately NOT forced into
//!   provider-specific upstream header sets: several executors
//!   mint their own per-attempt ids (codebuddy, github, …) as
//!   oracle parity, and some providers reject unknown headers.
//! - Every response carries `x-request-id`, including guard
//!   rejections, 404/405s, and static assets — this layer is
//!   added last in `build_router_with_state_and_dir`, i.e. it
//!   wraps the dashboard guard.
//! - Access log: one structured `key=value` line per request
//!   on stderr. Default is failures only (status ≥ 400 — the
//!   requests an operator actually needs to correlate, without
//!   flooding stderr with dashboard asset hits);
//!   `OPENPROXY_ACCESS_LOG=1` logs everything, `=0` disables.
//!   The query string is never logged (`?key=` carries client
//!   API keys); the path passes through
//!   `openproxy_core::redact::redact_secrets` in case a token
//!   rides in a path segment. `duration_ms` is time to
//!   response head — for streamed chat/SSE bodies the stream
//!   continues after this middleware returns.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};

/// Correlation id for the current request, available to
/// handlers as an axum extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestId(pub String);

pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// Safe to echo in a header and print unquoted in a log line:
/// bounded length, visible ASCII, no space/quote/backslash
/// (log-field injection) and no controls.
fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\')
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AccessLog {
    Off,
    Failures,
    All,
}

impl AccessLog {
    fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("1") | Some("true") | Some("yes") | Some("all") => AccessLog::All,
            Some("0") | Some("false") | Some("no") | Some("off") => AccessLog::Off,
            _ => AccessLog::Failures,
        }
    }

    fn from_env() -> Self {
        // Read once: the mode is an operator knob set at
        // process start, and per-request env reads would also
        // make tests order-dependent.
        static MODE: std::sync::OnceLock<AccessLog> = std::sync::OnceLock::new();
        *MODE
            .get_or_init(|| AccessLog::parse(std::env::var("OPENPROXY_ACCESS_LOG").ok().as_deref()))
    }

    fn should_log(self, status: StatusCode) -> bool {
        match self {
            AccessLog::Off => false,
            AccessLog::All => true,
            AccessLog::Failures => status.as_u16() >= 400,
        }
    }
}

/// One structured access-log line. Pure for tests; the caller
/// owns the `eprintln!`.
fn format_access_log(
    request_id: &str,
    method: &str,
    path: &str,
    status: StatusCode,
    duration_ms: u128,
) -> String {
    format!(
        "openproxy-server: request_id={} method={} path={} status={} duration_ms={}",
        request_id,
        method,
        openproxy_core::redact::redact_secrets(path),
        status.as_u16(),
        duration_ms
    )
}

pub async fn request_id_middleware(mut req: Request<Body>, next: Next) -> Response {
    let request_id = req
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| valid_request_id(v))
        .map(str::to_string)
        .unwrap_or_else(openproxy_db::sqlite_store::new_uuid_v4);

    // Stamp the canonical value downstream: handlers see the
    // same id the client gets back, even when the inbound one
    // was missing/invalid.
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        req.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    req.extensions_mut().insert(RequestId(request_id.clone()));

    let method = req.method().clone();
    // Path only — never the query string (`?key=` API keys,
    // OAuth `?code=`).
    let path = req.uri().path().to_string();
    let started = std::time::Instant::now();
    let mut resp = next.run(req).await;
    let status = resp.status();

    if let Ok(value) = HeaderValue::from_str(&request_id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    if AccessLog::from_env().should_log(status) {
        eprintln!(
            "{}",
            format_access_log(
                &request_id,
                method.as_str(),
                &path,
                status,
                started.elapsed().as_millis()
            )
        );
    }
    resp
}

/// Edge security headers + CORS preflight normalization
/// (round-35 sweep). Layered outermost with the request-id
/// middleware so guard rejections, 404/405s, static assets, SSE
/// streams, and proxied HTML all carry them. Existing handler /
/// upstream values are never overwritten (e.g. an upstream
/// `X-Frame-Options` forwarded by the headroom proxy wins).
///
/// - `X-Content-Type-Options: nosniff` on everything: API JSON,
///   SSE, and media responses must not be sniffed into HTML/JS
///   when a browser navigates to them directly. Handlers set
///   explicit content types everywhere, so nothing legitimate
///   relied on sniffing.
/// - `Referrer-Policy: same-origin` on everything: dashboard
///   URLs (which can carry `?key=` / OAuth codes) never leak to
///   external links; same-origin navigation keeps its referrer.
/// - `X-Frame-Options: SAMEORIGIN` on `text/html` only
///   (dashboard/login/callback shells, mimo login page,
///   headroom dashboard): clickjacking protection that still
///   allows the dashboard's own same-origin iframe. JSON/SSE
///   framing is meaningless and stays header-free, matching the
///   oracle's API surface.
/// - CORS: an `Access-Control-Allow-Headers: *` preflight answer
///   is widened to `*, Authorization`. The Fetch spec's wildcard
///   never covers `Authorization`, so the oracle's bare `*`
///   (kept pinned in the pure CORS cores) made every
///   cross-origin browser client with a Bearer key fail
///   preflight. The widening happens only here, at the wire
///   edge, and only for the exact wildcard value; origin is
///   never reflected and `Allow-Credentials` is never added
///   (the `/v1` key rides in a header, not a cookie).
///
/// Deliberately absent: HSTS (this listener is plain HTTP;
/// tunnels/reverse proxies terminate TLS and own that header),
/// CSP (the Astro shell ships inline scripts; a policy needs
/// its own audit), COOP/CORP (OAuth popups rely on
/// `window.opener`, cross-origin API embedding is a feature).
pub async fn security_headers_middleware(req: Request<Body>, next: Next) -> Response {
    let is_options = req.method() == axum::http::Method::OPTIONS;
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers
        .entry(axum::http::header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(axum::http::header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    let is_html = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/html")
        });
    if is_html {
        headers
            .entry(axum::http::header::X_FRAME_OPTIONS)
            .or_insert(HeaderValue::from_static("SAMEORIGIN"));
    }
    if is_options
        && headers
            .get(axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|v| v.to_str().ok())
            == Some("*")
    {
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("*, Authorization"),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};
    use tower::ServiceExt as _;

    #[test]
    fn request_id_validation_rejects_injection() {
        assert!(valid_request_id("550e8400-e29b-41d4-a716-446655440000"));
        assert!(valid_request_id("req_123.abc:def"));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("has space"));
        assert!(!valid_request_id("a\"b"));
        assert!(!valid_request_id("a\\b"));
        assert!(!valid_request_id("line\nbreak"));
        assert!(!valid_request_id(&"x".repeat(129)));
        assert!(valid_request_id(&"x".repeat(128)));
    }

    #[test]
    fn access_log_modes() {
        assert_eq!(AccessLog::parse(None), AccessLog::Failures);
        assert_eq!(AccessLog::parse(Some("1")), AccessLog::All);
        assert_eq!(AccessLog::parse(Some("off")), AccessLog::Off);
        assert_eq!(AccessLog::parse(Some("banana")), AccessLog::Failures);
        assert!(AccessLog::Failures.should_log(StatusCode::UNAUTHORIZED));
        assert!(!AccessLog::Failures.should_log(StatusCode::OK));
        assert!(AccessLog::All.should_log(StatusCode::OK));
        assert!(!AccessLog::Off.should_log(StatusCode::INTERNAL_SERVER_ERROR));
    }

    #[test]
    fn access_log_line_is_structured_and_redacted() {
        let line = format_access_log(
            "req-1",
            "POST",
            "/v1/chat/completions",
            StatusCode::BAD_GATEWAY,
            42,
        );
        assert_eq!(
            line,
            "openproxy-server: request_id=req-1 method=POST \
             path=/v1/chat/completions status=502 duration_ms=42"
        );
        // A token riding in a path segment never reaches stderr.
        let line = format_access_log(
            "req-2",
            "GET",
            "/api/oauth/callback/sk-abcdefgh12345678",
            StatusCode::OK,
            1,
        );
        assert!(!line.contains("sk-abcdefgh"), "{line}");
        assert!(line.contains("[redacted]"), "{line}");
    }

    fn test_app() -> Router {
        Router::new()
            .route(
                "/echo-id",
                get(|req: Request| async move {
                    let from_ext = req
                        .extensions()
                        .get::<RequestId>()
                        .map(|r| r.0.clone())
                        .unwrap_or_default();
                    let from_header = req
                        .headers()
                        .get(REQUEST_ID_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    format!("{from_ext}|{from_header}")
                }),
            )
            .route("/fail", get(|| async { StatusCode::UNAUTHORIZED }))
            .layer(axum::middleware::from_fn(request_id_middleware))
    }

    async fn call(app: Router, uri: &str, inbound: Option<&str>) -> (StatusCode, String, String) {
        let mut builder = axum::http::Request::builder().uri(uri);
        if let Some(id) = inbound {
            builder = builder.header(REQUEST_ID_HEADER, id);
        }
        let resp = app
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let echoed = resp
            .headers()
            .get(REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, echoed, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn inbound_id_is_honored_echoed_and_visible_downstream() {
        let (status, echoed, body) = call(test_app(), "/echo-id", Some("client-req-42")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(echoed, "client-req-42");
        assert_eq!(body, "client-req-42|client-req-42");
    }

    #[tokio::test]
    async fn missing_or_invalid_id_is_generated() {
        for inbound in [None, Some("has space"), Some("")] {
            let (_, echoed, body) = call(test_app(), "/echo-id", inbound).await;
            assert!(valid_request_id(&echoed), "echoed={echoed:?}");
            assert_eq!(echoed.len(), 36, "uuid v4 shape: {echoed}");
            assert_eq!(body, format!("{echoed}|{echoed}"));
        }
    }

    #[tokio::test]
    async fn error_and_404_responses_carry_request_id() {
        let (status, echoed, _) = call(test_app(), "/fail", Some("req-err")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(echoed, "req-err");
        // Unmatched route: axum's bare 404 still gets the header.
        let (status, echoed, _) = call(test_app(), "/nope", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(valid_request_id(&echoed));
    }

    #[tokio::test]
    async fn real_router_guard_rejection_carries_request_id() {
        // The layer wraps the dashboard guard in the real
        // router: an unauthenticated /api/* call is rejected
        // by the guard, and the 401 still echoes the id.
        let app = crate::build_router_with_state(None, None);
        let (status, echoed, body) = call(app, "/api/settings", Some("guard-req-1")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(echoed, "guard-req-1");
        assert!(body.contains("Unauthorized"), "{body}");
    }

    #[tokio::test]
    async fn error_envelope_redacts_echoed_provider_key() {
        // Upstream error text echoed into our envelope must not
        // hand the provider credential to the client.
        let resp = crate::v1_chat_error(
            StatusCode::UNAUTHORIZED,
            "Incorrect API key provided: sk-proj-abcdefgh12345678",
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let message = body["error"]["message"].as_str().unwrap();
        assert!(!message.contains("sk-proj-"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert!(body["error"]["type"].is_string(), "{body}");
    }
}
