//! Dashboard guard middleware — port of `dashboardGuard.js` `proxy()`
//! enforcement order:
//! 1. LOCAL_ONLY_PATHS → CLI token or local+authenticated, else 403.
//! 2. ALWAYS_PROTECTED → CLI token or valid JWT, else 401.
//! 3. Public LLM API (`/v1…`) → local / CLI token / valid api key, else 401.
//! 4. `/api/*` deny-by-default → exact public allow-list
//!    (`PUBLIC_API_ROUTES`; audit in `docs/public-routes-audit.md`),
//!    else CLI token or authenticated (JWT, or
//!    `requireLogin === false`), else 401.
//! 5. `/dashboard…` pages → tunnel block redirect, requireLogin gate,
//!    JWT check with `/login` redirect.
//!
//! The peer IP comes from the TCP socket (axum ConnectInfo stamped by
//! `into_make_service_with_connect_info` in main.rs, mirroring
//! `custom-server.js`); in oneshot tests there is no peer, treated as
//! loopback.
//!
//! Header trust: inbound `x-9r-real-ip` / `x-9r-via-proxy`
//! are only honored when `x-9r-peer-token` proves the trusted proxy
//! hop (`NINEROUTER_PEER_TOKEN`, constant-time compare). Otherwise
//! both are stripped and `x-9r-real-ip` is re-stamped from the socket
//! peer, so downstream handlers reading the stamped header cannot be
//! spoofed into locality / limiter-bucket rotation. The peer token
//! itself is always stripped before handlers run. The guard's own
//! locality decision still treats an *inbound* `x-9r-via-proxy`
//! presence as non-local (oracle `isLocalRequest` first line; fail
//! closed — spoofing it can only deny the spoofer at this layer).
//! `x-forwarded-host` / `x-forwarded-proto` (reflected into SSO
//! redirect origins and the Secure-cookie decision downstream)
//! are honored only from a trusted hop — peer-token proof, a
//! loopback peer (local tunnel/reverse-proxy), or
//! `TRUST_PROXY=true` — and only when well-formed (bare
//! authority / `http|https`); otherwise they are stripped, so a
//! direct remote caller cannot poison redirect origins.
//!
//! CORS preflight: `OPTIONS` on the public LLM surface passes
//! classification unauthenticated (browsers never send the API
//! key on a preflight; every OPTIONS handler there returns CORS
//! headers only, no data). This closes audit residual R5, whose
//! "client sends a key on the preflight" premise is impossible
//! for browser fetch. The guard's public-LLM 401 carries
//! `Access-Control-Allow-Origin: *` so browser clients can read
//! it; origin is never reflected and credentials never allowed.
//!
//! CSRF: a mutating `/api/*` request (public-LLM spellings and
//! the IdP-posted SAML ACS excepted) with browser-stamped
//! `Sec-Fetch-Site: cross-site` is rejected 403 unless it bears
//! the CLI token. SameSite=Lax already withholds the session
//! cookie cross-site, but `requireLogin=false` instances have no
//! cookie to withhold; non-browser clients send no such header
//! and are unaffected.
//!
//! After classification passes, this middleware also owns three
//! handler-level oracle behaviors that must hold on every spelling
//! (canonical + rewrite aliases) without editing each handler:
//! - JSON body depth (`openproxy_core::json_depth::check_json_depth`)
//!   for client JSON bodies on `/v1*`, `/v1beta*`, `/api/*` —
//!   serde_json's workspace-wide `unbounded_depth` otherwise lets a
//!   deeply nested body overflow the stack in parser/translator/drop.
//! - Malformed-JSON + `Missing model` oracle envelopes on the
//!   `errorResponse()` inference routes (chat/embeddings/fetch/image/
//!   search/stt/systemone/tts/video/v1beta + messages/responses/
//!   compact/api-chat), in oracle order: JSON parse → requireApiKey →
//!   missing model (video create checks the key before parsing, per
//!   `videoGeneration.js:112-117`).
//! - `settings.requireApiKey` enforcement on those inference routes
//!   even for local callers (401 `Missing API key` / `Invalid API
//!   key`, `errorResponse` envelope; Gemini-native TTS keeps its
//!   `{error:{message}}` shape and key extraction). `/v1/models`,
//!   `/v1/audio/voices`, count_tokens have no such check in the
//!   oracle and get none here.

use axum::{
    body::Body,
    extract::Request,
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::AppState;

/// Client body-size cap for the inference surface, matching the
/// oracle: `next.config.mjs` sets `proxyClientMaxBodySize` to
/// `NINEROUTER_PROXY_CLIENT_MAX_BODY_SIZE || "128mb"` so LLM
/// clients can send long-context / base64 payloads through the
/// `/v1` rewrites. The guard buffers JSON up to this cap (depth /
/// malformed / requireApiKey checks) and the router sets axum's
/// `DefaultBodyLimit` to the same value, so downstream `Json` /
/// `Bytes` / `Multipart` extractors agree instead of 413-ing at
/// axum's 2 MiB default. Deliberate tradeoff (oracle parity): a
/// single request may buffer ~128 MiB in the guard plus the
/// extractor's copy; operators can lower it via the env var.
pub(crate) const DEFAULT_MAX_CLIENT_BODY: usize = 128 * 1024 * 1024;

/// Effective client body cap: `NINEROUTER_PROXY_CLIENT_MAX_BODY_SIZE`
/// parsed like the oracle's `bytes` size strings (`"128mb"`,
/// `"512kb"`, plain byte count), else the 128 MiB default. An
/// unparseable value falls back to the default rather than
/// refusing to start.
pub(crate) fn max_client_body_bytes() -> usize {
    std::env::var("NINEROUTER_PROXY_CLIENT_MAX_BODY_SIZE")
        .ok()
        .and_then(|v| parse_body_size(&v))
        .unwrap_or(DEFAULT_MAX_CLIENT_BODY)
}

/// `bytes`-package size parsing: optional decimal + `b|kb|mb|gb|tb`
/// suffix (1024-based, case-insensitive); bare number = bytes.
fn parse_body_size(raw: &str) -> Option<usize> {
    let raw = raw.trim().to_ascii_lowercase();
    let (num, mult) = [
        ("tb", 1024usize.pow(4)),
        ("gb", 1024usize.pow(3)),
        ("mb", 1024usize.pow(2)),
        ("kb", 1024usize),
        ("b", 1usize),
    ]
    .iter()
    .find_map(|(suffix, mult)| raw.strip_suffix(suffix).map(|n| (n.trim(), *mult)))
    .unwrap_or((raw.as_str(), 1));
    let value: f64 = num.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let bytes = value * mult as f64;
    if bytes > usize::MAX as f64 {
        return None;
    }
    Some(bytes as usize)
}

/// Generic `/api/*` JSON stays at axum's old 2 MiB: dashboard
/// handlers never take long-context payloads, and buffering more
/// there (incl. public login routes) would only widen the
/// unauthenticated memory surface. (Non-JSON `/api/*` bodies, e.g.
/// backup import, follow the router-wide `DefaultBodyLimit`.)
const MAX_API_JSON_BODY: usize = 2 * 1024 * 1024;

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// `URLSearchParams` decoding: percent-decode once, `+` is space.
/// Invalid percent sequences / non-UTF8 stay literal-ish (lossy),
/// matching the oracle's never-throw query parsing.
pub(crate) fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    }
                };
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push((hi << 4) | lo);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decoded `?key=` (oracle `extractApiKey` reads it through
/// `URLSearchParams`, so `sk%2D…` and `sk-…` are the same key).
fn query_key_decoded(uri: &axum::http::Uri) -> Option<String> {
    uri.query()?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (percent_decode_query_value(k) == "key").then(|| percent_decode_query_value(v))
    })
}

/// Rewrite a `?key=<encoded>` pair to its decoded spelling when the
/// decoded key is query-safe, so any downstream raw `?key=` reader
/// sees exactly the key the guard validated — a restricted key
/// cannot hide behind `sk%2D…` spelling locally. Keys whose decoded
/// form contains query metacharacters (`&`, `=`, `#`, `+`, `%`,
/// space, non-ASCII) are left encoded; handler call sites decode
/// via `key_access::query_key_owned`, so they agree either way.
fn normalize_query_key(req: &mut Request<Body>) {
    let Some(query) = req.uri().query().map(str::to_string) else {
        return;
    };
    let mut changed = false;
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| {
            let Some((k, v)) = pair.split_once('=') else {
                return pair.to_string();
            };
            if percent_decode_query_value(k) != "key" {
                return pair.to_string();
            }
            let decoded = percent_decode_query_value(v);
            let safe = !decoded.is_empty()
                && decoded.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':' | b'@')
                });
            if safe && decoded != v {
                changed = true;
                format!("key={decoded}")
            } else {
                pair.to_string()
            }
        })
        .collect();
    if !changed {
        return;
    }
    let path = req.uri().path().to_string();
    if let Ok(uri) = format!("{path}?{}", pairs.join("&")).parse::<axum::http::Uri>() {
        *req.uri_mut() = uri;
    }
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let cookie = header_str(headers, "cookie")?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == "auth_token" {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

struct Ctx {
    headers: HeaderMap,
    peer_ip: String,
    trusted_peer: bool,
    /// Inbound `x-9r-via-proxy` was present (before stripping).
    via_proxy_inbound: bool,
}

impl Ctx {
    fn is_local(&self) -> bool {
        // Oracle dashboardGuard.js isLocalRequest: any x-9r-via-proxy
        // header => not local, no peer-token proof required (fail
        // closed; spoofing it can only deny the spoofer).
        // Trusted peer hop: real client IP is x-9r-real-ip; otherwise
        // the socket peer we stamped ourselves.
        let real_ip = if self.trusted_peer {
            header_str(&self.headers, "x-9r-real-ip").unwrap_or(&self.peer_ip)
        } else {
            &self.peer_ip
        };
        openproxy_core::lib_auth::is_local_request(
            self.via_proxy_inbound,
            true, // we are the peer stamper (socket peer below)
            Some(real_ip),
            header_str(&self.headers, "host"),
            header_str(&self.headers, "origin"),
        )
    }

    fn cli_token_valid(&self) -> bool {
        let Some(token) = header_str(&self.headers, "x-9r-cli-token") else {
            return false;
        };
        openproxy_core::lib_auth::constant_time_eq(
            token,
            &openproxy_db::sqlite_store::consistent_machine_id_in(
                &openproxy_db::sqlite_store::data_dir(),
                "9r-cli-auth",
            ),
        )
    }

    /// Valid dashboard JWT whose session `epoch` claim is still
    /// current (password rotation bumps `settings.tokenEpoch` and
    /// thereby invalidates every previously minted session).
    async fn has_jwt(&self, settings: &Value) -> bool {
        let Some(token) = cookie_token(&self.headers) else {
            return false;
        };
        let session = openproxy_core::lib_auth::get_dashboard_auth_session(Value::String(token))
            .await
            .unwrap_or(Value::Null);
        !session.is_null() && crate::auth_extra_routes::session_epoch_valid(&session, settings)
    }

    fn host_only(&self) -> String {
        let host = header_str(&self.headers, "host").unwrap_or("");
        let host = host.rsplit('@').next().unwrap_or(host);
        if let Some(rest) = host.strip_prefix('[') {
            return rest.split(']').next().unwrap_or("").to_lowercase();
        }
        host.split(':').next().unwrap_or(host).to_lowercase()
    }
}

async fn is_authenticated(state: &AppState, ctx: &Ctx) -> bool {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    if ctx.has_jwt(&settings).await {
        return true;
    }
    settings.get("requireLogin") == Some(&Value::Bool(false))
}

fn unauthorized(msg: &str) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": msg}))).into_response()
}

/// Oracle `errorResponse(status, message)`:
/// `{error:{message,type,code}}` + `Access-Control-Allow-Origin: *`.
fn error_response(status: StatusCode, message: &str) -> Response {
    let body = openproxy_core::errors::build_error_body(
        &json!(status.as_u16()),
        &json!(openproxy_core::redact::redact_secrets(message)),
    )
    .to_value();
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    resp
}

fn redirect_login() -> Response {
    let mut resp = StatusCode::TEMPORARY_REDIRECT.into_response();
    resp.headers_mut().insert(
        header::LOCATION,
        axum::http::HeaderValue::from_static("/login"),
    );
    resp
}

/// The complete unauthenticated `/api/*` allow-list: exact
/// `(method, path)` pairs, nothing else. `HEAD` is implied wherever
/// `GET` is listed (axum `get` routes answer `HEAD`).
///
/// This deliberately does NOT reuse the oracle's prefix table
/// (`lib_auth::PUBLIC_API_PATHS`, kept as the classification record):
/// prefix matching made every current *and future* subroute of e.g.
/// `/api/auth/oidc` or `/api/version` public by default, which is how
/// the SSO config-test endpoints (`oidc/test`, `saml/test` — caller-
/// supplied issuer fetch + stored-secret fallback) ended up reachable
/// unauthenticated. With an exact table, adding a handler under a
/// formerly-public prefix is deny-by-default until a row is added
/// here with a justification in `docs/public-routes-audit.md`.
/// `/api/version/update` + `/api/version/shutdown` stay behind
/// `ALWAYS_PROTECTED` (checked earlier) and are not listed.
const PUBLIC_API_ROUTES: &[(&str, &[Method])] = &[
    // Liveness probe; body is `{"ok":true}`.
    ("/api/health", &[Method::GET, Method::OPTIONS]),
    // Plain-text bootstrap marker (`Initialized`).
    ("/api/init", &[Method::GET]),
    // Sets the caller's own `locale` cookie (validated value).
    ("/api/locale", &[Method::POST]),
    // Credential check itself (login limiter + tunnel gate inside).
    ("/api/auth/login", &[Method::POST]),
    // Cookie clearing; epoch revoke gated on a valid session inside.
    ("/api/auth/logout", &[Method::POST]),
    // Login-page bootstrap: auth mode / SSO labels / own session.
    ("/api/auth/status", &[Method::GET]),
    // SSO start/callback/ACS/metadata: IdP-facing by design; the
    // issuer/IdP comes from operator settings, never the caller.
    ("/api/auth/oidc/login", &[Method::GET]),
    ("/api/auth/oidc/callback", &[Method::GET]),
    ("/api/auth/saml/start", &[Method::GET]),
    ("/api/auth/saml/acs", &[Method::POST]),
    ("/api/auth/saml/metadata", &[Method::GET]),
    // Version/update banner (no download URL or secret in payload).
    ("/api/version", &[Method::GET]),
    // Login-page gate flag (+ tunnel/tailscale URLs; see audit doc).
    ("/api/settings/require-login", &[Method::GET]),
    // Static provider/model metadata for pre-login catalog preload.
    ("/api/catalog", &[Method::GET]),
];

fn is_public_api_route(method: &Method, pathname: &str) -> bool {
    PUBLIC_API_ROUTES.iter().any(|(path, methods)| {
        *path == pathname
            && (methods.contains(method)
                || (*method == Method::HEAD && methods.contains(&Method::GET)))
    })
}

/// Routes that never need the guard: static dashboard assets only,
/// prefix-scoped (a path merely *ending* in `.js`/`.css`/… is not
/// static — `/api/settings.js` must stay guarded) plus the health
/// probe. The SPA fallback owns `/`.
fn skip_guard(pathname: &str) -> bool {
    pathname == "/health"
        || pathname == "/favicon.svg"
        || pathname == "/globe.svg"
        || pathname == "/sw.js"
        || pathname.starts_with("/_astro/")
        || pathname.starts_with("/assets/")
        || pathname.starts_with("/i18n/")
        || pathname.starts_with("/icons/")
        || pathname.starts_with("/providers/")
}

/// Canonical inference path for rewrite aliases (oracle
/// `next.config.mjs` rewrites + `missing_api_routes::rewrite_alias_path`):
/// `/api/v1/*` is the Next app-dir spelling of `/v1/*`, `/v1/v1/*`
/// doubles the prefix, `/codex/*` + `/responses` are responses,
/// `/systemone` is systemone, `/api/v1beta/*` is `/v1beta/*`.
fn canonical_path(pathname: &str) -> String {
    match pathname {
        "/v1" | "/v1/v1" | "/api/v1" => return "/v1/models".to_string(),
        "/responses" => return "/v1/responses".to_string(),
        "/systemone" => return "/v1/systemone".to_string(),
        _ => {}
    }
    if let Some(rest) = pathname.strip_prefix("/v1/v1/") {
        return format!("/v1/{rest}");
    }
    if pathname.starts_with("/codex/") {
        return "/v1/responses".to_string();
    }
    if let Some(rest) = pathname.strip_prefix("/api/v1beta/") {
        return format!("/v1beta/{rest}");
    }
    if let Some(rest) = pathname.strip_prefix("/api/v1/") {
        return format!("/v1/{rest}");
    }
    pathname.to_string()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Inference {
    /// handleChat routes: chat/messages/responses/compact/api-chat.
    Chat,
    Embeddings,
    Image,
    Tts,
    Stt,
    Search,
    Fetch,
    Systemone,
    VideoCreate,
    VideoGet,
    V1beta,
}

impl Inference {
    /// JSON `model` required after the key check (oracle handlers).
    fn model_required(self) -> bool {
        matches!(
            self,
            Inference::Chat
                | Inference::Embeddings
                | Inference::Image
                | Inference::Tts
                | Inference::Systemone
        )
    }
}

/// Inference routes whose oracle handler enforces `requireApiKey`.
/// Models/voices/count_tokens deliberately absent (no oracle check).
fn inference_route(method: &Method, canonical: &str) -> Option<Inference> {
    if *method == Method::GET {
        // handleVideoGet (videoGeneration.js:225) checks the key too.
        if let Some(id) = canonical.strip_prefix("/v1/videos/") {
            if !id.is_empty() && !id.contains('/') {
                return Some(Inference::VideoGet);
            }
        }
        return None;
    }
    if *method != Method::POST {
        return None;
    }
    Some(match canonical {
        "/v1/chat/completions"
        | "/v1/messages"
        | "/v1/responses"
        | "/v1/responses/compact"
        | "/v1/api/chat" => Inference::Chat,
        "/v1/embeddings" => Inference::Embeddings,
        "/v1/images/generations" => Inference::Image,
        "/v1/audio/speech" => Inference::Tts,
        "/v1/audio/transcriptions" => Inference::Stt,
        "/v1/search" => Inference::Search,
        "/v1/web/fetch" => Inference::Fetch,
        "/v1/systemone" => Inference::Systemone,
        "/v1/videos/generations" | "/v1/videos/edits" | "/v1/videos/extensions" => {
            Inference::VideoCreate
        }
        _ if canonical.starts_with("/v1beta/models/") => Inference::V1beta,
        _ => return None,
    })
}

/// JS truthiness for `settings.requireApiKey`.
fn settings_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `requireApiKey` verdict: `Some(response)` rejects. `native_tts`
/// selects the Gemini-native extraction (no `x-api-key`) and its
/// `{error:{message}}` envelope.
fn require_api_key(
    state: &AppState,
    ctx: &Ctx,
    query_key: Option<&str>,
    native_tts: bool,
) -> Option<Response> {
    // Fail closed when settings cannot be read: the DB default is
    // requireApiKey=true, and a store error must not open inference.
    let required = match state.store.get_settings() {
        Ok(settings) => settings_truthy(settings.get("requireApiKey")),
        Err(_) => true,
    };
    if !required {
        return None;
    }
    let api_key = openproxy_core::lib_auth::extract_api_key(
        header_str(&ctx.headers, "authorization"),
        if native_tts {
            None
        } else {
            header_str(&ctx.headers, "x-api-key")
        },
        header_str(&ctx.headers, "x-goog-api-key"),
        query_key,
    );
    let reject = |message: &str| -> Response {
        if native_tts {
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": {"message": message}})),
            )
                .into_response();
            resp.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                axum::http::HeaderValue::from_static("*"),
            );
            resp
        } else {
            error_response(StatusCode::UNAUTHORIZED, message)
        }
    };
    match api_key {
        // Empty `Bearer ` extracts as "" in the oracle and
        // `!apiKey` makes it "Missing", not "Invalid" (chat.js:80).
        None => Some(reject("Missing API key")),
        Some(key) if key.is_empty() => Some(reject("Missing API key")),
        Some(key) if state.store.validate_api_key(&key).unwrap_or(false) => None,
        Some(_) => Some(reject("Invalid API key")),
    }
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    header_str(headers, "content-type").is_some_and(|ct| {
        let ct = ct.to_ascii_lowercase();
        ct.contains("application/json") || ct.contains("+json")
    })
}

fn is_multipart(headers: &HeaderMap) -> bool {
    header_str(headers, "content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("multipart/form-data"))
}

/// Bare `host[:port]` / `[ipv6][:port]` authority, nothing else:
/// no userinfo, path, query, list commas, or whitespace may ride
/// into a redirect origin built from `x-forwarded-host`.
fn valid_forwarded_host(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value.len() > 255 {
        return false;
    }
    let (host, port, bracketed) = if let Some(rest) = value.strip_prefix('[') {
        let Some((addr, tail)) = rest.split_once(']') else {
            return false;
        };
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (addr, port, true)
    } else {
        match value.rsplit_once(':') {
            Some((h, p)) => (h, Some(p), false),
            None => (value, None, false),
        }
    };
    if let Some(port) = port {
        if port.is_empty()
            || !(port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p)))
        {
            return false;
        }
    }
    !host.is_empty()
        && host.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_') || (bracketed && b == b':')
        })
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && !host.contains("..")
}

/// `x-forwarded-proto` is only ever `http` or `https` here.
fn valid_forwarded_proto(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "http" | "https")
}

pub async fn dashboard_guard(
    axum::extract::Extension(state): axum::extract::Extension<AppState>,
    peer_ext: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let pathname = req.uri().path().to_string();
    // No peer in oneshot tests: treated as loopback (see module docs).
    let peer_ip = peer_ext
        .as_ref()
        .map_or_else(|| "127.0.0.1".to_string(), |e| e.0 .0.ip().to_string());

    // Peer-token proof gates trusting inbound real-ip/via-proxy.
    let env_token = std::env::var("NINEROUTER_PEER_TOKEN").unwrap_or_default();
    let trusted_peer = !env_token.is_empty()
        && header_str(req.headers(), "x-9r-peer-token")
            .is_some_and(|h| openproxy_core::lib_auth::constant_time_eq(h, &env_token));
    let via_proxy_inbound = req.headers().contains_key("x-9r-via-proxy");
    let ctx = Ctx {
        headers: req.headers().clone(),
        peer_ip: peer_ip.clone(),
        trusted_peer,
        via_proxy_inbound,
    };

    // Strip/stamp before any handler (or static fallback) sees the
    // request: the peer token never travels downstream; unproven
    // real-ip/via-proxy are replaced by the socket peer.
    {
        let headers = req.headers_mut();
        headers.remove("x-9r-peer-token");
        if !trusted_peer {
            headers.remove("x-9r-via-proxy");
            headers.remove("x-9r-real-ip");
            if let Ok(v) = axum::http::HeaderValue::from_str(&peer_ip) {
                headers.insert("x-9r-real-ip", v);
            }
        }
        // Forwarded host/proto are reflected into SSO redirect
        // origins + the Secure-cookie decision. Honor them only
        // from a trusted hop (peer-token proof, loopback peer =
        // local tunnel/reverse-proxy, or operator TRUST_PROXY)
        // and only when well-formed; a direct remote caller
        // spoofing them gets them stripped, never reflected.
        let peer_loopback = peer_ip
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        let forwarded_trusted =
            trusted_peer || peer_loopback || std::env::var("TRUST_PROXY").as_deref() == Ok("true");
        if !forwarded_trusted
            || !header_str(headers, "x-forwarded-host").is_some_and(valid_forwarded_host)
        {
            headers.remove("x-forwarded-host");
        }
        if !forwarded_trusted
            || !header_str(headers, "x-forwarded-proto").is_some_and(valid_forwarded_proto)
        {
            headers.remove("x-forwarded-proto");
        }
    }
    normalize_query_key(&mut req);

    if skip_guard(&pathname) {
        return next.run(req).await;
    }
    let state_ref: &AppState = &state;
    let query_key = query_key_decoded(req.uri());

    // Classification (oracle dashboardGuard order). `None` = allowed
    // to proceed to the JSON/inference stage below.
    let denied: Option<Response> = 'classify: {
        // 1. Local-only gate.
        if openproxy_core::lib_auth::LOCAL_ONLY_PATHS
            .iter()
            .any(|p| pathname.starts_with(p))
        {
            let ok = ctx.cli_token_valid()
                || (ctx.is_local() && is_authenticated(state_ref, &ctx).await);
            if !ok {
                break 'classify Some(
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error": "Local only: CLI token required"})),
                    )
                        .into_response(),
                );
            }
            break 'classify None;
        }

        // 2. Always protected.
        if openproxy_core::lib_auth::ALWAYS_PROTECTED
            .iter()
            .any(|p| pathname.starts_with(p))
        {
            let settings = state_ref.store.get_settings().unwrap_or(Value::Null);
            if ctx.cli_token_valid() || ctx.has_jwt(&settings).await {
                break 'classify None;
            }
            break 'classify Some(unauthorized("Unauthorized"));
        }

        // (No SSO config-test special case anymore: `oidc/test` +
        // `saml/test` are dashboard settings tools — caller-supplied
        // issuer fetch + stored-secret fallback — and the exact
        // `PUBLIC_API_ROUTES` table in step 4 simply does not list
        // them, so they get the generic authenticated rule. That
        // closes the whole prefix-spill class, not just those two.)

        // 3. Public LLM API. `/systemone` is not a guard prefix in
        // the oracle, but its handler is the systemone inference
        // handler; the alias handler re-checks locality itself, and
        // requireApiKey below applies either way.
        if openproxy_core::lib_auth::is_public_llm_api(&pathname) {
            // CORS preflight: browsers never send the API key on
            // OPTIONS, and every OPTIONS handler on this surface
            // returns CORS headers only (no data, no side
            // effect), so classification must not demand a key.
            // Unknown spellings still end at 404/405 routing.
            if *req.method() == Method::OPTIONS {
                break 'classify None;
            }
            if ctx.is_local() || ctx.cli_token_valid() {
                break 'classify None;
            }
            let api_key = openproxy_core::lib_auth::extract_api_key(
                header_str(&ctx.headers, "authorization"),
                header_str(&ctx.headers, "x-api-key"),
                header_str(&ctx.headers, "x-goog-api-key"),
                query_key.as_deref(),
            );
            if api_key
                .as_deref()
                .is_some_and(|key| state_ref.store.validate_api_key(key).unwrap_or(false))
            {
                break 'classify None;
            }
            // String envelope is oracle parity; ACAO `*` (never
            // reflected, never credentialed) lets browser clients
            // read the rejection instead of a CORS error.
            let mut resp = unauthorized("API key required for remote API access");
            resp.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                axum::http::HeaderValue::from_static("*"),
            );
            break 'classify Some(resp);
        }

        // 4. /api/* deny-by-default, exact public allow-list only.
        if pathname.starts_with("/api/") {
            if is_public_api_route(req.method(), &pathname) {
                break 'classify None;
            }
            if ctx.cli_token_valid() || is_authenticated(state_ref, &ctx).await {
                break 'classify None;
            }
            break 'classify Some(unauthorized("Unauthorized"));
        }

        // 5. Dashboard pages.
        if pathname.starts_with("/dashboard") {
            let settings = state_ref.store.get_settings().unwrap_or(Value::Null);
            let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
            let tunnel_access = settings.get("tunnelDashboardAccess") == Some(&Value::Bool(true));
            if !tunnel_access {
                let host = ctx.host_only();
                let host_of = |url: &str| -> String {
                    url.split("://")
                        .nth(1)
                        .unwrap_or("")
                        .split('/')
                        .next()
                        .unwrap_or("")
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .to_lowercase()
                };
                let tunnel_host = settings
                    .get("tunnelUrl")
                    .and_then(Value::as_str)
                    .map(host_of)
                    .unwrap_or_default();
                let tailscale_host = settings
                    .get("tailscaleUrl")
                    .and_then(Value::as_str)
                    .map(host_of)
                    .unwrap_or_default();
                if (!tunnel_host.is_empty() && host == tunnel_host)
                    || (!tailscale_host.is_empty() && host == tailscale_host)
                {
                    break 'classify Some(redirect_login());
                }
            }
            if !require_login || ctx.has_jwt(&settings).await {
                break 'classify None;
            }
            break 'classify Some(redirect_login());
        }

        None
    };
    if let Some(resp) = denied {
        return resp;
    }

    // CSRF (see module docs): browser-stamped cross-site
    // mutations on the cookie/no-login `/api/*` surface. The
    // SAML ACS is cross-site by design (IdP form POST, assertion
    // verified in-handler); public-LLM spellings are API-key
    // auth where cross-site browser clients are the point; the
    // CLI token is a custom header a cross-site form cannot set.
    if pathname.starts_with("/api/")
        && pathname != "/api/auth/saml/acs"
        && !openproxy_core::lib_auth::is_public_llm_api(&pathname)
        && matches!(
            *req.method(),
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        )
        && header_str(req.headers(), "sec-fetch-site")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"))
        && !ctx.cli_token_valid()
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "Cross-site request forbidden"})),
        )
            .into_response();
    }

    // JSON depth / malformed / requireApiKey / missing-model stage.
    let canonical = canonical_path(&pathname);
    let inference = inference_route(req.method(), &canonical);
    let count_tokens = *req.method() == Method::POST && canonical == "/v1/messages/count_tokens";
    // errorResponse() routes: inference (except STT multipart and
    // v1beta, which have their own parse envelopes) + count_tokens
    // (string envelope, handled separately below).
    let error_response_route = matches!(
        inference,
        Some(
            Inference::Chat
                | Inference::Embeddings
                | Inference::Image
                | Inference::Tts
                | Inference::Search
                | Inference::Fetch
                | Inference::Systemone
                | Inference::VideoCreate
        )
    );

    // Video create/get check the key before reading the body
    // (videoGeneration.js:112-117,225-227); STT parses multipart
    // first in the oracle, but the guard cannot validate the form
    // without consuming it — key-first there only changes the
    // malformed-multipart + missing-key corner from 400 to 401.
    if matches!(
        inference,
        Some(Inference::VideoCreate | Inference::VideoGet | Inference::Stt)
    ) {
        if let Some(resp) = require_api_key(state_ref, &ctx, query_key.as_deref(), false) {
            return resp;
        }
    }

    let body_method = matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let json_scope = canonical.starts_with("/v1/")
        || canonical.starts_with("/v1beta/")
        || pathname.starts_with("/api/");
    // The headroom proxy forwards bytes unparsed; buffering it here
    // would only add a copy (and a cap) to a streaming-shaped route.
    let proxy_forward = pathname.starts_with("/api/headroom/proxy/");
    let buffer_json = body_method
        && json_scope
        && !proxy_forward
        && (!is_multipart(req.headers())
            || (error_response_route && inference != Some(Inference::VideoCreate))
            || count_tokens)
        && (is_json_content_type(req.headers())
            || error_response_route
            || count_tokens
            || inference == Some(Inference::V1beta));

    if buffer_json {
        let cap = if canonical.starts_with("/v1/") || canonical.starts_with("/v1beta/") {
            max_client_body_bytes()
        } else {
            MAX_API_JSON_BODY
        };
        let too_large = |error_response_route: bool| {
            if error_response_route {
                error_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large")
            } else {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({"error": "Request body too large"})),
                )
                    .into_response()
            }
        };
        // Declared length over the cap: reject before buffering a
        // single byte (a 128 MiB /v1 body otherwise sits in memory
        // just to be refused).
        if header_str(req.headers(), "content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .is_some_and(|len| len > cap)
        {
            return too_large(error_response_route);
        }
        let (mut parts, body) = req.into_parts();
        let bytes = match axum::body::to_bytes(body, cap + 1).await {
            Ok(b) if b.len() <= cap => b,
            Ok(_) => return too_large(error_response_route),
            // `to_bytes` errors once the stream passes cap+1, so an
            // undeclared (chunked) oversized body lands here, not
            // in the Ok arm — it is a 413, not malformed JSON.
            // axum boxes http-body-util's LengthLimitError; its
            // Display is the stable discriminator available without
            // a direct dependency on that crate.
            Err(e) if e.to_string().contains("length limit") => {
                return too_large(error_response_route);
            }
            Err(_) => {
                return if error_response_route {
                    error_response(StatusCode::BAD_REQUEST, "Invalid JSON body")
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "Invalid JSON body"})),
                    )
                        .into_response()
                };
            }
        };

        // Depth first: never hand an unbounded-depth body to a
        // serde_json parser (handler extractors included).
        if openproxy_core::json_depth::check_json_depth(&bytes).is_err() {
            return if error_response_route {
                error_response(StatusCode::BAD_REQUEST, "Invalid JSON body")
            } else if count_tokens {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Invalid JSON body"})),
                )
                    .into_response()
            } else if inference == Some(Inference::V1beta) {
                v1beta_parse_error()
            } else {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Invalid JSON body"})),
                )
                    .into_response()
            };
        }

        // Malformed JSON: only the routes whose oracle handler
        // parses the body itself get the guard envelope; generic
        // /api/* keeps each handler's existing rejection shape.
        let parsed: Option<Value> =
            if error_response_route || count_tokens || inference == Some(Inference::V1beta) {
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(v) => Some(v),
                    Err(_) => {
                        return if count_tokens {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"error": "Invalid JSON body"})),
                            )
                                .into_response()
                        } else if inference == Some(Inference::V1beta) {
                            v1beta_parse_error()
                        } else {
                            error_response(StatusCode::BAD_REQUEST, "Invalid JSON body")
                        };
                    }
                }
            } else {
                None
            };

        // requireApiKey after JSON parse (oracle handler order),
        // except video/STT which were checked above.
        if let Some(kind) = inference.filter(|k| {
            !matches!(
                k,
                Inference::VideoCreate | Inference::VideoGet | Inference::Stt
            )
        }) {
            let native_tts = kind == Inference::V1beta
                && parsed.as_ref().is_some_and(|body| {
                    let rest = canonical
                        .strip_prefix("/v1beta/models/")
                        .unwrap_or_default();
                    let segments: Vec<String> = rest.split('/').map(str::to_string).collect();
                    let (model, _, _) =
                        openproxy_gateway::v1beta_models_path::parse_path(&segments);
                    openproxy_gateway::v1beta_models_path::is_gemini_native_tts_request(
                        &model, body,
                    )
                });
            if let Some(resp) = require_api_key(state_ref, &ctx, query_key.as_deref(), native_tts) {
                return resp;
            }
            // Missing model after the key check (chat.js:90-93 et al).
            // Non-object bodies have no model, same as the handlers'
            // `v1_str` extraction.
            if kind.model_required()
                && parsed
                    .as_ref()
                    .and_then(|b| b.get("model"))
                    .and_then(Value::as_str)
                    .is_none_or(|m| m.is_empty())
            {
                return error_response(StatusCode::BAD_REQUEST, "Missing model");
            }
        }

        // Oracle handlers parse the body regardless of content-type
        // (`request.json()`); make the axum Json extractor agree.
        if (error_response_route || inference == Some(Inference::V1beta))
            && !is_json_content_type(&parts.headers)
        {
            parts.headers.insert(
                header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/json"),
            );
        }
        req = Request::from_parts(parts, Body::from(bytes));
    } else if inference.is_some_and(|k| {
        !matches!(
            k,
            Inference::VideoCreate | Inference::VideoGet | Inference::Stt
        )
    }) {
        // Inference route without a JSON body to buffer (e.g. no
        // content-type and an empty body on a non-errorResponse
        // spelling): the key check still applies. Malformed/missing
        // handling stays with the handler in this corner.
        if let Some(resp) = require_api_key(state_ref, &ctx, query_key.as_deref(), false) {
            return resp;
        }
    }

    next.run(req).await
}

/// v1beta route parse failure: the oracle wraps `request.json()` in
/// the route try/catch → 500 `{error:{message,code:500}}`
/// (`v1beta/models/[...path]/route.js:87,119-125`).
fn v1beta_parse_error() -> Response {
    let mut resp = (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": {"message": "Invalid JSON body", "code": 500}})),
    )
        .into_response();
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(headers: &[(&str, &str)], peer_ip: &str) -> Ctx {
        let mut map = HeaderMap::new();
        for (k, v) in headers {
            map.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        Ctx {
            via_proxy_inbound: map.contains_key("x-9r-via-proxy"),
            headers: map,
            peer_ip: peer_ip.to_string(),
            trusted_peer: false,
        }
    }

    #[test]
    fn forwarded_host_proto_validation() {
        for ok in [
            "tunnel.example",
            "tunnel.example:8443",
            "localhost:20128",
            "127.0.0.1:20128",
            "[::1]:20128",
            "[2001:db8::1]",
        ] {
            assert!(valid_forwarded_host(ok), "{ok}");
        }
        for bad in [
            "",
            "evil.example@real.example",
            "evil.example/path",
            "evil.example?x=1",
            "evil.example, real.example",
            "evil example",
            "host:",
            "host:0",
            "host:65536",
            "host:abc",
            "a:b:c",
            "[::1]xyz",
            "[not-an-ip]",
            "-bad.example",
            "bad..example",
        ] {
            assert!(!valid_forwarded_host(bad), "{bad}");
        }
        assert!(valid_forwarded_proto("https"));
        assert!(valid_forwarded_proto(" HTTP "));
        assert!(!valid_forwarded_proto("javascript"));
        assert!(!valid_forwarded_proto("https://evil.example"));
        assert!(!valid_forwarded_proto("https, http"));
    }

    #[test]
    fn via_proxy_header_without_peer_token_is_not_local() {
        // E2E bug 4 / oracle isLocalRequest: header presence alone
        // denies local no-key access, even from a loopback socket.
        assert!(!ctx(&[("x-9r-via-proxy", "1")], "127.0.0.1").is_local());
        assert!(!ctx(&[("x-9r-via-proxy", "")], "127.0.0.1").is_local());
    }

    #[test]
    fn genuine_loopback_without_via_proxy_is_local() {
        assert!(ctx(&[], "127.0.0.1").is_local());
        assert!(ctx(&[("origin", "http://localhost:4623")], "::1").is_local());
        assert!(!ctx(&[("origin", "https://evil.example")], "127.0.0.1").is_local());
        assert!(!ctx(&[], "203.0.113.9").is_local());
        // Spoofed real-ip without peer proof is ignored.
        assert!(!ctx(&[("x-9r-real-ip", "127.0.0.1")], "203.0.113.9").is_local());
    }

    #[test]
    fn skip_guard_is_prefix_scoped() {
        assert!(skip_guard("/_astro/app.js"));
        assert!(skip_guard("/assets/logo.png"));
        assert!(skip_guard("/i18n/en.json"));
        assert!(skip_guard("/icons/app.svg"));
        assert!(skip_guard("/providers/openai.png"));
        assert!(skip_guard("/health"));
        assert!(skip_guard("/favicon.svg"));
        assert!(skip_guard("/globe.svg"));
        assert!(skip_guard("/sw.js"));
        assert!(!skip_guard("/providers"));
        assert!(!skip_guard("/healthz"));
        assert!(!skip_guard("/api/settings.js"));
        assert!(!skip_guard("/v1/models.js"));
        assert!(!skip_guard("/dashboard.js"));
        assert!(!skip_guard("/api/settings"));
    }

    #[test]
    fn query_key_percent_decoding() {
        assert_eq!(percent_decode_query_value("sk%2Dabc%2Bdef"), "sk-abc+def");
        assert_eq!(percent_decode_query_value("a+b"), "a b");
        assert_eq!(percent_decode_query_value("100%zz"), "100%zz");
        let uri: axum::http::Uri = "/v1/models?key=sk%2Dtest&x=1".parse().unwrap();
        assert_eq!(query_key_decoded(&uri).as_deref(), Some("sk-test"));
    }

    #[test]
    fn body_size_parsing_matches_oracle_bytes_strings() {
        assert_eq!(parse_body_size("128mb"), Some(128 * 1024 * 1024));
        assert_eq!(parse_body_size("512KB"), Some(512 * 1024));
        assert_eq!(parse_body_size("1.5mb"), Some(1536 * 1024));
        assert_eq!(parse_body_size("2048"), Some(2048));
        assert_eq!(parse_body_size("10b"), Some(10));
        assert_eq!(parse_body_size("banana"), None);
        assert_eq!(parse_body_size("-5mb"), None);
        assert_eq!(DEFAULT_MAX_CLIENT_BODY, 128 * 1024 * 1024);
    }

    #[tokio::test]
    async fn v1_body_over_axum_default_is_not_413_and_error_is_object() {
        // Oracle proxyClientMaxBodySize=128mb: a >2 MiB long-context
        // chat body must reach the handler (guard cap and
        // DefaultBodyLimit agree), not die at axum's 2 MiB default.
        // No provider is seeded, so the handler error also pins the
        // errorResponse object envelope {error:{message,type,code}}.
        use tower::ServiceExt as _;
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        store
            .update_settings(&json!({"requireLogin": false, "requireApiKey": false}))
            .unwrap();
        let app = crate::build_router_with_state(None, Some(store));
        let padding = "x".repeat(3 * 1024 * 1024);
        let body = json!({
            "model": "no-such-provider/no-such-model",
            "messages": [{"role": "user", "content": padding}],
        })
        .to_string();
        assert!(body.len() > 2 * 1024 * 1024);
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(!resp.status().is_success());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            value["error"]["message"].is_string(),
            "error envelope must be an object: {value}"
        );
        assert!(value["error"]["type"].is_string(), "{value}");
        assert!(value["error"]["code"].is_string(), "{value}");
    }

    #[tokio::test]
    async fn oversized_api_json_body_is_413_not_400() {
        // Regression: `to_bytes(body, cap + 1)` errors for bodies
        // over cap+1, and that error used to map to 400 "Invalid
        // JSON body" — only an exactly-cap+1 body got the 413.
        // Both spellings (declared content-length, undeclared /
        // chunked) must be 413.
        use tower::ServiceExt as _;
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let app = crate::build_router_with_state(None, Some(store));
        let body = json!({"password": "x".repeat(3 * 1024 * 1024)}).to_string();
        for declared in [true, false] {
            let mut builder = axum::http::Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header("content-type", "application/json");
            if declared {
                builder = builder.header("content-length", body.len().to_string());
            }
            let resp = app
                .clone()
                .oneshot(builder.body(Body::from(body.clone())).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "declared={declared}"
            );
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value, json!({"error": "Request body too large"}));
        }
        // A malformed body under the cap is still the handler's
        // 400-class rejection, not a 413.
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from("{not json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn require_login_and_require_api_key_matrix() {
        use tower::ServiceExt as _;
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let app = crate::build_router_with_state(None, Some(store.clone()));
        let get_settings = |app: axum::Router| async move {
            let resp = app
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/api/settings")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        };
        // requireLogin defaults on: no cookie → 401 string envelope.
        let (status, body) = get_settings(app.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"error": "Unauthorized"}));
        // Tampered cookie does not count as authenticated.
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/settings")
                    .header("cookie", "auth_token=aaa.bbb.ccc")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        // requireLogin=false opens the dashboard API without a cookie.
        store
            .update_settings(&json!({"requireLogin": false, "requireApiKey": true}))
            .unwrap();
        let (status, _) = get_settings(app.clone()).await;
        assert_eq!(status, StatusCode::OK);

        // requireApiKey=true binds even local callers on inference
        // routes, with the errorResponse object envelope.
        let chat = |app: axum::Router, auth: Option<&'static str>| async move {
            let mut builder = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json");
            if let Some(a) = auth {
                builder = builder.header("authorization", a);
            }
            let resp = app
                .oneshot(
                    builder
                        .body(Body::from(
                            json!({"model": "openai/gpt-4o", "messages": []}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        };
        let (status, body) = chat(app.clone(), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["message"], json!("Missing API key"), "{body}");
        let (status, body) = chat(app.clone(), Some("Bearer sk-nope")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["message"], json!("Invalid API key"), "{body}");
        // A real key passes the gate (handler then fails on the
        // missing provider, but not with the key envelope).
        store
            .create_api_key(
                &json!("matrix"),
                "machine",
                "sk-matrix-key",
                "matrix-key-id",
                "2026-12-13T00:00:00.000Z",
                0,
                "[]",
            )
            .unwrap();
        let (status, body) = chat(app.clone(), Some("Bearer sk-matrix-key")).await;
        assert_ne!(body["error"]["message"], json!("Invalid API key"), "{body}");
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{body}");
    }

    #[tokio::test]
    async fn sso_config_test_endpoints_require_dashboard_auth() {
        // Regression: /api/auth/oidc/test + /api/auth/saml/test sit
        // under public SSO prefixes, but oidc/test fetches a
        // caller-supplied issuer and POSTs the (stored-fallback)
        // client secret to its discovered token endpoint — public
        // reachability was unauthenticated SSRF + secret exfil.
        use tower::ServiceExt as _;
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let app = crate::build_router_with_state(None, Some(store.clone()));
        for path in ["/api/auth/oidc/test", "/api/auth/saml/test"] {
            let resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        // requireLogin=false (operator-opened dashboard) reaches the
        // handlers: missing-input 400, not the guard 401, and no
        // fetch happens for an empty body.
        store
            .update_settings(&json!({"requireLogin": false}))
            .unwrap();
        for path in ["/api/auth/oidc/test", "/api/auth/saml/test"] {
            let resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path}");
        }
    }

    #[test]
    fn public_api_allowlist_is_exact_method_and_path() {
        // The audit table (docs/public-routes-audit.md): every
        // intended public route, and only those.
        let public: &[(&str, Method)] = &[
            ("/api/health", Method::GET),
            ("/api/health", Method::HEAD),
            ("/api/health", Method::OPTIONS),
            ("/api/init", Method::GET),
            ("/api/locale", Method::POST),
            ("/api/auth/login", Method::POST),
            ("/api/auth/logout", Method::POST),
            ("/api/auth/status", Method::GET),
            ("/api/auth/oidc/login", Method::GET),
            ("/api/auth/oidc/callback", Method::GET),
            ("/api/auth/saml/start", Method::GET),
            ("/api/auth/saml/acs", Method::POST),
            ("/api/auth/saml/metadata", Method::GET),
            ("/api/version", Method::GET),
            ("/api/settings/require-login", Method::GET),
            ("/api/catalog", Method::GET),
        ];
        for (path, method) in public {
            assert!(is_public_api_route(method, path), "{method} {path}");
        }
        assert_eq!(PUBLIC_API_ROUTES.len(), 14);
        // Prefix spill: subpaths, trailing slashes, boundary
        // lookalikes, and wrong methods are NOT public. This is the
        // class that exposed the SSO config-test endpoints.
        let not_public: &[(&str, Method)] = &[
            ("/api/auth/oidc/test", Method::POST),
            ("/api/auth/saml/test", Method::POST),
            ("/api/auth/oidc", Method::GET),
            ("/api/auth/saml", Method::GET),
            ("/api/auth/oidc/anything", Method::GET),
            ("/api/version/update", Method::GET),
            ("/api/version/update", Method::POST),
            ("/api/version/shutdown", Method::POST),
            ("/api/version/extra", Method::GET),
            ("/api/catalog/extra", Method::GET),
            ("/api/settings/require-login/extra", Method::GET),
            ("/api/health/", Method::GET),
            ("/api/healthx", Method::GET),
            ("/api/auth/loginx", Method::POST),
            ("/api/health", Method::POST),
            ("/api/auth/login", Method::GET),
            ("/api/auth/status", Method::POST),
            ("/api/auth/saml/acs", Method::GET),
            ("/api/auth/saml/metadata", Method::POST),
            ("/api/locale", Method::GET),
            ("/api/catalog", Method::POST),
            ("/api/settings", Method::GET),
            ("/api/keys", Method::GET),
        ];
        for (path, method) in not_public {
            assert!(!is_public_api_route(method, path), "{method} {path}");
        }
    }

    /// Remote unauthenticated caller: `x-9r-via-proxy` presence makes
    /// the guard treat the oneshot loopback peer as non-local.
    async fn remote_call(
        app: &axum::Router,
        method: &str,
        uri: &str,
        body: Option<&str>,
    ) -> (StatusCode, Value) {
        use tower::ServiceExt as _;
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("x-9r-via-proxy", "1");
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let resp = app
            .clone()
            .oneshot(
                builder
                    .body(Body::from(body.unwrap_or("").to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn intended_public_routes_reachable_remotely_without_auth() {
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let app = crate::build_router_with_state(None, Some(store));
        // Safe-to-invoke subset (no limiter, network, or keygen side
        // effects): login/ACS/version/metadata are pinned by the
        // exact-allowlist unit test + their handler tests.
        let cases: &[(&str, &str, Option<&str>, StatusCode)] = &[
            ("GET", "/health", None, StatusCode::OK),
            ("GET", "/api/health", None, StatusCode::OK),
            ("HEAD", "/api/health", None, StatusCode::OK),
            ("OPTIONS", "/api/health", None, StatusCode::NO_CONTENT),
            ("GET", "/api/init", None, StatusCode::OK),
            (
                "POST",
                "/api/locale",
                Some(r#"{"locale":"en"}"#),
                StatusCode::OK,
            ),
            ("POST", "/api/auth/logout", Some("{}"), StatusCode::OK),
            ("GET", "/api/auth/status", None, StatusCode::OK),
            ("GET", "/api/settings/require-login", None, StatusCode::OK),
            ("GET", "/api/catalog", None, StatusCode::OK),
            // SSO start/callback with nothing configured: redirect
            // to /login?error=…, never the guard 401.
            ("GET", "/api/auth/oidc/login", None, StatusCode::FOUND),
            ("GET", "/api/auth/oidc/callback", None, StatusCode::FOUND),
            ("GET", "/api/auth/saml/start", None, StatusCode::FOUND),
        ];
        for (method, uri, body, want) in cases {
            let (status, value) = remote_call(&app, method, uri, *body).await;
            assert_eq!(status, *want, "{method} {uri}: {value}");
            assert_ne!(value, json!({"error": "Unauthorized"}), "{method} {uri}");
        }
        // auth/status must not leak identity pre-auth.
        let (_, status_body) = remote_call(&app, "GET", "/api/auth/status", None).await;
        assert_eq!(status_body["authenticated"], json!(false));
        assert_eq!(status_body["oidcEmail"], Value::Null);
        assert_eq!(status_body["samlEmail"], Value::Null);
    }

    #[tokio::test]
    async fn sensitive_and_spill_routes_require_auth_remotely() {
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let app = crate::build_router_with_state(None, Some(store.clone()));
        let unauthorized: &[(&str, &str)] = &[
            // Sensitive dashboard families.
            ("GET", "/api/settings"),
            ("PATCH", "/api/settings"),
            ("GET", "/api/keys"),
            ("POST", "/api/keys"),
            ("GET", "/api/providers"),
            ("GET", "/api/db-backups/export"),
            ("POST", "/api/db-backups/import"),
            ("POST", "/api/auth/password"),
            ("GET", "/api/oauth/github/authorize"),
            ("GET", "/api/usage/stats"),
            ("POST", "/api/translator/send"),
            ("GET", "/api/settings/database"),
            // Always-protected, incl. under the public /api/version.
            ("GET", "/api/version/update"),
            ("POST", "/api/version/update"),
            ("POST", "/api/version/shutdown"),
            ("POST", "/api/shutdown"),
            // SSO config-test (round-24 critical) + prefix spill.
            ("POST", "/api/auth/oidc/test"),
            ("POST", "/api/auth/saml/test"),
            ("GET", "/api/auth/oidc"),
            ("GET", "/api/catalog/extra"),
            ("GET", "/api/version/extra"),
            ("GET", "/api/settings/require-login/extra"),
            ("GET", "/api/health/"),
            ("POST", "/api/health"),
            ("GET", "/api/auth/login"),
            ("POST", "/api/auth/saml/metadata"),
            // Deny-by-default: unknown /api/* is 401, not 404.
            ("GET", "/api/definitely-not-a-route"),
            // Public-LLM prefixes still need a key remotely.
            ("GET", "/v1/models"),
            ("POST", "/v1/chat/completions"),
            ("GET", "/v1beta/models"),
            ("POST", "/api/v1/chat/completions"),
            ("GET", "/codex/responses"),
            ("POST", "/responses"),
            ("POST", "/systemone"),
        ];
        for (method, uri) in unauthorized {
            let body = (*method == "POST" || *method == "PATCH").then_some("{}");
            let (status, _) = remote_call(&app, method, uri, body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        }
        // Local-only families: 403 remotely.
        for (method, uri) in [
            ("POST", "/api/tunnel/enable"),
            ("POST", "/api/auth/reset-password"),
            ("POST", "/api/mcp/browsermcp/message"),
            ("POST", "/api/headroom/proxy/chat"),
        ] {
            let (status, _) = remote_call(&app, method, uri, Some("{}")).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        }
        // Dashboard pages redirect to /login; static-prefix
        // traversal spellings never reach an API handler.
        for uri in ["/dashboard", "/dashboard/settings"] {
            let (status, _) = remote_call(&app, "GET", uri, None).await;
            assert_eq!(status, StatusCode::TEMPORARY_REDIRECT, "{uri}");
        }
        for uri in ["/providers/../api/settings", "/_astro/%2e%2e/api/settings"] {
            let (status, value) = remote_call(&app, "GET", uri, None).await;
            assert_ne!(status, StatusCode::OK, "{uri}: {value}");
            assert!(value.get("requireLogin").is_none(), "{uri}: {value}");
        }
        // requireLogin=false opens the generic dashboard API but
        // never ALWAYS_PROTECTED or LOCAL_ONLY routes.
        store
            .update_settings(&json!({"requireLogin": false}))
            .unwrap();
        let (status, _) = remote_call(&app, "GET", "/api/settings", None).await;
        assert_eq!(status, StatusCode::OK);
        for (method, uri, want) in [
            ("GET", "/api/version/update", StatusCode::UNAUTHORIZED),
            ("POST", "/api/shutdown", StatusCode::UNAUTHORIZED),
            ("POST", "/api/tunnel/enable", StatusCode::FORBIDDEN),
        ] {
            let body = (method == "POST").then_some("{}");
            let (status, _) = remote_call(&app, method, uri, body).await;
            assert_eq!(status, want, "{method} {uri} (requireLogin=false)");
        }
    }

    #[test]
    fn canonical_aliases_and_inference_routes() {
        assert_eq!(
            canonical_path("/api/v1/chat/completions"),
            "/v1/chat/completions"
        );
        assert_eq!(canonical_path("/v1/v1/embeddings"), "/v1/embeddings");
        assert_eq!(canonical_path("/codex/responses"), "/v1/responses");
        assert_eq!(canonical_path("/systemone"), "/v1/systemone");
        assert_eq!(
            canonical_path("/api/v1beta/models/x:generateContent"),
            "/v1beta/models/x:generateContent"
        );
        assert_eq!(
            inference_route(&Method::POST, "/v1/chat/completions"),
            Some(Inference::Chat)
        );
        assert_eq!(inference_route(&Method::GET, "/v1/models"), None);
        assert_eq!(
            inference_route(&Method::GET, "/v1/videos/abc"),
            Some(Inference::VideoGet)
        );
        assert_eq!(
            inference_route(&Method::POST, "/v1/messages/count_tokens"),
            None
        );
        assert_eq!(
            inference_route(&Method::OPTIONS, "/v1/chat/completions"),
            None
        );
    }
}
