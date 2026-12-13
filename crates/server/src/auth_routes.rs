//! `/api/auth/*` dashboard auth routes — mirrors
//! `js/9router/src/app/api/auth/{status,login,logout,reset-password}/route.js`
//! and the `dashboardSession.js` / `loginLimiter.js` helpers.
//!
//! The Rust server IS the peer stamper (like `custom-server.js`): the
//! guard derives the client IP from the TCP socket (or a peer-token
//! proven proxy hop) and stamps `x-9r-real-ip`, stripping any
//! client-supplied copy, so the limiter buckets by the real peer —
//! a client-supplied header can never rotate buckets.
//! `x-forwarded-proto` is only honored for the Secure-cookie decision
//! when `AUTH_COOKIE_SECURE` / proxy trust applies, same as JS.

use axum::{
    extract::{Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::AppState;

const RESET_HINT: &str =
    "Forgot password? Reset to default via OpenProxy CLI → Settings → Reset Password to Default.";
const DEFAULT_PASSWORD: &str = "123456";

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn no_store(headers: &mut HeaderMap) {
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
}

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie = header_str(headers, "cookie")?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn peer_addr(
    ext: &Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
) -> std::net::SocketAddr {
    // oneshot tests have no TCP peer; treat as loopback (local dev).
    ext.as_ref()
        .map(|e| e.0 .0)
        .unwrap_or_else(|| "127.0.0.1:0".parse().unwrap())
}

fn client_ip(peer: &std::net::SocketAddr, headers: &HeaderMap) -> String {
    // The guard stamps `x-9r-real-ip` from the socket peer (or keeps
    // it only behind peer-token proof), so the stamped value is the
    // client IP even behind the trusted proxy hop; without the
    // guard (direct handler tests) fall back to the socket peer.
    // `client_ip_from_peer` is the stamper-side entry point — the
    // old `get_client_ip(Some("server"), …)` never proved anything
    // and collapsed every login into the "unknown" bucket.
    let stamped = header_str(headers, "x-9r-real-ip").unwrap_or_default();
    if stamped.is_empty() {
        openproxy_core::lib_auth::client_ip_from_peer(&peer.ip().to_string())
    } else {
        openproxy_core::lib_auth::client_ip_from_peer(stamped)
    }
}

fn request_view(peer: &std::net::SocketAddr, headers: &HeaderMap) -> Value {
    json!({
        "headers": {
            "x-forwarded-proto": header_str(headers, "x-forwarded-proto"),
            "host": header_str(headers, "host"),
            "origin": header_str(headers, "origin"),
            "x-9r-via-proxy": header_str(headers, "x-9r-via-proxy"),
        },
        "peer": peer.ip().to_string(),
    })
}

fn is_local(peer: &std::net::SocketAddr, headers: &HeaderMap) -> bool {
    // Locality from the guard-stamped real IP (socket peer, or the
    // proven proxy hop's client IP); `x-9r-via-proxy` only survives
    // the guard behind peer-token proof, where it correctly marks
    // the request non-local. Without the guard, the socket peer is
    // the fallback and a spoofed via-proxy only denies the spoofer.
    let stamped = header_str(headers, "x-9r-real-ip")
        .map(str::to_string)
        .unwrap_or_else(|| peer.ip().to_string());
    openproxy_core::lib_auth::is_local_request(
        header_str(headers, "x-9r-via-proxy").is_some(),
        true, // guard stamps x-9r-real-ip from the socket itself
        Some(&stamped),
        header_str(headers, "host"),
        header_str(headers, "origin"),
    )
}

fn is_tunnel_request(headers: &HeaderMap, settings: &Value) -> bool {
    let host = header_str(headers, "host")
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_lowercase();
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
    (!tunnel_host.is_empty() && host == tunnel_host)
        || (!tailscale_host.is_empty() && host == tailscale_host)
}

async fn session_from(settings: &Value, token: Option<&str>) -> Value {
    let token_value = token
        .map(|t| Value::String(t.to_string()))
        .unwrap_or(Value::Null);
    let mut session = openproxy_core::lib_auth::get_dashboard_auth_session(token_value)
        .await
        .unwrap_or(Value::Null);
    // Password rotation bumps the session epoch: a JWT minted
    // before the rotation no longer counts as authenticated.
    if !session.is_null() && !crate::auth_extra_routes::session_epoch_valid(&session, settings) {
        session = Value::Null;
    }
    let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
    let auth_mode = settings
        .get("authMode")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("password")
        .to_string();
    let sso_type = settings
        .get("ssoType")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("oidc")
        .to_string();
    let oidc_name = session
        .get("oidcName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let oidc_email = session
        .get("oidcEmail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let saml_name = session
        .get("samlName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let saml_email = session
        .get("samlEmail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let display_name = if !saml_name.is_empty() {
        saml_name.clone()
    } else if !saml_email.is_empty() {
        saml_email.clone()
    } else if !oidc_name.is_empty() {
        oidc_name.clone()
    } else if !oidc_email.is_empty() {
        oidc_email.clone()
    } else if session.get("saml") == Some(&Value::Bool(true)) {
        "SAML user".to_string()
    } else if session.get("oidc") == Some(&Value::Bool(true)) {
        "OIDC user".to_string()
    } else {
        "Password user".to_string()
    };
    let login_method = if session.get("saml") == Some(&Value::Bool(true)) {
        "SAML"
    } else if session.get("oidc") == Some(&Value::Bool(true)) {
        "OIDC"
    } else {
        "Password"
    };
    let oidc_label = settings
        .get("oidcLoginLabel")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Sign in with OIDC".to_string());
    let saml_label = settings
        .get("samlLoginLabel")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Sign in with SAML SSO".to_string());
    json!({
        "requireLogin": require_login,
        "authMode": auth_mode,
        "ssoType": sso_type,
        "oidcConfigured": openproxy_core::lib_auth::oidc_configured_bool(settings),
        "oidcLoginLabel": oidc_label,
        "samlConfigured": openproxy_core::lib_auth::is_saml_configured(settings).unwrap_or(false),
        "samlLoginLabel": saml_label,
        "hasPassword": truthy(settings.get("password")),
        "displayName": display_name,
        "loginMethod": login_method,
        "authenticated": !session.is_null(),
        "oidcName": if oidc_name.is_empty() { Value::Null } else { Value::String(oidc_name) },
        "oidcEmail": if oidc_email.is_empty() { Value::Null } else { Value::String(oidc_email) },
        "oidcLogin": session.get("oidc") == Some(&Value::Bool(true)),
        "samlName": if saml_name.is_empty() { Value::Null } else { Value::String(saml_name) },
        "samlEmail": if saml_email.is_empty() { Value::Null } else { Value::String(saml_email) },
        "samlLogin": session.get("saml") == Some(&Value::Bool(true)),
    })
}

pub async fn auth_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let fallback = json!({
        "requireLogin": true,
        "authMode": "password",
        "ssoType": "oidc",
        "oidcConfigured": false,
        "oidcLoginLabel": "Sign in with OIDC",
        "samlConfigured": false,
        "samlLoginLabel": "Sign in with SAML SSO",
        "hasPassword": false,
        "displayName": "Password user",
        "loginMethod": "Password",
        "authenticated": false,
        "oidcName": null,
        "oidcEmail": null,
        "oidcLogin": false,
        "samlName": null,
        "samlEmail": null,
        "samlLogin": false,
    });
    let settings = match state.store.get_settings() {
        Ok(s) => s,
        Err(_) => return Json(fallback).into_response(),
    };
    let token = cookie_value(&headers, "auth_token");
    Json(session_from(&settings, token.as_deref()).await).into_response()
}

pub async fn auth_login(
    State(state): State<AppState>,
    peer_ext: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let peer = peer_addr(&peer_ext);
    let ip = client_ip(&peer, &headers);
    let lock = openproxy_core::lib_auth::check_lock(Value::String(ip.clone()))
        .unwrap_or_else(|_| json!({"locked": false}));
    if lock.get("locked") == Some(&Value::Bool(true)) {
        let retry = lock.get("retryAfter").cloned().unwrap_or_else(|| json!(0));
        let mut resp = Json(json!({
            "error": format!("Too many failed attempts. Try again in {}s. {RESET_HINT}", retry),
            "retryAfter": retry,
            "resetHint": RESET_HINT,
        }))
        .into_response();
        *resp.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Some(r) = retry.as_i64() {
            resp.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(r),
            );
        }
        return resp;
    }

    // Oracle order: lock check, then `request.json()` inside the
    // try — it parses regardless of content-type, a malformed body
    // is a 500 `{error: message}` (not an extractor 400), and a
    // locked caller still gets 429 first.
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };

    let settings = match state.store.get_settings() {
        Ok(s) => s,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to load settings"),
    };

    if is_tunnel_request(&headers, &settings)
        && settings.get("tunnelDashboardAccess") != Some(&Value::Bool(true))
    {
        return err(
            StatusCode::FORBIDDEN,
            "Dashboard access via tunnel is disabled",
        );
    }

    let auth_mode = settings
        .get("authMode")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(auth_mode, "sso" | "saml" | "oidc") {
        let sso_type = settings
            .get("ssoType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if auth_mode == "saml" {
                    "saml".into()
                } else {
                    "oidc".into()
                }
            });
        if sso_type == "saml"
            && openproxy_core::lib_auth::is_saml_configured(&settings).unwrap_or(false)
        {
            return err(
                StatusCode::FORBIDDEN,
                "Password login is disabled. Use SAML SSO sign in.",
            );
        }
        if sso_type == "oidc" && openproxy_core::lib_auth::oidc_configured_bool(&settings) {
            return err(
                StatusCode::FORBIDDEN,
                "Password login is disabled. Use OIDC sign in.",
            );
        }
    }

    let stored_hash = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("");
    // Oracle: `bcrypt.compare(password, storedHash)` throws on a
    // non-string password → 500 `{error}`; with no stored hash the
    // strict `===` against the initial password just fails → 401.
    if !stored_hash.is_empty() && !body.get("password").is_some_and(Value::is_string) {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Illegal arguments: password must be a string",
        );
    }
    let password = body.get("password").and_then(Value::as_str).unwrap_or("");
    let valid = if !stored_hash.is_empty() {
        openproxy_auth::password::verify_password(password, stored_hash)
    } else {
        let initial = std::env::var("INITIAL_PASSWORD")
            .ok()
            .filter(|s| !s.is_empty());
        password == initial.as_deref().unwrap_or(DEFAULT_PASSWORD)
    };

    if valid {
        let _ = openproxy_core::lib_auth::record_success(Value::String(ip.clone()));
        let env_initial = std::env::var("INITIAL_PASSWORD")
            .ok()
            .filter(|s| !s.is_empty());
        let must_change =
            stored_hash.is_empty() && env_initial.is_none() && !is_local(&peer, &headers);
        if must_change {
            let mut resp = Json(json!({
                "success": false,
                "error": "Default password must be changed before remote access. Change it from the local machine (or set INITIAL_PASSWORD).",
                "mustChangePassword": true,
            }))
            .into_response();
            *resp.status_mut() = StatusCode::FORBIDDEN;
            no_store(resp.headers_mut());
            return resp;
        }
        let mut store_value = Value::Null;
        let req = request_view(&peer, &headers);
        if openproxy_core::lib_auth::set_dashboard_auth_cookie(
            &mut store_value,
            req,
            Some(crate::auth_extra_routes::with_session_epoch(
                json!({}),
                &settings,
            )),
        )
        .await
        .is_err()
        {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create session",
            );
        }
        let token = store_value
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let secure = store_value.get("secure") == Some(&Value::Bool(true));
        let mut cookie =
            format!("auth_token={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=86400");
        if secure {
            cookie.push_str("; Secure");
        }
        let mut resp = Json(json!({"success": true, "mustChangePassword": false})).into_response();
        no_store(resp.headers_mut());
        if let Ok(v) = axum::http::HeaderValue::from_str(&cookie) {
            resp.headers_mut().insert(axum::http::header::SET_COOKIE, v);
        }
        return resp;
    }

    let fail = openproxy_core::lib_auth::record_fail(Value::String(ip.clone()))
        .unwrap_or_else(|_| json!({"remainingBeforeLock": 0}));
    let remaining = fail
        .get("remainingBeforeLock")
        .cloned()
        .unwrap_or_else(|| json!(0));
    let post_lock = openproxy_core::lib_auth::check_lock(Value::String(ip))
        .unwrap_or_else(|_| json!({"locked": false}));
    if post_lock.get("locked") == Some(&Value::Bool(true)) {
        let retry = post_lock
            .get("retryAfter")
            .cloned()
            .unwrap_or_else(|| json!(0));
        let mut resp = Json(json!({
            "error": format!("Too many failed attempts. Try again in {}s. {RESET_HINT}", retry),
            "retryAfter": retry,
            "resetHint": RESET_HINT,
        }))
        .into_response();
        *resp.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Some(r) = retry.as_i64() {
            resp.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(r),
            );
        }
        return resp;
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": format!("Invalid password. {remaining} attempt(s) left before lockout."),
            "remainingBeforeLock": remaining,
        })),
    )
        .into_response()
}

pub async fn auth_logout() -> Response {
    let mut resp = Json(json!({"success": true})).into_response();
    no_store(resp.headers_mut());
    // Next `cookies().delete()` emits an expired cookie for each name.
    for name in [
        "auth_token",
        "oidc_state",
        "oidc_nonce",
        "oidc_code_verifier",
    ] {
        let cookie = format!("{name}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
        if let Ok(v) = axum::http::HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(axum::http::header::SET_COOKIE, v);
        }
    }
    resp
}

pub async fn auth_reset_password(
    State(state): State<AppState>,
    peer_ext: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    // LOCAL_ONLY_PATHS gate is enforced in the router layer (auth guard);
    // here: refuse non-local peers outright (defense in depth).
    let peer = peer_addr(&peer_ext);
    // No peer-token presence bypass: the guard strips that header
    // (valid or not) before handlers run, and locality is derived
    // from ConnectInfo + the stamped real IP.
    if !is_local(&peer, &headers) {
        return err(StatusCode::FORBIDDEN, "Local only: CLI token required");
    }
    // Resetting the password is a rotation: bump the session epoch
    // in the same settings update (like `password_post`) so JWTs
    // minted under the old password stop validating instead of
    // surviving the reset until their 24h expiry. The JS oracle
    // has no epoch; this matches the reference `increment_token_epoch`
    // behavior the rest of the session layer already implements.
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let epoch = crate::auth_extra_routes::current_token_epoch(&settings) + 1;
    let update = json!({
        "password": null,
        crate::auth_extra_routes::TOKEN_EPOCH_SETTING: epoch,
    });
    match state.store.update_settings(&update) {
        Ok(_) => Json(json!({"success": true})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt as _;

    fn app() -> (
        axum::Router,
        std::sync::Arc<openproxy_db::sqlite_store::SqliteStore>,
    ) {
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let app = crate::build_router_with_state(None, Some(store.clone()));
        (app, store)
    }

    async fn call(
        app: &axum::Router,
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(uri);
        if let Some(c) = cookie {
            builder = builder.header("cookie", c);
        }
        let req = match body {
            Some(b) => builder
                .header("content-type", "application/json")
                .body(axum::body::Body::from(b.to_string()))
                .unwrap(),
            None => builder.body(axum::body::Body::empty()).unwrap(),
        };
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, value)
    }

    fn session_cookie(headers: &HeaderMap) -> String {
        let raw = headers
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        raw.split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn login_cookie_tamper_and_reset_invalidation() {
        let (app, _store) = app();
        // Wrong password: oracle 401 envelope. (One failure only —
        // the limiter bucket is process-global per peer IP, and the
        // success below clears it.)
        let (status, _, body) = call(
            &app,
            "POST",
            "/api/auth/login",
            None,
            Some(r#"{"password":"wrong-password"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["error"].as_str().unwrap().contains("Invalid password"));
        assert!(body["remainingBeforeLock"].is_number());

        // Malformed JSON: oracle catches request.json() → 500 {error}.
        let (status, _, body) =
            call(&app, "POST", "/api/auth/login", None, Some("{not json")).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body["error"].is_string(), "{body}");

        // Default password locally mints a session cookie.
        let (status, headers, body) = call(
            &app,
            "POST",
            "/api/auth/login",
            None,
            Some(r#"{"password":"123456"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let cookie = session_cookie(&headers);
        let (status, _, body) = call(&app, "GET", "/api/auth/status", Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["authenticated"], json!(true), "{body}");

        // Tampered signature and alg=none / garbage cookies never
        // authenticate.
        let mut tampered = cookie.clone();
        tampered.push('x');
        for bad in [
            tampered.as_str(),
            "auth_token=eyJhbGciOiJub25lIn0.eyJhdXRoZW50aWNhdGVkIjp0cnVlLCJleHAiOjk5OTk5OTk5OTl9.",
            "auth_token=garbage",
            "auth_token=",
        ] {
            let (_, _, body) = call(&app, "GET", "/api/auth/status", Some(bad), None).await;
            assert_eq!(body["authenticated"], json!(false), "{bad}: {body}");
        }

        // Resetting the password rotates the epoch: the previously
        // minted cookie stops authenticating immediately.
        let (status, _, _) = call(
            &app,
            "POST",
            "/api/auth/reset-password",
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, _, body) = call(&app, "GET", "/api/auth/status", Some(&cookie), None).await;
        assert_eq!(body["authenticated"], json!(false), "{body}");

        // …and the default password logs in again with a fresh cookie.
        let (status, headers, _) = call(
            &app,
            "POST",
            "/api/auth/login",
            None,
            Some(r#"{"password":"123456"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let cookie2 = session_cookie(&headers);
        let (_, _, body) = call(&app, "GET", "/api/auth/status", Some(&cookie2), None).await;
        assert_eq!(body["authenticated"], json!(true), "{body}");
    }

    #[tokio::test]
    async fn non_string_password_with_stored_hash_is_oracle_500() {
        let (app, store) = app();
        let hash = openproxy_auth::password::hash_password("correct horse").unwrap();
        store.update_settings(&json!({"password": hash})).unwrap();
        for body in [r#"{"password":123}"#, r#"{}"#, r#"{"password":null}"#] {
            let (status, _, value) = call(&app, "POST", "/api/auth/login", None, Some(body)).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}: {value}");
            assert!(value["error"].is_string());
        }
    }
}
