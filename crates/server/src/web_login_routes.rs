//! `/api/providers/web-login` — interactive browser-login capture.
//!
//! Mirrors `js/9router/src/app/api/providers/web-login/route.js` +
//! `open-sse/services/webLogin.js` session lifecycle:
//! POST starts a session (202), GET polls and persists the connection
//! once on success, DELETE cancels a running session, GET without a
//! provider lists providers + browser profiles.
//!
//! Round 3: a POST with no supplied material starts real browser
//! capture (`openproxy_auth::browser_capture`): a discovered
//! Chrome/Chromium (env `OPENPROXY_BROWSER_BIN` /
//! `NINEROUTER_BROWSER_BIN` / `CHROME_PATH`, PATH, install paths,
//! Playwright/Puppeteer caches) is launched headed when a display
//! exists, headless otherwise (`OPENPROXY_WEB_LOGIN_HEADLESS=1|0`
//! forces a mode; forced-headed on display-less Linux uses Xvfb),
//! with the persistent profile under
//! `<DATA_DIR>/browser-profiles/<profile>`, driven over CDP, and
//! polled for the provider's required tokens (oracle
//! `webLogin.js:140-244`). Only when no browser binary exists (or
//! `OPENPROXY_WEB_LOGIN_BROWSER=off`) does POST return the precise
//! 501 naming the manual-capture fields. Capture is never faked.
//!
//! Supplied material (`cookieHeader` / `cookies` / `localStorage` /
//! `credential`) remains the manual alternative for headless hosts.
//!
//! On the first successful GET after a browser capture, the identity
//! probe (`openproxy_auth::web_identity`, oracle `webIdentity.js`)
//! runs before saving (oracle route.js:29-41): an `invalid` verdict
//! turns the session to `error` without saving; `valid`/`unknown`
//! saves with `testStatus: "active"`, name = account email or
//! provider display name, matched by email (else the single existing
//! web-login row), deleting same-email duplicates. Manual supplied
//! material keeps the round-2 behavior (`testStatus: "unknown"`, no
//! probe — the pasted credential was not just observed live).
//!
//! Browser-pool capture (round 5 worker J): start acquires a
//! pooled CDP lease (`crate::acquire_browser_session(provider,
//! profile)`) and captures on that browser via
//! `openproxy_auth::browser_capture::capture_web_login_on_cdp`;
//! the lease is released back to the pool on success / timeout /
//! cancel and discarded on a crash (`LaunchFailed`). Spawn-per-
//! login (`capture_web_login` on the persistent web-login profile)
//! is only the fallback when the pool cannot serve the capture —
//! acquire failure, or a headless pool while interactive login
//! needs a headed browser — and the 202 response + session status
//! say so honestly (`captureMode: "pooled" | "spawn-per-login"`,
//! `poolFallbackReason`). Pooled profiles are the pool's per-key
//! profiles (persistent only with `OPENPROXY_BROWSER_PROFILE_ROOT`);
//! the harvested credential is persisted to the connection row
//! either way. Pool shutdown is wired in `main.rs` (serve exit /
//! ctrl-c -> `crate::shutdown_browser_pool`).
//!
//! Operator/test seams (env only, never request body):
//! `OPENPROXY_WEB_LOGIN_LOGIN_URL` overrides the login page (cookie
//! domain follows its host), `OPENPROXY_WEB_IDENTITY_ORIGIN_OVERRIDE`
//! redirects identity probes, `OPENPROXY_WEB_LOGIN_TIMEOUT_MS`
//! shortens the 5-minute login timeout.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use openproxy_auth::browser_capture::{
    browser_unavailable_message, capture_web_login, capture_web_login_on_cdp,
    discover_browser_binary, BrowserCaptureConfig, CaptureError, CaptureTarget, HeadlessMode,
};
use openproxy_auth::web_identity::{IdentityProbe, IdentityResult, IdentityStatus, ProbeResponse};
use openproxy_auth::web_login::{
    get_web_login_config, harvest_supplied, list_web_login_providers, parse_cookie_header,
    sanitize_profile_name, SuppliedCookie,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;

use crate::AppState;

#[derive(Debug, Deserialize, Default)]
pub struct WebLoginQuery {
    pub provider: Option<String>,
}

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

// ---------------------------------------------------------------------------
// Session lifecycle (oracle `sessions` + `busyProfiles` maps,
// webLogin.js:104-110). Credential lives only in memory until the
// first successful GET persists it, then it is dropped.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct WebLoginSession {
    status: String, // running | success | error | timeout | cancelled
    profile: String,
    error: Option<String>,
    credential: Option<String>,
    connection_id: Option<String>,
    email: Option<String>,
    /// Captured by a real browser (identity probe runs before save).
    via_browser: bool,
    /// Cooperative cancel for the capture thread.
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// "pooled" | "spawn-per-login" | "manual" — how capture ran.
    capture_mode: String,
    /// Why spawn-per-login replaced the pool, when it did.
    pool_fallback_reason: Option<String>,
}

fn sessions() -> &'static std::sync::Mutex<HashMap<String, WebLoginSession>> {
    static S: std::sync::OnceLock<std::sync::Mutex<HashMap<String, WebLoginSession>>> =
        std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn busy_profiles() -> &'static std::sync::Mutex<HashMap<String, String>> {
    static S: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> =
        std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn profile_dir(state: &AppState, profile: &str) -> PathBuf {
    state
        .data_dir_or_default()
        .join("browser-profiles")
        .join(sanitize_profile_name(profile))
}

/// Existing browser-profile names (oracle `listWebLoginProfiles`,
/// webLogin.js:120-130): `<DATA_DIR>/browser-profiles/*` dirs except
/// legacy `web-login`, sorted; `default` always offered.
fn list_web_login_profiles(state: &AppState) -> Vec<String> {
    let root = state.data_dir_or_default().join("browser-profiles");
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.flatten())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != "web-login")
        .collect();
    names.sort();
    if !names.iter().any(|n| n == "default") {
        names.insert(0, "default".to_string());
    }
    names
}

fn credential_preview(credential: &str) -> String {
    let prefix: String = credential.chars().take(10).collect();
    format!("{prefix}…")
}

/// GET /api/providers/web-login[?provider=x]
pub async fn web_login_get(
    State(state): State<AppState>,
    Query(q): Query<WebLoginQuery>,
) -> Response {
    let provider = q
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(provider) = provider else {
        let providers = list_web_login_providers()
            .into_iter()
            .map(|s| Value::String(s.to_string()))
            .collect::<Vec<_>>();
        return Json(json!({
            "providers": providers,
            "profiles": list_web_login_profiles(&state),
            "browserPool": crate::browser_pool_stats_json(),
            "browserAvailable": crate::browser_pool_available(),
        }))
        .into_response();
    };

    // Persist once on first success poll (oracle route.js:24-96).
    let snapshot = sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(provider)
        .cloned();
    if let Some(session) = snapshot {
        if session.status == "success"
            && session.connection_id.is_none()
            && session.credential.is_some()
        {
            if session.via_browser {
                // Oracle route.js:29-41: identity probe before save;
                // `invalid` → session error, nothing persisted.
                let credential = session.credential.clone().unwrap_or_default();
                let identity = probe_identity(provider, &credential).await;
                if identity.status == IdentityStatus::Invalid {
                    let mut guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(s) = guard.get_mut(provider) {
                        s.status = "error".into();
                        s.error = Some(
                            identity
                                .error
                                .unwrap_or_else(|| "The captured session was rejected".into()),
                        );
                        s.credential = None;
                    }
                } else {
                    persist_session(&state, provider, Some(&identity));
                }
            } else {
                persist_session(&state, provider, None);
            }
        }
        let session = sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
            .cloned()
            .unwrap_or(session);
        return Json(json!({
            "provider": provider,
            "status": session.status,
            "profile": session.profile,
            "error": session.error,
            "connectionId": session.connection_id,
            "email": session.email,
            "credentialPreview": session.credential.as_deref().map(credential_preview),
            "captureMode": session.capture_mode,
            "poolFallbackReason": session.pool_fallback_reason,
            "browserPool": crate::browser_pool_stats_json(),
        }))
        .into_response();
    }

    // Legacy persisted marker fallback (pre-round-2 kv shape).
    if let Ok(Some(Value::Object(map))) = state.store.kv_get("webLogin", provider) {
        let credential = map.get("credential").and_then(Value::as_str).unwrap_or("");
        return Json(json!({
            "provider": provider,
            "status": map.get("status").and_then(Value::as_str).unwrap_or("error"),
            "profile": map.get("profile").cloned().unwrap_or(Value::Null),
            "error": map.get("error").cloned().unwrap_or(Value::Null),
            "connectionId": map.get("connectionId").cloned().unwrap_or(Value::Null),
            "email": map.get("email").cloned().unwrap_or(Value::Null),
            "credentialPreview": if credential.is_empty() {
                Value::Null
            } else {
                Value::String(credential_preview(credential))
            },
        }))
        .into_response();
    }
    err(StatusCode::NOT_FOUND, "No login session for this provider")
}

/// Provider display names (`web/src/shared/constants/providers.ts`),
/// oracle `AI_PROVIDERS[provider]?.name || provider` (route.js:43).
fn provider_display_name(provider: &str) -> &str {
    match provider {
        "grok-web" => "Grok Web (Subscription)",
        "chatgpt-web" => "ChatGPT Web",
        "gemini-web" => "Gemini Web",
        "muse-web" => "Muse Web",
        "deepseek-web" => "DeepSeek Web",
        "uc-web" => "UC Web",
        other => other,
    }
}

/// Drive the identity probe step machine over reqwest (15 s timeout,
/// oracle `webIdentity.js:16`).
pub(crate) async fn probe_identity(provider: &str, credential: &str) -> IdentityResult {
    let origin_override = std::env::var("OPENPROXY_WEB_IDENTITY_ORIGIN_OVERRIDE").ok();
    let mut probe =
        IdentityProbe::with_origin_override(provider, credential, origin_override.as_deref());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(
            openproxy_auth::web_identity::PROBE_TIMEOUT_MS,
        ))
        .build();
    let client = match client {
        Ok(c) => c,
        Err(e) => {
            // Transport unavailable: unknown, never invalid.
            let _ = probe.accept(Err(e.to_string()));
            return probe.result().expect("probe finished");
        }
    };
    loop {
        if let Some(result) = probe.result() {
            return result;
        }
        let Some(request) = probe.next_request() else {
            return probe.result().expect("probe finished or stalled");
        };
        let mut builder = match request.method {
            "POST" => client.post(&request.url),
            _ => client.get(&request.url),
        };
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        let response = match builder.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                match resp.text().await {
                    Ok(text) => Ok(ProbeResponse { status, text }),
                    Err(e) => Err(e.to_string()),
                }
            }
            Err(e) => Err(e.to_string()),
        };
        if let Some(result) = probe.accept(response) {
            return result;
        }
    }
}

/// Upsert the web-login connection for a successful session and drop
/// the credential from memory (oracle route.js:44-96). `identity` is
/// `Some` for browser captures (probe already ran, not invalid).
fn persist_session(state: &AppState, provider: &str, identity: Option<&IdentityResult>) {
    let credential = {
        let guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
        guard.get(provider).and_then(|s| s.credential.clone())
    };
    let Some(credential) = credential else {
        return;
    };
    let config = get_web_login_config(Some(provider));
    let mut psd = json!({"authMethod": "web-login"});
    if config
        .as_ref()
        .is_some_and(|c| c.credential_from == Some("localStorageValue"))
    {
        psd["tokenSource"] = json!("localStorage");
    }
    let result: Result<String, String> = (|| {
        let rows: Vec<Value> = state
            .store
            .get_provider_connections(Some(provider), None)?
            .into_iter()
            .filter(|c| {
                c.get("providerSpecificData")
                    .and_then(|p| p.get("authMethod"))
                    .and_then(Value::as_str)
                    == Some("web-login")
            })
            .collect();
        // Oracle route.js:56-62: match by account email; providers
        // exposing no email fall back to the single web-login row.
        let email = identity.map(|i| i.email.clone()).unwrap_or_default();
        let existing = if !email.is_empty() {
            rows.iter()
                .find(|c| c.get("email").and_then(Value::as_str) == Some(email.as_str()))
        } else if rows.len() == 1 {
            rows.first()
        } else {
            None
        };
        if let Some(existing) = existing {
            let id = existing
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let mut merged_psd = existing
                .get("providerSpecificData")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let (Value::Object(dst), Value::Object(src)) = (&mut merged_psd, &psd) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            let name = if email.is_empty() {
                if identity.is_some() {
                    provider_display_name(provider).to_string()
                } else {
                    provider.to_string()
                }
            } else {
                email.clone()
            };
            state.store.update_provider_connection(
                &id,
                &json!({
                    "apiKey": credential,
                    "name": name,
                    "email": if email.is_empty() {
                        existing.get("email").cloned().unwrap_or(Value::Null)
                    } else {
                        Value::String(email.clone())
                    },
                    "providerSpecificData": merged_psd,
                    "testStatus": if identity.is_some() { "active" } else { "unknown" },
                    "lastError": Value::Null,
                    "lastErrorAt": Value::Null,
                    "isActive": true,
                }),
            )?;
            // Same account logged in twice: delete stale duplicates
            // (oracle route.js:77-81).
            if !email.is_empty() {
                for duplicate in &rows {
                    let dup_id = duplicate.get("id").and_then(Value::as_str).unwrap_or("");
                    if dup_id != id
                        && duplicate.get("email").and_then(Value::as_str) == Some(email.as_str())
                    {
                        let _ = state.store.delete_provider_connection(dup_id);
                    }
                }
            }
            Ok(id)
        } else {
            let name = if email.is_empty() {
                if identity.is_some() {
                    provider_display_name(provider).to_string()
                } else {
                    provider.to_string()
                }
            } else {
                email.clone()
            };
            let created = state.store.create_provider_connection(&json!({
                "provider": provider,
                "authType": "cookie",
                "name": name,
                "email": if email.is_empty() { Value::Null } else { Value::String(email.clone()) },
                "apiKey": credential,
                "priority": 1,
                "providerSpecificData": psd,
                "isActive": true,
                "testStatus": if identity.is_some() { "active" } else { "unknown" },
            }))?;
            Ok(created
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string())
        }
    })();
    let mut guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(session) = guard.get_mut(provider) {
        match result {
            Ok(id) => {
                session.connection_id = Some(id);
                if let Some(identity) = identity {
                    if !identity.email.is_empty() {
                        session.email = Some(identity.email.clone());
                    }
                }
                session.credential = None; // drop the secret once persisted
            }
            Err(e) => {
                session.status = "error".into();
                session.error = Some(e);
            }
        }
    }
}

fn env_millis(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
}

fn browser_capture_disabled() -> bool {
    std::env::var("OPENPROXY_WEB_LOGIN_BROWSER")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "off" | "0" | "false"
            )
        })
        .unwrap_or(false)
}

/// Host part of a URL (for the login-URL override cookie domain).
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(host_port);
    let host = if host.starts_with('[') {
        host.split(']')
            .next()
            .unwrap_or(host)
            .trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or(host)
    };
    (!host.is_empty()).then(|| host.to_string())
}

/// Whether interactive capture needs a headed browser here
/// (oracle is always headed): forced-headed, or auto with a display.
fn capture_needs_headed(config: &BrowserCaptureConfig) -> bool {
    match config.headless {
        HeadlessMode::Headed => true,
        HeadlessMode::Headless => false,
        HeadlessMode::Auto => ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|v| std::env::var(v).is_ok_and(|s| !s.trim().is_empty())),
    }
}

/// Start real browser capture on a blocking thread (oracle
/// `startWebLogin` fire-and-forget, webLogin.js:140-163): pooled
/// CDP lease first, spawn-per-login only as the honest fallback
/// (see module docs). Returns the 202 response, or the precise
/// 501 when no browser exists.
async fn start_browser_capture(state: &AppState, provider: &str, profile: &str) -> Response {
    if browser_capture_disabled() {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({
                "error": "Browser web-login capture is disabled on this host (OPENPROXY_WEB_LOGIN_BROWSER=off); supply cookieHeader/cookies/localStorage in this request for manual capture",
                "code": "web_login_browser_unavailable",
                "manualCapture": ["cookieHeader", "cookies", "localStorage", "credential"],
                "browserPool": crate::browser_pool_stats_json(),
            })),
        )
            .into_response();
    }
    let Some(binary) = discover_browser_binary(None) else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({
                "error": browser_unavailable_message(),
                "code": "web_login_browser_unavailable",
                "manualCapture": ["cookieHeader", "cookies", "localStorage", "credential"],
                "browserPool": crate::browser_pool_stats_json(),
            })),
        )
            .into_response();
    };
    let config_catalog = get_web_login_config(Some(provider)).expect("config checked by caller");
    let (login_url, cookie_domain) = match std::env::var("OPENPROXY_WEB_LOGIN_LOGIN_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        Some(url) => {
            let host = url_host(&url).unwrap_or_else(|| config_catalog.cookie_domain.to_string());
            (url.trim().to_string(), host)
        }
        None => (
            config_catalog.login_url.to_string(),
            config_catalog.cookie_domain.to_string(),
        ),
    };
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut capture_config = BrowserCaptureConfig::new(
        CaptureTarget {
            provider: provider.to_string(),
            login_url,
            cookie_domain,
            token_sources: config_catalog.token_sources.clone(),
            credential_from: config_catalog.credential_from.map(str::to_string),
        },
        profile_dir(state, profile),
    );
    // The profile dir is the persistent identity home for this
    // login (oracle `<DATA_DIR>/browser-profiles/<profile>`); create
    // it even when capture runs on a pooled browser whose own
    // profile may be temp/evictable.
    let _ = std::fs::create_dir_all(profile_dir(state, profile));
    capture_config.browser_binary = Some(binary);
    capture_config.cancel = cancel.clone();
    if let Some(ms) = env_millis("OPENPROXY_WEB_LOGIN_TIMEOUT_MS") {
        capture_config.timeout = std::time::Duration::from_millis(ms);
    }
    if let Some(ms) = env_millis("OPENPROXY_WEB_LOGIN_POLL_MS") {
        capture_config.poll_interval = std::time::Duration::from_millis(ms);
    }

    // Pooled lease first. Acquire can block (launch / slot wait),
    // so it runs on a blocking thread; the 202 below then reports
    // the real capture mode instead of guessing.
    let (mut lease, pool_fallback_reason) = if capture_needs_headed(&capture_config)
        && crate::browser_pool().config().headless
    {
        (
            None,
            Some(
                "browser pool is headless but interactive web-login needs a headed                  browser (set OPENPROXY_BROWSER_HEADLESS=0 to pool headed sessions)"
                    .to_string(),
            ),
        )
    } else {
        let provider_key = provider.to_string();
        let profile_key = profile.to_string();
        match tokio::task::spawn_blocking(move || {
            crate::acquire_browser_session(&provider_key, &profile_key)
        })
        .await
        {
            Ok(Ok(lease)) => (Some(lease), None),
            Ok(Err(e)) => (None, Some(format!("browser pool unavailable: {e}"))),
            Err(e) => (None, Some(format!("browser pool acquire failed: {e}"))),
        }
    };
    let capture_mode = if lease.is_some() {
        "pooled"
    } else {
        "spawn-per-login"
    }
    .to_string();

    busy_profiles()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(profile.to_string(), provider.to_string());
    sessions().lock().unwrap_or_else(|e| e.into_inner()).insert(
        provider.to_string(),
        WebLoginSession {
            status: "running".into(),
            profile: profile.to_string(),
            error: None,
            credential: None,
            connection_id: None,
            email: None,
            via_browser: true,
            cancel,
            capture_mode: capture_mode.clone(),
            pool_fallback_reason: pool_fallback_reason.clone(),
        },
    );

    let provider_owned = provider.to_string();
    let profile_owned = profile.to_string();
    std::thread::spawn(move || {
        let outcome = match lease.as_mut() {
            Some(lease) => {
                let endpoint = lease.session().cdp_http_url.clone();
                let outcome = capture_web_login_on_cdp(&capture_config, &endpoint);
                if matches!(outcome, Err(CaptureError::LaunchFailed(_))) {
                    // Crashed/disconnected pooled browser: do not
                    // return it to the pool for reuse.
                    lease.discard();
                }
                outcome
            }
            None => capture_web_login(&capture_config),
        };
        // Lease drop releases the session back to the pool
        // (or destroys it when discarded above).
        drop(lease);
        {
            let mut guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = guard.get_mut(&provider_owned) {
                // A DELETE may have already marked it cancelled.
                if session.status == "running" {
                    match outcome {
                        Ok(harvest) => {
                            session.status = "success".into();
                            session.credential = Some(harvest.credential);
                        }
                        Err(CaptureError::Timeout) => {
                            session.status = "timeout".into();
                            session.error =
                                Some("Login window timed out after 5 minutes — try again".into());
                        }
                        Err(CaptureError::Cancelled) => {
                            session.status = "cancelled".into();
                        }
                        Err(e) => {
                            session.status = "error".into();
                            session.error = Some(e.to_string());
                        }
                    }
                }
            }
        }
        busy_profiles()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&profile_owned);
    });

    (
        StatusCode::ACCEPTED,
        Json(json!({
            "provider": provider,
            "profile": profile,
            "status": "running",
            "captureMode": capture_mode,
            "poolFallbackReason": pool_fallback_reason,
            "browserPool": crate::browser_pool_stats_json(),
        })),
    )
        .into_response()
}

/// Extract supplied capture material from the POST body, if any.
fn supplied_material(
    provider: &str,
    body: &Value,
) -> Option<(Vec<SuppliedCookie>, HashMap<String, String>)> {
    let mut cookies: Vec<SuppliedCookie> = Vec::new();
    let mut local_storage: HashMap<String, String> = HashMap::new();
    let mut any = false;
    if let Some(header) = body
        .get("cookieHeader")
        .or_else(|| body.get("cookie"))
        .or_else(|| body.get("headers").and_then(|h| h.get("cookie")))
        .or_else(|| body.get("headers").and_then(|h| h.get("Cookie")))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        any = true;
        cookies.extend(parse_cookie_header(header));
    }
    if let Some(arr) = body.get("cookies").and_then(Value::as_array) {
        any = true;
        for c in arr {
            let name = c.get("name").and_then(Value::as_str).unwrap_or("");
            let value = c.get("value").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            cookies.push(SuppliedCookie {
                name: name.to_string(),
                value: value.to_string(),
                domain: c
                    .get("domain")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    if let Some(obj) = body.get("localStorage").and_then(Value::as_object) {
        any = true;
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                local_storage.insert(k.clone(), s.to_string());
            }
        }
    }
    if let Some(credential) = body
        .get("credential")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        any = true;
        let config = get_web_login_config(Some(provider));
        if config
            .as_ref()
            .is_some_and(|c| c.credential_from == Some("localStorageValue"))
        {
            if let Some(source) = config.as_ref().and_then(|c| c.token_sources.first()) {
                local_storage.insert(source.name.to_string(), credential.to_string());
            }
        } else if credential.contains('=') {
            cookies.extend(parse_cookie_header(credential));
        } else if let Some(source) = config.as_ref().and_then(|c| c.token_sources.first()) {
            // Bare token value for the primary cookie source.
            cookies.push(SuppliedCookie {
                name: source.name.to_string(),
                value: credential.trim().to_string(),
                domain: String::new(),
            });
        }
    }
    if any {
        Some((cookies, local_storage))
    } else {
        None
    }
}

/// POST /api/providers/web-login {provider, profile?, cookieHeader? |
/// cookies? | localStorage? | credential?}
pub async fn web_login_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let profile = sanitize_profile_name(body.get("profile").and_then(Value::as_str).unwrap_or(""));
    if get_web_login_config(Some(&provider)).is_none() {
        return err(
            StatusCode::BAD_REQUEST,
            &format!("Web login not supported for \"{provider}\""),
        );
    }
    // Oracle startWebLogin: running session is returned as-is; a busy
    // profile (another provider) is an actionable error.
    {
        let guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&provider) {
            if existing.status == "running" {
                return (
                    StatusCode::ACCEPTED,
                    Json(json!({
                        "provider": provider,
                        "profile": existing.profile,
                        "status": existing.status,
                        "captureMode": existing.capture_mode,
                        "poolFallbackReason": existing.pool_fallback_reason,
                        "browserPool": crate::browser_pool_stats_json(),
                    })),
                )
                    .into_response();
            }
        }
    }
    if let Some(other) = busy_profiles()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&profile)
        .filter(|p| *p != &provider)
        .cloned()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!(
                "Profile \"{profile}\" is already open for {other} — finish that login first or pick another profile"
            ),
        );
    }

    let Some((cookies, local_storage)) = supplied_material(&provider, &body) else {
        // No supplied material: real browser capture (202 running),
        // or the precise 501 when no browser binary exists here.
        return start_browser_capture(&state, &provider, &profile).await;
    };

    let harvest =
        harvest_supplied(&provider, &cookies, &local_storage).expect("config checked above");
    if !harvest.ready {
        return err(
            StatusCode::BAD_REQUEST,
            &format!(
                "Supplied material does not contain the required token(s) for {provider}: {} — \
                 copy the full Cookie header (or localStorage value) from a logged-in browser session",
                harvest.missing.join(", ")
            ),
        );
    }

    // Profile dir handling: create (0700) so the profile is listed
    // and reusable by a future headed driver.
    let dir = profile_dir(&state, &profile);
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }

    busy_profiles()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(profile.clone(), provider.clone());
    sessions().lock().unwrap_or_else(|e| e.into_inner()).insert(
        provider.clone(),
        WebLoginSession {
            status: "success".into(),
            profile: profile.clone(),
            error: None,
            credential: Some(harvest.credential),
            connection_id: None,
            email: None,
            via_browser: false,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            capture_mode: "manual".into(),
            pool_fallback_reason: None,
        },
    );
    busy_profiles()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&profile);
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "provider": provider,
            "profile": profile,
            "status": "success",
            "captureMode": "manual",
            "poolFallbackReason": Value::Null,
            "browserPool": crate::browser_pool_stats_json(),
        })),
    )
        .into_response()
}

/// DELETE /api/providers/web-login?provider=x — oracle
/// `cancelWebLogin`: only a running session can be cancelled.
pub async fn web_login_delete(
    State(state): State<AppState>,
    Query(q): Query<WebLoginQuery>,
) -> Response {
    let provider = q
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(provider) = provider else {
        return err(StatusCode::BAD_REQUEST, "provider is required");
    };
    let cancelled = {
        let mut guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
        match guard.get_mut(provider) {
            Some(session) if session.status == "running" => {
                session
                    .cancel
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                session.status = "cancelled".into();
                session.credential = None;
                true
            }
            _ => false,
        }
    };
    if cancelled {
        busy_profiles()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, p| p != provider);
    }
    // Clear any legacy kv marker for this provider only.
    let _ = state.store.kv_delete("webLogin", provider);
    Json(json!({ "cancelled": cancelled })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::sync::Arc;

    fn test_state() -> AppState {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().expect("db");
        let dir = std::env::temp_dir().join(format!(
            "openproxy-web-login-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        AppState {
            data_dir: Some(dir),
            store: Arc::new(store),
        }
    }

    async fn body_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn get_without_provider_lists_providers_and_profiles() {
        let state = test_state();
        let resp = web_login_get(State(state), Query(WebLoginQuery { provider: None })).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        let providers = body["providers"].as_array().unwrap();
        assert!(providers.iter().any(|v| v == "grok-web"));
        assert!(providers.iter().any(|v| v == "chatgpt-web"));
        assert!(body["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "default"));
        // Round 5: pooled-browser stats ride along additively.
        assert!(
            body["browserPool"]["maxSessions"].as_u64().is_some(),
            "{body}"
        );
        assert!(body["browserPool"]["total"].as_u64().is_some(), "{body}");
        assert!(body["browserAvailable"].is_boolean(), "{body}");
    }

    #[tokio::test]
    async fn get_unknown_provider_session_returns_404() {
        let state = test_state();
        let resp = web_login_get(
            State(state),
            Query(WebLoginQuery {
                provider: Some("gemini-web".into()),
            }),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "No login session for this provider");
    }

    #[tokio::test]
    async fn post_unsupported_provider_returns_400() {
        let state = test_state();
        let resp = web_login_post(State(state), Json(json!({"provider": "nope"}))).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Web login not supported for \"nope\"");
    }

    #[tokio::test]
    async fn post_without_material_returns_precise_501() {
        // Deterministic: disable browser capture for this process.
        // (Other tests in this module use supplied material only.)
        unsafe { std::env::set_var("OPENPROXY_WEB_LOGIN_BROWSER", "off") };
        let state = test_state();
        let resp = web_login_post(
            State(state),
            Json(json!({"provider": "grok-web", "profile": "work"})),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["code"], "web_login_browser_unavailable");
        let msg = body["error"].as_str().unwrap_or_default();
        assert!(msg.contains("cookieHeader"), "{msg}");
    }

    #[tokio::test]
    async fn post_supplied_cookie_harvests_and_get_persists() {
        let state = test_state();
        let resp = web_login_post(
            State(state.clone()),
            Json(json!({
                "provider": "grok-web",
                "profile": "work",
                "cookieHeader": "sso=test-sso-value; cf_clearance=cf-value",
            })),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["status"], "success");
        assert_eq!(body["profile"], "work");
        assert_eq!(body["captureMode"], "manual");
        assert_eq!(body["poolFallbackReason"], Value::Null);

        let resp = web_login_get(
            State(state.clone()),
            Query(WebLoginQuery {
                provider: Some("grok-web".into()),
            }),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "success");
        assert!(body["connectionId"].as_str().is_some_and(|s| !s.is_empty()));
        // Credential dropped after persist: no preview, never returned.
        assert_eq!(body["credentialPreview"], Value::Null);

        let conns = state
            .store
            .get_provider_connections(Some("grok-web"), None)
            .unwrap();
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0]["authType"], "cookie");
        assert_eq!(conns[0]["providerSpecificData"]["authMethod"], "web-login");
    }

    #[tokio::test]
    async fn post_supplied_material_missing_token_is_400() {
        let state = test_state();
        let resp = web_login_post(
            State(state),
            Json(json!({
                "provider": "uc-web",
                "cookieHeader": "__client=anon; __client_uat=0",
            })),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("__client_uat"));
    }

    #[tokio::test]
    async fn delete_requires_provider_and_cancels_only_running() {
        let state = test_state();
        let resp = web_login_delete(
            State(state.clone()),
            Query(WebLoginQuery { provider: None }),
        )
        .await;
        let (status, _) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // No session → cancelled:false (oracle cancelWebLogin).
        let resp = web_login_delete(
            State(state),
            Query(WebLoginQuery {
                provider: Some("muse-web".into()),
            }),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["cancelled"], false);
    }

    #[test]
    fn capture_needs_headed_modes() {
        let mut config = BrowserCaptureConfig::new(
            CaptureTarget {
                provider: "grok-web".into(),
                login_url: "http://127.0.0.1/login".into(),
                cookie_domain: "127.0.0.1".into(),
                token_sources: vec![],
                credential_from: None,
            },
            std::env::temp_dir().join("openproxy-headed-test"),
        );
        config.headless = HeadlessMode::Headed;
        assert!(capture_needs_headed(&config));
        config.headless = HeadlessMode::Headless;
        assert!(!capture_needs_headed(&config));
        // Auto follows display presence (either way is consistent
        // with the env this test process runs under).
        config.headless = HeadlessMode::Auto;
        let has_display = ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|v| std::env::var(v).is_ok_and(|s| !s.trim().is_empty()));
        assert_eq!(capture_needs_headed(&config), has_display);
    }

    #[test]
    fn credential_preview_uses_ellipsis() {
        assert_eq!(credential_preview("abcdefghijklmnop"), "abcdefghij…");
    }
}
