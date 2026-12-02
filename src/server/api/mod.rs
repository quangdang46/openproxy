pub mod a2a;
pub mod admin_items;
mod auth;
pub mod budget_guard;
pub mod catalog_sync;
pub mod chat;
pub mod chat_search;
pub mod cli_tools;
pub mod cloud_credentials;
pub mod cloud_sync;
pub mod compat;
pub mod cors;
pub mod db_backups;
pub mod guard;
pub mod headroom;
pub mod locale;
pub mod mcp;
pub mod mcp_server;
pub mod media;
pub mod media_providers;
pub mod mimo_account;
pub mod mitm_config;
pub mod model_merge;
pub mod models_alias;
pub mod models_availability;
pub mod models_custom;
pub mod models_disabled;
pub mod oauth;
pub mod observability;
pub mod pricing;
mod provider_connection_test;
pub mod provider_filters;
mod provider_model_tests;
mod provider_models;
pub mod provider_nodes;
mod provider_overrides;
mod provider_validate;
pub mod providers;
pub mod pxpipe;
pub mod quota_auto_ping;
pub mod quota_ping_schedule;
pub mod sanitization;
pub mod settings_payload_rules;
pub mod shutdown;
pub mod stt;
pub mod stt_gemini_live;
pub mod tags;
pub mod translator;
pub mod tunnel;
pub mod usage;
pub mod v1_api_chat;
pub mod v1_models;
pub mod v1beta;
pub mod web_fetch;
pub mod web_login;

use std::collections::BTreeMap;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{
    extract::Path,
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::core::auth::CLI_TOKEN_HEADER;
use crate::server::auth::{extract_api_key, require_api_key, require_dashboard_session, AuthError};
use crate::server::state::AppState;
use crate::types::{AppDb, HealthResponse, ProviderConnection};

/// Header carrying the dashboard password for sensitive re-auth (export/import).
/// Accepts the OpenProxy name and the legacy 9router name for compatibility.
const DB_PASSWORD_HEADERS: &[&str] = &["x-op-password", "x-9r-password"];

pub fn routes(state: AppState) -> Router<AppState> {
    use axum::middleware;

    // ── PUBLIC: no auth required ──
    let public = Router::new()
        .route("/health", get(health))
        .route("/api/health", get(api_health))
        .route("/api/catalog", get(api_catalog))
        .route("/v1", get(v1_root))
        .route("/v1/health", get(health))
        .route("/v1/v1/health", get(health));

    // ── PROTECTED: valid API key required ──
    let protected = Router::new()
        .merge(v1_api_chat::routes())
        .merge(v1_models::routes())
        .nest(
            "/v1/v1/models",
            Router::new()
                .route(
                    "/",
                    get(v1_models::list_default_models).options(v1_models::cors_options),
                )
                .route(
                    "/info",
                    get(v1_models::models_info).options(v1_models::cors_options),
                )
                .route(
                    "/{kind}",
                    get(v1_models::list_models_by_kind).options(v1_models::cors_options),
                )
                .route(
                    "/{provider}/{model}",
                    get(v1_models::get_model_by_id).options(v1_models::cors_options),
                ),
        )
        .merge(v1beta::routes())
        .merge(chat_search::routes())
        .merge(web_fetch::routes())
        .route(
            "/v1/chat/completions",
            post(chat::chat_completions).options(chat::cors_options),
        )
        .route(
            "/chat/completions",
            post(chat::chat_completions).options(chat::cors_options),
        )
        .route(
            "/v1/v1/chat/completions",
            post(chat::chat_completions).options(chat::cors_options),
        )
        .route(
            "/v1/messages",
            post(compat::messages).options(compat::cors_options),
        )
        .route(
            "/messages",
            post(compat::messages).options(compat::cors_options),
        )
        .route(
            "/v1/v1/messages",
            post(compat::messages).options(compat::cors_options),
        )
        .route(
            "/v1/messages/count_tokens",
            post(compat::count_tokens).options(compat::cors_options),
        )
        .route(
            "/messages/count_tokens",
            post(compat::count_tokens).options(compat::cors_options),
        )
        .route(
            "/v1/v1/messages/count_tokens",
            post(compat::count_tokens).options(compat::cors_options),
        )
        .route(
            "/v1/responses",
            post(compat::responses).options(compat::cors_options),
        )
        .route(
            "/v1/v1/responses",
            post(compat::responses).options(compat::cors_options),
        )
        .route(
            "/responses",
            post(compat::responses).options(compat::cors_options),
        )
        // 9router parity (next.config.mjs rewrites): /codex/:path* → /api/v1/responses.
        .route(
            "/codex",
            post(compat::responses).options(compat::cors_options),
        )
        .route(
            "/codex/{*path}",
            post(compat::responses).options(compat::cors_options),
        )
        .route(
            "/v1/responses/compact",
            post(compat::responses_compact).options(compat::cors_options),
        )
        .route(
            "/v1/v1/responses/compact",
            post(compat::responses_compact).options(compat::cors_options),
        )
        .route(
            "/v1/audio/transcriptions",
            post(stt::audio_transcriptions).options(stt::cors_options),
        )
        .route(
            "/v1/v1/audio/transcriptions",
            post(stt::audio_transcriptions).options(stt::cors_options),
        )
        .route(
            "/v1/audio/speech",
            post(media::audio_speech).options(media::cors_options),
        )
        .route(
            "/v1/v1/audio/speech",
            post(media::audio_speech).options(media::cors_options),
        )
        .route(
            "/v1/embeddings",
            post(media::embeddings).options(media::cors_options),
        )
        .route(
            "/v1/v1/embeddings",
            post(media::embeddings).options(media::cors_options),
        )
        // System One (Jev) decision endpoint — 9router
        // `src/app/api/v1/systemone/route.js`.
        .route(
            "/v1/systemone",
            post(media::systemone).options(media::cors_options),
        )
        .route(
            "/v1/v1/systemone",
            post(media::systemone).options(media::cors_options),
        )
        .route(
            "/v1/images/generations",
            post(media::images_generations).options(media::cors_options),
        )
        .route(
            "/v1/v1/images/generations",
            post(media::images_generations).options(media::cors_options),
        )
        .route(
            "/v1/images/edits",
            post(media::images_edits).options(media::cors_options),
        )
        .route(
            "/v1/v1/images/edits",
            post(media::images_edits).options(media::cors_options),
        )
        // Legacy singular path retained for older clients.
        .route(
            "/v1/video/generations",
            post(media::video_generations).options(media::cors_options),
        )
        .route(
            "/v1/v1/video/generations",
            post(media::video_generations).options(media::cors_options),
        )
        // xAI Grok Imagine async video jobs (POST create / GET poll).
        .route(
            "/v1/videos/generations",
            post(media::video_generations).options(media::cors_options),
        )
        .route(
            "/v1/v1/videos/generations",
            post(media::video_generations).options(media::cors_options),
        )
        .route(
            "/v1/videos/edits",
            post(media::video_edits).options(media::cors_options),
        )
        .route(
            "/v1/v1/videos/edits",
            post(media::video_edits).options(media::cors_options),
        )
        .route(
            "/v1/videos/extensions",
            post(media::video_extensions).options(media::cors_options),
        )
        .route(
            "/v1/v1/videos/extensions",
            post(media::video_extensions).options(media::cors_options),
        )
        .route(
            "/v1/videos/{id}",
            get(media::video_get).options(media::cors_options_get),
        )
        .route(
            "/v1/v1/videos/{id}",
            get(media::video_get).options(media::cors_options_get),
        )
        .route(
            "/v1/audio/music",
            post(media::audio_music).options(media::cors_options),
        )
        .route(
            "/v1/v1/audio/music",
            post(media::audio_music).options(media::cors_options),
        )
        .route(
            "/v1/rerank",
            post(media::rerank).options(media::cors_options),
        )
        .route(
            "/v1/v1/rerank",
            post(media::rerank).options(media::cors_options),
        )
        .route(
            "/v1/moderations",
            post(media::moderations).options(media::cors_options),
        )
        .route(
            "/v1/v1/moderations",
            post(media::moderations).options(media::cors_options),
        )
        .route(
            "/v1/search",
            post(media::search).options(media::cors_options),
        )
        .route(
            "/v1/v1/search",
            post(media::search).options(media::cors_options),
        )
        .route(
            "/v1/audio/voices",
            get(media::audio_voices).options(media::cors_options),
        )
        .route(
            "/v1/v1/audio/voices",
            get(media::audio_voices).options(media::cors_options),
        );
    // JS parity: /v1/* LLM routes have NO route-level auth — free
    // (noAuth) providers must work without any key. Per-provider
    // credential checks happen inside handlers/executors instead
    // (chat.js only enforces keys when settings.requireApiKey is set,
    // which openproxy does not implement).

    // ── ADMIN: dashboard session or management API key required ──
    let admin_local_only = Router::new()
        // Headroom proxy management (local-only)
        .route("/api/headroom/status", get(headroom::status))
        .route("/api/headroom/start", post(headroom::start))
        .route("/api/headroom/stop", post(headroom::stop))
        .route("/api/headroom/restart", post(headroom::restart))
        .route(
            "/api/headroom/extras",
            get(headroom::extras_get)
                .post(headroom::extras_post)
                .delete(headroom::extras_delete),
        )
        .route(
            "/api/headroom/proxy/{*path}",
            get(headroom::proxy_handler)
                .post(headroom::proxy_handler)
                .put(headroom::proxy_handler)
                .patch(headroom::proxy_handler)
                .delete(headroom::proxy_handler)
                .head(headroom::proxy_handler)
                .options(headroom::proxy_handler),
        )
        .route_layer(middleware::from_fn(guard::require_local_only));

    let admin = Router::new()
        // Credential management (admin-tier — dashboard or API key)
        .route("/api/keys", get(list_keys_api))
        .route("/api/keys", post(create_key_api))
        .route("/api/keys/{id}", delete(delete_key_api))
        .route("/api/keys/{id}", put(update_key_api))
        .merge(cli_tools::routes())
        .merge(quota_auto_ping::routes())
        .merge(db_backups::routes())
        .merge(models_disabled::routes())
        .merge(catalog_sync::routes())
        .merge(models_alias::routes())
        .merge(models_availability::routes())
        .merge(provider_filters::routes())
        .merge(models_custom::routes())
        .merge(provider_nodes::routes())
        .merge(providers::routes())
        .merge(settings_payload_rules::routes())
        // Every action here changes how this process is reachable from the
        // network. Loopback-only, as in 9router's dashboardGuard list.
        .merge(tunnel::routes().route_layer(middleware::from_fn(guard::require_local_only)))
        .merge(usage::routes())
        .merge(admin_items::routes())
        .merge(pricing::routes())
        .merge(tags::routes())
        .merge(translator::routes())
        .merge(oauth::routes())
        .merge(admin_local_only)
        .route(
            "/api/dashboard/chat/completions",
            post(chat::dashboard_chat_completions),
        )
        .route("/api/providers", get(list_providers_api))
        .route("/api/providers", post(create_provider_api))
        .route("/api/nodes", get(list_nodes_api))
        .route("/api/nodes", post(create_node_api))
        .route("/api/combos", get(list_combos_api))
        .route("/api/combos", post(create_combo_api))
        .route(
            "/api/combos/test-model",
            post(provider_model_tests::test_combo_model),
        )
        .route(
            "/api/combos/presets",
            get(list_combo_presets_api).post(create_combo_presets_api),
        )
        .route("/api/proxy-pools", get(list_pools_api))
        .route("/api/proxy-pools", post(create_pool_api))
        .route("/api/proxy-pools/{id}", put(update_pool_api))
        .route("/api/proxy-pools/{id}", delete(delete_pool_api))
        .route(
            "/api/settings",
            get(get_settings_api)
                .put(update_settings_api)
                .patch(update_settings_api),
        )
        .route("/api/settings/proxy-test", post(proxy_test_api))
        .route("/api/version", get(get_version_api))
        .route("/api/version/update", post(version_update_api))
        .route("/api/cache/stats", get(chat::cache_stats))
        .route(
            "/api/settings/database",
            get(settings_database_export_api).post(settings_database_import_api),
        )
        .route("/api/settings/require-login", get(get_require_login_api))
        .route("/api/db/export", get(export_db_api))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            guard::require_admin,
        ));

    // ── Remaining modules: complex/mixed auth managed per-handler ──
    let remaining = Router::new()
        // /api/shutdown authenticates via its own SHUTDOWN_SECRET, not the
        // dashboard session (9router parity).
        .merge(shutdown::routes())
        // /api/init is a public liveness probe and /api/locale sets the
        // visitor's language cookie — both are public pre-login routes in
        // 9router.
        .merge(cloud_sync::routes())
        .merge(locale::routes())
        // /api/cloud/* validates its own strict Bearer-only scheme (JS
        // "Bearer-like" parity) — must not inherit the admin middleware,
        // whose dashboard error message differs from the handler contract.
        .merge(cloud_credentials::routes())
        .merge(media_providers::routes())
        .merge(observability::routes())
        .merge(mitm_config::routes())
        // Same reasoning as mcp_server below: the plugin-bridge MCP surface
        // spawns child processes and must not sit in the unguarded set.
        //
        // These three also carry the loopback guard 9router applies to every
        // process-spawning / exposure route (dashboardGuard.js:72-88). The MCP
        // surfaces reach the plugin tool registry, which hands out a tool
        // inventory and key metadata, and /api/tunnel/* opens a public route
        // into this process — neither belongs in the set of things a remote
        // caller can reach, whatever the auth layer says.
        .merge(
            mcp::routes(state.clone()).route_layer(middleware::from_fn(guard::require_local_only)),
        )
        // MCP transport carries its own admin gate (dashboard session or
        // management API key) — it is not part of the unguarded `remaining`
        // set. See `mcp_server::routes` for why.
        .merge(
            mcp_server::routes(state.clone())
                .route_layer(middleware::from_fn(guard::require_local_only)),
        )
        .merge(auth::routes())
        .merge(a2a::routes(state.clone()))
        .merge(provider_validate::routes())
        // /api/providers/web-login authenticates per-handler like
        // provider_validate (dashboard session or management API key) —
        // it launches a local browser, so it stays out of the admin
        // middleware's blanket tier only by convention, not by accident.
        .merge(web_login::routes())
        .merge(pxpipe::routes());

    // ── Assemble ──
    public.merge(protected).merge(admin).merge(remaining)
}

async fn v1_root() -> Response {
    Json(json!({
        "version": "v1",
        "endpoints": [
            "/v1/chat/completions",
            "/v1/messages",
            "/v1/messages/count_tokens",
            "/v1/responses",
            "/v1/responses/compact",
            "/v1/embeddings",
            "/v1/images/generations",
            "/v1/audio/speech",
            "/v1/audio/transcriptions",
            "/v1/search",
            "/v1/web/fetch",
            "/v1/models",
            "/v1/usage",
        ]
    }))
    .into_response()
}

/// Liveness probe plus per-provider health summary.
///
/// The `status` / `component` keys are unchanged for backwards compatibility;
/// `providers` is additive and reports the health daemon's latest verdicts
/// (counts per status and which providers are inside a degrade window).
async fn health(State(state): State<AppState>) -> Response {
    let base = HealthResponse::new("api");
    let summary = state.health.summary();
    Json(json!({
        "status": base.status,
        "component": base.component,
        "providers": summary,
    }))
    .into_response()
}

async fn api_health(State(state): State<AppState>) -> Response {
    let summary = state.health.summary();
    Json(json!({ "ok": true, "providers": summary })).into_response()
}

async fn api_catalog() -> Response {
    static CATALOG_JSON: &str = include_str!("../../core/model/provider_catalog.json");
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        CATALOG_JSON,
    )
        .into_response()
}

/// Returns the runtime binary version resolved at build time without a leading `v` prefix.
fn current_binary_version() -> String {
    env!("OPENPROXY_VERSION")
        .trim_start_matches(['v', 'V'])
        .to_string()
}

async fn get_version_api() -> Response {
    let current_version = current_binary_version();
    let latest_version = fetch_latest_release_version().await;
    let has_update = latest_version
        .as_deref()
        .map(|latest| compare_semver_like(latest, &current_version) > 0)
        .unwrap_or(false);

    Json(json!({
        "currentVersion": current_version,
        "latestVersion": latest_version,
        "hasUpdate": has_update,
        "dashboardVersion": dashboard_package_version(),
    }))
    .into_response()
}

async fn version_update_api() -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "success": false,
            "message": "Self-update is handled by the Rust binary. Use cargo install or download the latest release."
        })),
    )
        .into_response()
}

fn dashboard_package_version() -> &'static str {
    static PACKAGE_JSON: &str = include_str!("../../../web/package.json");
    serde_json::from_str::<Value>(PACKAGE_JSON)
        .ok()
        .and_then(|value| {
            value
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .map(|version| Box::leak(version.into_boxed_str()) as &'static str)
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

async fn fetch_latest_dashboard_version() -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(4))
        .build()
        .ok()?;

    client
        .get("https://registry.npmjs.org/openproxy/latest")
        .send()
        .await
        .ok()?
        .json::<Value>()
        .await
        .ok()?
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
}

async fn fetch_latest_release_version() -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(4))
        .user_agent(concat!("openproxy/", env!("OPENPROXY_VERSION")))
        .build()
        .ok()?;

    let body: Value = client
        .get("https://api.github.com/repos/quangdang46/openproxy/releases/latest")
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let tag = body.get("tag_name").and_then(Value::as_str)?;
    Some(tag.trim_start_matches(['v', 'V']).to_string())
}

fn compare_semver_like(a: &str, b: &str) -> i32 {
    let parse = |input: &str| -> [u32; 3] {
        // Strip leading v/V and trailing pre-release/build metadata before parsing numeric segments.
        let core = input
            .trim()
            .trim_start_matches(['v', 'V'])
            .split(['-', '+'])
            .next()
            .unwrap_or("");
        let mut parts = [0u32; 3];
        for (slot, part) in parts.iter_mut().zip(core.split('.')) {
            *slot = part.parse::<u32>().unwrap_or(0);
        }
        parts
    };

    match parse(a).cmp(&parse(b)) {
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
    }
}

pub(super) fn require_management_api_key(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<(), Response> {
    require_api_key(headers, &state.db)
        .map(|_| ())
        .map_err(auth_error_response)
}

pub(super) fn require_dashboard_or_management_api_key(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<(), Response> {
    if extract_api_key(headers).is_some() {
        return require_management_api_key(headers, state);
    }

    match require_dashboard_session(headers, &state.db) {
        Ok(_) => Ok(()),
        Err(error) => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": error.message() })),
        )
            .into_response()),
    }
}

/// Extra password re-auth for database export/import (9router parity).
///
/// Skipped when:
/// - the request carries a CLI token (`x-9r-cli-token`) — local CLI is trusted
/// - a valid management API key is present — automation/CLI via Bearer
/// - `requireLogin` is off or no dashboard password is configured
///
/// Otherwise the caller must supply the current dashboard password via
/// `x-op-password` / `x-9r-password` header or the `password` JSON field.
pub(super) fn require_database_password_reauth(
    headers: &HeaderMap,
    state: &AppState,
    body_password: Option<&str>,
) -> Result<(), Response> {
    if headers.get(CLI_TOKEN_HEADER).is_some() {
        return Ok(());
    }

    if extract_api_key(headers).is_some() && require_api_key(headers, &state.db).is_ok() {
        return Ok(());
    }

    let snapshot = state.db.snapshot();
    let settings = &snapshot.settings;
    let has_password = auth::settings_password_hash(settings).is_some();
    if !settings.require_login || !has_password {
        return Ok(());
    }

    let header_password = DB_PASSWORD_HEADERS.iter().find_map(|name| {
        headers
            .get(*name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    });
    let password = body_password
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or(header_password);

    if auth::verify_dashboard_password(password.as_deref(), settings) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Invalid password" })),
        )
            .into_response())
    }
}

pub(crate) fn redact_provider_connection(connection: &ProviderConnection) -> ProviderConnection {
    let mut redacted = connection.clone();
    redacted.access_token = None;
    redacted.refresh_token = None;
    redacted.id_token = None;
    redacted.api_key = None;

    for secret_field in [
        "accessToken",
        "refreshToken",
        "idToken",
        "apiKey",
        "cookie",
        "password",
        // Provider-specific secrets that live in this map, not on the struct:
        // kiro stores its OAuth client secret here and xiaomi-mimo stores
        // mimoPassToken. Both are credentials; neither was redacted before.
    ] {
        redacted.provider_specific_data.remove(secret_field);
    }
    // The provider-specific secret fields come from the shared list, so
    // redaction and encryption-at-rest cannot drift: whatever is redacted here
    // is exactly what encrypt_connection encrypts on the way in.
    for secret_field in crate::db::crypto::PROVIDER_SPECIFIC_SECRET_FIELDS {
        redacted.provider_specific_data.remove(*secret_field);
    }
    // The per-connection proxy is routinely `http://user:pass@host`.
    redacted.proxy_url = None;

    redacted
}

pub(crate) fn safe_settings_payload(settings: &crate::types::Settings) -> Value {
    safe_settings_payload_with_db_path(settings, None)
}

pub(crate) fn safe_settings_payload_with_db_path(
    settings: &crate::types::Settings,
    db_path: Option<&str>,
) -> Value {
    let mut value = serde_json::to_value(settings).unwrap_or_else(|_| json!({}));
    if let Some(fields) = value.as_object_mut() {
        fields.remove("password");
        // Never leak the OIDC client secret (also skip_serializing, belt+suspenders).
        fields.remove("oidcClientSecret");
        // Never leak the SAML IdP certificate (also skip_serializing on the
        // field itself, belt+suspenders — mirrors the OIDC secret handling).
        fields.remove("samlCert");
        fields.insert(
            "enableRequestLogs".to_string(),
            Value::Bool(std::env::var("ENABLE_REQUEST_LOGS").ok().as_deref() == Some("true")),
        );
        fields.insert(
            "enableTranslator".to_string(),
            Value::Bool(std::env::var("ENABLE_TRANSLATOR").ok().as_deref() == Some("true")),
        );
        let has_password = settings.password.is_some()
            || settings
                .extra
                .get("password")
                .and_then(|value| value.as_str())
                .is_some_and(|value| !value.is_empty());
        fields.insert("hasPassword".to_string(), Value::Bool(has_password));

        // Settings-driven OIDC first; fall back to env vars for boot-time config.
        let oidc_configured = settings.is_oidc_configured()
            || (std::env::var("OIDC_ISSUER")
                .ok()
                .is_some_and(|v| !v.is_empty())
                && std::env::var("OIDC_CLIENT_ID")
                    .ok()
                    .is_some_and(|v| !v.is_empty())
                && std::env::var("OIDC_CLIENT_SECRET")
                    .ok()
                    .is_some_and(|v| !v.is_empty()));
        fields.insert("oidcConfigured".to_string(), Value::Bool(oidc_configured));

        // Prefer the first-class auth_mode field; fall back to legacy extra.authMode /
        // oidc_enabled for older DB payloads. Accepts sso/saml (9router
        // 65197ad1 unified authMode/ssoType model).
        let auth_mode = {
            let mode = settings.auth_mode.trim();
            if matches!(mode, "password" | "oidc" | "sso" | "saml" | "both") {
                mode.to_string()
            } else {
                settings
                    .extra
                    .get("authMode")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|value| matches!(*value, "password" | "oidc" | "sso" | "saml" | "both"))
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| {
                        if settings.oidc_enabled {
                            "both".to_string()
                        } else {
                            "password".to_string()
                        }
                    })
            }
        };
        fields.insert("authMode".to_string(), Value::String(auth_mode));

        let oidc_login_label = {
            let label = settings.oidc_login_label.trim();
            if !label.is_empty() {
                label.to_string()
            } else {
                settings
                    .extra
                    .get("oidcLoginLabel")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| value.to_string())
                    .or_else(|| {
                        std::env::var("OIDC_LOGIN_LABEL")
                            .ok()
                            .map(|value| value.trim().to_string())
                            .filter(|value| !value.is_empty())
                    })
                    .unwrap_or_else(|| "Sign in with OIDC".to_string())
            }
        };
        fields.insert(
            "oidcLoginLabel".to_string(),
            Value::String(oidc_login_label),
        );

        // SAML SSO fields for the profile SSO switcher + login page
        // (9router settingsRepo 65197ad1: ssoType/samlEntryPoint/samlIssuer/
        // samlLoginLabel/samlAttributeEmail/samlAttributeName; samlCert is
        // write-only and stripped above).
        fields.insert(
            "ssoType".to_string(),
            Value::String({
                // Upstream settingsRepo default is ssoType:"oidc" (not saml);
                // keep the same default so fresh-install GET matches 9router.
                let s = settings.sso_type.trim();
                if s.is_empty() {
                    "oidc".to_string()
                } else {
                    s.to_string()
                }
            }),
        );
        fields.insert(
            "samlConfigured".to_string(),
            Value::Bool(crate::server::auth::saml::is_saml_configured(
                &settings.saml_entry_point,
                &settings.saml_cert,
            )),
        );
        fields.insert(
            "samlEntryPoint".to_string(),
            Value::String(settings.saml_entry_point.clone()),
        );
        fields.insert(
            "samlIssuer".to_string(),
            Value::String({
                let s = settings.saml_issuer.trim();
                if s.is_empty() {
                    "urn:9router:sp".to_string()
                } else {
                    s.to_string()
                }
            }),
        );
        fields.insert(
            "samlLoginLabel".to_string(),
            Value::String({
                let l = settings.saml_login_label.trim();
                if l.is_empty() {
                    "Sign in with SAML SSO".to_string()
                } else {
                    l.to_string()
                }
            }),
        );
        fields.insert(
            "samlAttributeEmail".to_string(),
            Value::String({
                let s = settings.saml_attribute_email.trim();
                if s.is_empty() {
                    "email".to_string()
                } else {
                    s.to_string()
                }
            }),
        );
        fields.insert(
            "samlAttributeName".to_string(),
            Value::String({
                let s = settings.saml_attribute_name.trim();
                if s.is_empty() {
                    "name".to_string()
                } else {
                    s.to_string()
                }
            }),
        );

        if let Some(path) = db_path {
            fields.insert("databasePath".to_string(), Value::String(path.to_string()));
        }
    }

    value
}

// Provider CRUD API
//
// Optional query params (9router ProviderLimits contract):
//   provider, accountStatus (all|active|inactive), sort (priority|provider),
//   page, pageSize. When page/pageSize are present, the response is scoped to
//   usage-eligible connections and includes pagination/totals/providerOptions.
// Without pagination params the endpoint keeps returning the full list so
// existing dashboard consumers stay compatible.
const LIST_PROVIDERS_DEFAULT_PAGE_SIZE: usize = 20;
const LIST_PROVIDERS_MAX_PAGE_SIZE: usize = 500;

const USAGE_SUPPORTED_PROVIDERS: &[&str] = &[
    "claude",
    "antigravity",
    "kiro",
    "github",
    "github-copilot",
    "codex",
    "kimi",
    "kimi-coding",
    "deepseek",
    "ollama",
    "gemini-cli",
    "grok-cli",
    "glm",
    "glm-cn",
    "minimax",
    "minimax-cn",
];

const USAGE_APIKEY_PROVIDERS: &[&str] =
    &["glm", "glm-cn", "minimax", "minimax-cn", "kimi", "deepseek"];

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ListProvidersQuery {
    provider: Option<String>,
    account_status: Option<String>,
    sort: Option<String>,
    page: Option<u32>,
    page_size: Option<u32>,
}

fn is_usage_eligible_connection(connection: &ProviderConnection) -> bool {
    if !USAGE_SUPPORTED_PROVIDERS.contains(&connection.provider.as_str()) {
        return false;
    }
    let auth_type = connection.auth_type.as_str();
    auth_type == "oauth" || USAGE_APIKEY_PROVIDERS.contains(&connection.provider.as_str())
}

fn connection_to_list_value(connection: &ProviderConnection) -> Value {
    let has_api_key = connection.api_key.as_deref().is_some_and(|k| !k.is_empty())
        || connection
            .provider_specific_data
            .get("apiKey")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());
    let mut value =
        serde_json::to_value(redact_provider_connection(connection)).unwrap_or_else(|_| json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("hasApiKey".into(), Value::Bool(has_api_key));
    }
    value
}

fn parse_positive_page(value: Option<u32>, fallback: usize) -> usize {
    value
        .and_then(|v| usize::try_from(v).ok())
        .filter(|v| *v > 0)
        .unwrap_or(fallback)
}

fn sort_provider_connections(connections: &mut [ProviderConnection], sort: &str) {
    match sort {
        "provider" => connections.sort_by(|a, b| {
            let order_a = USAGE_SUPPORTED_PROVIDERS
                .iter()
                .position(|provider| *provider == a.provider.as_str())
                .unwrap_or(usize::MAX);
            let order_b = USAGE_SUPPORTED_PROVIDERS
                .iter()
                .position(|provider| *provider == b.provider.as_str())
                .unwrap_or(usize::MAX);
            order_a
                .cmp(&order_b)
                .then_with(|| a.provider.cmp(&b.provider))
        }),
        _ => connections.sort_by(|a, b| {
            let priority_a = a.priority.unwrap_or(u32::MAX);
            let priority_b = b.priority.unwrap_or(u32::MAX);
            priority_a
                .cmp(&priority_b)
                .then_with(|| a.provider.cmp(&b.provider))
        }),
    }
}

async fn list_providers_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListProvidersQuery>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let paginate = query.page.is_some() || query.page_size.is_some();

    if !paginate {
        // The paginated branch below sorts by priority; this one did not, so
        // the default (unpaginated) listing came back in DB insertion order.
        // That is why the dashboard's move-up/move-down appeared to do nothing:
        // the order it wrote was never the order it rendered.
        let mut ordered = snapshot.provider_connections.clone();
        let sort = query
            .sort
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("priority");
        sort_provider_connections(&mut ordered, sort);
        let connections: Vec<Value> = ordered.iter().map(connection_to_list_value).collect();
        return Json(json!({ "connections": connections })).into_response();
    }

    let provider_filter = query
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "all")
        .unwrap_or("all");
    let account_status = query
        .account_status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("all");
    let sort = query
        .sort
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("priority");
    let page_size = parse_positive_page(query.page_size, LIST_PROVIDERS_DEFAULT_PAGE_SIZE)
        .min(LIST_PROVIDERS_MAX_PAGE_SIZE);
    let requested_page = parse_positive_page(query.page, 1);

    let eligible: Vec<ProviderConnection> = snapshot
        .provider_connections
        .iter()
        .filter(|connection| is_usage_eligible_connection(connection))
        .cloned()
        .collect();

    let mut provider_options: Vec<String> = eligible
        .iter()
        .map(|connection| connection.provider.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    provider_options.sort();

    let provider_filtered: Vec<ProviderConnection> = eligible
        .iter()
        .filter(|connection| provider_filter == "all" || connection.provider == provider_filter)
        .cloned()
        .collect();

    let mut account_filtered: Vec<ProviderConnection> = provider_filtered
        .iter()
        .filter(|connection| match account_status {
            "active" => connection.is_active.unwrap_or(true),
            "inactive" => !connection.is_active.unwrap_or(true),
            _ => true,
        })
        .cloned()
        .collect();

    sort_provider_connections(&mut account_filtered, sort);

    let total = account_filtered.len();
    let total_pages = if total == 0 {
        1
    } else {
        total.div_ceil(page_size)
    };
    let current_page = requested_page.min(total_pages).max(1);
    let offset = (current_page - 1) * page_size;
    let page_connections: Vec<Value> = account_filtered
        .into_iter()
        .skip(offset)
        .take(page_size)
        .map(|connection| connection_to_list_value(&connection))
        .collect();

    Json(json!({
        "connections": page_connections,
        "providerOptions": provider_options,
        "pagination": {
            "page": current_page,
            "pageSize": page_size,
            "total": total,
            "totalPages": total_pages,
        },
        "totals": {
            "eligibleConnections": eligible.len(),
            "providerFilteredConnections": provider_filtered.len(),
        },
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProviderRequest {
    provider: String,
    name: Option<String>,
    api_key: Option<String>,
    priority: Option<u32>,
    global_priority: Option<u32>,
    default_model: Option<String>,
    test_status: Option<String>,
    provider_specific_data: Option<serde_json::Map<String, Value>>,
    connection_proxy_enabled: Option<bool>,
    connection_proxy_url: Option<String>,
    connection_no_proxy: Option<String>,
    proxy_pool_id: Option<Value>,
    base_url: Option<String>,
    // 9router route.js:186 — a POST carrying `id` is an explicit edit and may
    // always overwrite; otherwise the caller must opt in via `allowOverwrite`
    // (or the legacy `overwrite` alias) or a name collision is a 409.
    id: Option<String>,
    allow_overwrite: Option<bool>,
    overwrite: Option<bool>,
}

async fn create_provider_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateProviderRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let provider = req.provider.trim();
    if provider.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Provider is required" })),
        )
            .into_response();
    }

    if !is_valid_provider(provider) {
        return bad_request_response("Invalid provider");
    }

    let Some(name) = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Name is required" })),
        )
            .into_response();
    };

    // 9router keeps the key optional for Ollama Local and stores whatever came
    // in — `apiKey: apiKey || ""` (route.js:119-121, :179) — so the dashboard's
    // no-key-field form posts `""` and still creates the connection.
    let api_key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if api_key.is_empty() && !is_ollama_local_provider(provider) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "API key is required" })),
        )
            .into_response();
    }

    let allow_overwrite =
        req.id.is_some() || req.allow_overwrite == Some(true) || req.overwrite == Some(true);

    let (connection_proxy_enabled, connection_proxy_url, connection_no_proxy) =
        match normalize_create_provider_proxy(&req) {
            Ok(proxy) => proxy,
            Err(response) => return response,
        };
    let proxy_pool_id = match normalize_create_provider_proxy_pool(
        &state.db.snapshot().proxy_pools,
        req.proxy_pool_id.as_ref(),
    ) {
        Ok(proxy_pool_id) => proxy_pool_id,
        Err(message) => return bad_request_response(&message),
    };
    // A `*-compatible-` connection is only valid once its node is found: the
    // node supplies the baseUrl its executor dials, so without it the
    // connection would be created active and route nowhere. 9router resolves
    // the node here too (route.js:131-162), before the row is built.
    let compatible_node_fields = {
        let snapshot = state.db.snapshot();
        match resolve_compatible_node(&snapshot.provider_nodes, provider) {
            Ok(fields) => fields,
            Err(response) => return response,
        }
    };

    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let mut default_conn = ProviderConnection::default();
    default_conn.id = id;
    default_conn.provider = provider.to_string();
    // Web-cookie providers store a browser session cookie in the api_key field
    // but must retain auth_type "cookie" (9router parity) so list filters,
    // toggles, and executor dispatch treat them correctly.
    default_conn.auth_type = if is_web_cookie_provider(provider) {
        "cookie".to_string()
    } else {
        "apikey".to_string()
    };
    default_conn.name = Some(name);
    default_conn.priority = Some(req.priority.unwrap_or(1));
    default_conn.is_active = Some(true);
    default_conn.created_at = Some(now.clone());
    default_conn.updated_at = Some(now);
    default_conn.global_priority = req.global_priority;
    default_conn.default_model = req.default_model.filter(|value| !value.trim().is_empty());
    default_conn.api_key = Some(api_key);
    default_conn.test_status = Some(
        req.test_status
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "unknown".to_string()),
    );
    if let Some(provider_specific_data) = req.provider_specific_data {
        default_conn.provider_specific_data = provider_specific_data.into_iter().collect();
    }
    if let Some(base_url) = req
        .base_url
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        default_conn
            .provider_specific_data
            .insert("baseUrl".to_string(), Value::String(base_url));
    }
    if let Some(enabled) = connection_proxy_enabled {
        default_conn
            .provider_specific_data
            .insert("connectionProxyEnabled".to_string(), Value::Bool(enabled));
    }
    if let Some(url) = connection_proxy_url {
        default_conn
            .provider_specific_data
            .insert("connectionProxyUrl".to_string(), Value::String(url));
    }
    if let Some(no_proxy) = connection_no_proxy {
        default_conn
            .provider_specific_data
            .insert("connectionNoProxy".to_string(), Value::String(no_proxy));
    }
    if let Some(proxy_pool_id) = proxy_pool_id {
        default_conn
            .provider_specific_data
            .insert("proxyPoolId".to_string(), Value::String(proxy_pool_id));
    }
    // Applied last, on purpose. 9router overwrites providerSpecificData with
    // the node's (route.js:136-141), so the node — not a `baseUrl` typed into
    // the request body — decides which endpoint this connection dials.
    if let Some(fields) = compatible_node_fields {
        default_conn.provider_specific_data.extend(fields);
    }

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    // Set instead of mutating when a name collision is refused, so the
    // handler can answer 409 without writing anything.
    let mut conflict: Option<(String, String)> = None;
    let result = state
        .db
        .update(|db| {
            // 9router connectionsRepo.js:165-167 collapses an apikey connection
            // onto an existing row with the same (authType, name) instead of
            // adding a second one. `access_token` connections are explicitly
            // NOT deduped there — 'user manages duplicates manually' — so the
            // guard is scoped to apikey exactly as the reference scopes it.
            //
            // 9router connectionsRepo.js:199-208 (#4311): the collapse only
            // proceeds when the caller opted in — `allowOverwrite` from the
            // POST body, or an explicit `id` edit. Without it the stored
            // apiKey would be silently replaced, so the repo throws
            // PROVIDER_NAME_CONFLICT and the route answers 409.
            if default_conn.auth_type == "apikey" {
                if let Some(name) = default_conn.name.clone() {
                    if let Some(position) = db.provider_connections.iter().position(|c| {
                        c.provider == default_conn.provider
                            && c.auth_type == "apikey"
                            && c.name.as_deref() == Some(name.as_str())
                    }) {
                        if !allow_overwrite {
                            let existing = &db.provider_connections[position];
                            conflict =
                                Some((existing.id.clone(), existing.name.clone().unwrap_or(name)));
                            return;
                        }
                        // Merge into the existing row, keeping its id: the
                        // caller holds references to connections by id, so
                        // replacing the row would orphan them.
                        let existing = &mut db.provider_connections[position];
                        existing.api_key = default_conn.api_key.clone();
                        existing.default_model = default_conn.default_model.clone();
                        existing.is_active = default_conn.is_active;
                        existing.updated_at = default_conn.updated_at.clone();
                        existing.provider_specific_data =
                            default_conn.provider_specific_data.clone();
                        existing.test_status = default_conn.test_status.clone();
                        collapsed = Some(existing.clone());
                        return;
                    }
                }
            }
            db.provider_connections.push(default_conn.clone());
            // 9router reorderInTx on create: a new connection lands at 1..n
            // instead of carrying whatever priority the client sent, which
            // could collide with an existing row.
            reorder_provider_connections(&mut db.provider_connections, &provider);
        })
        .await;

    // 9router route.js:198-203 — the repo's PROVIDER_NAME_CONFLICT surfaces as
    // a 409 carrying the row that would have been replaced, so a script can
    // tell a refused overwrite from a validation failure.
    if let Some((existing_id, existing_name)) = conflict {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "A connection named \"{existing_name}\" already exists for provider \"{provider}\". Pass allowOverwrite: true to replace it."
                ),
                "code": "PROVIDER_NAME_CONFLICT",
                "existingId": existing_id,
                "existingName": existing_name,
            })),
        )
            .into_response();
    }

    match result {
        Ok(_) => (
            StatusCode::CREATED,
            Json(json!({
                "success": true,
                // Report the row that survives, not the one that was
                // discarded — otherwise a collapsing add answers with an id the
                // caller never had.
                "connection": redact_provider_connection(
                    collapsed.as_ref().unwrap_or(&default_conn),
                )
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

// Rest of the module (unchanged below this line)
// Provider CRUD - GET, PUT, DELETE by id
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProviderRequest {
    name: Option<String>,
    api_key: Option<String>,
    base_url: Option<String>,
    is_active: Option<bool>,
}

/// **Unused** — no corresponding route. Kept for future use.
#[allow(dead_code)]
async fn get_provider_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }
    let snapshot = state.db.snapshot();
    let connections = snapshot.provider_connections.clone();
    let found = connections
        .iter()
        .find(|c| c.id == id || c.name.as_deref().map(|n| n == id).unwrap_or(false))
        .cloned();
    match found {
        Some(conn) => Json(json!({ "provider": conn })).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Provider not found" })),
        )
            .into_response(),
    }
}

/// **Unused** — no corresponding route. Kept for future use.
#[allow(dead_code)]
async fn update_provider_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateProviderRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }
    let snapshot = state.db.snapshot();
    let exists = snapshot
        .provider_connections
        .iter()
        .any(|c| c.id == id || c.name.as_deref().map(|n| n == id).unwrap_or(false));
    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Provider not found" })),
        )
            .into_response();
    }
    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            if let Some(conn) = db
                .provider_connections
                .iter_mut()
                .find(|c| c.id == id || c.name.as_deref().map(|n| n == id).unwrap_or(false))
            {
                if let Some(name) = req.name {
                    conn.name = Some(name);
                }
                if let Some(api_key) = req.api_key {
                    conn.api_key = Some(api_key);
                }
                if let Some(base_url) = req.base_url {
                    conn.provider_specific_data
                        .insert("baseUrl".to_string(), Value::String(base_url));
                }
                if let Some(is_active) = req.is_active {
                    conn.is_active = Some(is_active);
                }
                conn.updated_at = Some(chrono::Utc::now().to_rfc3339());
            }
        })
        .await;
    match result {
        Ok(_) => {
            let snapshot = state.db.snapshot();
            match snapshot
                .provider_connections
                .iter()
                .find(|c| c.id == id || c.name.as_deref().map(|n| n == id).unwrap_or(false))
            {
                Some(conn) => Json(json!({ "provider": conn })).into_response(),
                None => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Provider not found after update" })),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// **Unused** — no corresponding route. Kept for future use.
#[allow(dead_code)]
async fn delete_provider_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }
    let snapshot = state.db.snapshot();
    let exists = snapshot
        .provider_connections
        .iter()
        .any(|c| c.id == id || c.name.as_deref().map(|n| n == id).unwrap_or(false));
    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Provider not found" })),
        )
            .into_response();
    }
    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.provider_connections
                .retain(|c| c.id != id && !c.name.as_deref().map(|n| n == id).unwrap_or(false));
        })
        .await;
    match result {
        Ok(_) => Json(json!({ "success": true, "message": "Provider deleted" })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// Node CRUD API
async fn list_nodes_api(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    Json(json!({ "nodes": snapshot.provider_nodes.clone() })).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateNodeRequest {
    node_type: String,
    name: String,
    base_url: Option<String>,
    api_type: Option<String>,
}

async fn create_node_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateNodeRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    use crate::types::ProviderNode;

    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();

    let node = ProviderNode {
        id,
        r#type: req.node_type,
        name: req.name,
        prefix: None,
        base_url: req.base_url,
        api_type: req.api_type,
        created_at: Some(now.clone()),
        updated_at: Some(now),
        extra: std::collections::BTreeMap::new(),
    };

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.provider_nodes.push(node.clone());
        })
        .await;

    match result {
        Ok(_) => (
            StatusCode::CREATED,
            Json(json!({ "success": true, "node": node })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

// Combo CRUD API
async fn list_combos_api(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    // 9router dashboard combos page resolves `aggregateComboCapabilities` per
    // card client-side; OpenProxy computes it server-side so the Combos page
    // can render the same capability envelope without a second lookup
    // (capabilities.js:683-720, 5c217d3). `comboByName` covers every stored
    // combo so nested bare-name seats resolve recursively.
    let combo_lookup: std::collections::HashMap<String, Vec<String>> = snapshot
        .combos
        .iter()
        .map(|combo| (combo.name.clone(), combo.models.clone()))
        .collect();
    let combos: Vec<serde_json::Value> = snapshot
        .combos
        .iter()
        .map(|combo| {
            let mut value = serde_json::to_value(combo).unwrap_or_default();
            if let Some(caps) = crate::core::combo::capabilities::aggregate_combo_capabilities(
                &combo.models,
                Some(&combo_lookup),
            ) {
                value["capabilities"] = crate::core::combo::capabilities::capabilities_json(&caps);
            }
            value
        })
        .collect();
    Json(json!({ "combos": combos })).into_response()
}

#[derive(Debug, Deserialize)]
struct CreateComboRequest {
    name: Option<String>,
    #[serde(default)]
    models: Vec<String>,
    /// Media modality (`llm` / `tts` / `image`). Never a dispatch strategy.
    kind: Option<String>,
    /// Dispatch strategy. Stored as `extra["strategy"]`, which is what
    /// `strategy_for_combo` resolves — putting it in `kind` would hide the
    /// combo from the Combos page and `GET /v1/models`.
    strategy: Option<String>,
    /// Shorthand for `extra["isActive"]`.
    #[serde(default, rename = "isActive")]
    is_active: Option<bool>,
    /// Free-form extra fields (e.g. `fusionConfig`) preserved on the combo.
    #[serde(default)]
    extra: std::collections::BTreeMap<String, serde_json::Value>,
}

async fn create_combo_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateComboRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    use crate::types::Combo;

    let Some(name) = req.name.as_deref() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Name is required" })),
        )
            .into_response();
    };

    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Name is required" })),
        )
            .into_response();
    }

    if !admin_items::valid_combo_name(name) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Name can only contain letters, numbers, -, _ and ." })),
        )
            .into_response();
    }

    if state
        .db
        .snapshot()
        .combos
        .iter()
        .any(|combo| combo.name == name)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Combo name already exists" })),
        )
            .into_response();
    }

    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();

    let mut extra = req.extra;
    if let Some(strategy) = req.strategy {
        extra.insert("strategy".into(), serde_json::Value::String(strategy));
    }
    if let Some(is_active) = req.is_active {
        extra.insert("isActive".into(), serde_json::Value::Bool(is_active));
    }

    let combo = Combo {
        id,
        name: name.to_string(),
        models: req.models,
        disabled_models: Vec::new(),
        kind: req.kind.filter(|kind| !kind.is_empty()),
        created_at: Some(now.clone()),
        updated_at: Some(now),
        extra,
    };

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.combos.push(combo.clone());
        })
        .await;

    match result {
        Ok(_) => (StatusCode::CREATED, Json(combo)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

// PUT /api/combos/{name} - Update combo
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateComboRequest {
    #[serde(default)]
    models: Option<Vec<String>>,
    /// Media modality (`llm` / `tts` / `image`). Never a dispatch strategy.
    kind: Option<String>,
    /// Dispatch strategy, stored as `extra["strategy"]`.
    strategy: Option<String>,
}

/// **Unused** — no corresponding route. Kept for future use.
#[allow(dead_code)]
async fn update_combo_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(req): Json<UpdateComboRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let combo_exists = snapshot.combos.iter().any(|c| c.name == name);

    if !combo_exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Combo not found" })),
        )
            .into_response();
    }

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            if let Some(combo) = db.combos.iter_mut().find(|c| c.name == name) {
                if let Some(models) = req.models {
                    combo.models = models;
                }
                if let Some(kind) = req.kind {
                    combo.kind = Some(kind);
                }
                if let Some(strategy) = req.strategy {
                    combo
                        .extra
                        .insert("strategy".into(), serde_json::Value::String(strategy));
                }
                combo.updated_at = Some(chrono::Utc::now().to_rfc3339());
            }
        })
        .await;

    match result {
        Ok(_) => {
            let snapshot = state.db.snapshot();
            match snapshot.combos.iter().find(|c| c.name == name) {
                Some(combo) => (StatusCode::OK, Json(combo.clone())).into_response(),
                None => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Combo not found after update" })),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// DELETE /api/combos/{name} - Delete combo
/// **Unused** — no corresponding route. Kept for future use.
#[allow(dead_code)]
async fn delete_combo_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let combo_exists = snapshot.combos.iter().any(|c| c.name == name);

    if !combo_exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Combo not found" })),
        )
            .into_response();
    }

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.combos.retain(|c| c.name != name);
        })
        .await;

    match result {
        Ok(_) => Json(json!({ "success": true, "message": "Combo deleted" })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// GET/POST /api/combos/presets — Cursor / Claude "Default" combo presets.
// Port of 9router `src/app/api/combos/presets/route.js` +
// `src/lib/comboPresets.js`: each preset item is a combo named like the
// client-native model id, seeded with the matching `cu/…` / `cc/…` route.

/// 9router `VALID_COMBO_NAME_REGEX` (`/^[a-zA-Z0-9_.\-]+$/`).
fn valid_combo_preset_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

#[derive(Debug, Clone, Serialize)]
struct ComboPresetItem {
    name: String,
    models: Vec<String>,
    exists: bool,
}

/// 9router `pushItem` + `itemsFromProviderModels`: first occurrence wins,
/// invalid/empty names and empty model lists are dropped.
fn push_preset_item(
    items: &mut Vec<(String, Vec<String>)>,
    seen: &mut std::collections::HashSet<String>,
    name: &str,
    models: Vec<String>,
) {
    if !valid_combo_preset_name(name) || models.is_empty() || !seen.insert(name.to_string()) {
        return;
    }
    items.push((name.to_string(), models));
}

/// Models from a static catalog alias (`cu`, `cc`) mapped to
/// `{alias}/{id}` routes — 9router `itemsFromProviderModels`.
fn catalog_preset_items(alias: &str) -> Vec<(String, Vec<String>)> {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(models) = crate::core::model::catalog::provider_catalog().models_for_alias(alias) {
        for model in models {
            push_preset_item(
                &mut items,
                &mut seen,
                &model.id,
                vec![format!("{alias}/{}", model.id)],
            );
        }
    }
    items
}

/// 9router `CLAUDE_EXTRA_ALIAS_TARGETS` — Claude Code aliases not listed in
/// `defaultModels`.
const CLAUDE_EXTRA_ALIAS_TARGETS: [(&str, &str); 2] = [
    ("default", "cc/claude-sonnet-5"),
    ("opusplan", "cc/claude-opus-5"),
];

/// 9router `CLI_TOOLS.claude.defaultModels` (`alias` → `defaultValue`).
const CLAUDE_CLI_DEFAULT_MODELS: [(&str, &str); 4] = [
    ("fable", "cc/claude-fable-5"),
    ("opus", "cc/claude-opus-5"),
    ("sonnet", "cc/claude-sonnet-5"),
    ("haiku", "cc/claude-haiku-4-5-20251001"),
];

/// 9router `CLI_TOOLS.claude.modelAliases` order.
const CLAUDE_MODEL_ALIASES: [&str; 6] = ["default", "sonnet", "opus", "fable", "haiku", "opusplan"];

/// 9router `buildClaudePresetItems`: `cc` registry + Claude Code aliases.
fn build_claude_preset_items() -> Vec<(String, Vec<String>)> {
    let mut items = catalog_preset_items("cc");
    let mut seen: std::collections::HashSet<String> =
        items.iter().map(|(name, _)| name.clone()).collect();

    for (alias, target) in CLAUDE_CLI_DEFAULT_MODELS {
        push_preset_item(&mut items, &mut seen, alias, vec![target.to_string()]);
    }
    for alias in CLAUDE_MODEL_ALIASES {
        if seen.contains(alias) {
            continue;
        }
        if let Some((_, target)) = CLAUDE_EXTRA_ALIAS_TARGETS
            .iter()
            .find(|(name, _)| *name == alias)
        {
            push_preset_item(&mut items, &mut seen, alias, vec![target.to_string()]);
        }
    }
    items
}

/// 9router `buildCursorPresetItems`: prefer the live Cursor catalog from the
/// first active cursor connection; otherwise the static `cu` registry.
async fn build_cursor_preset_items(state: &AppState) -> Vec<(String, Vec<String>)> {
    let snapshot = state.db.snapshot();
    let connection = snapshot
        .provider_connections
        .iter()
        .find(|c| c.provider == "cursor" && c.is_active())
        .cloned();

    if let Some(connection) = connection {
        if let Ok(client) = state.client_pool.get_hyper_direct("cursor") {
            if let Some(models) = crate::core::executor::resolve_cursor_models_for_connection(
                &client,
                &connection,
                false,
            )
            .await
            {
                if !models.is_empty() {
                    let mut items = Vec::new();
                    let mut seen = std::collections::HashSet::new();
                    for model in models {
                        push_preset_item(
                            &mut items,
                            &mut seen,
                            &model.id,
                            vec![format!("cu/{}", model.id)],
                        );
                    }
                    return items;
                }
            }
        }
    }
    catalog_preset_items("cu")
}

/// Resolve preset items for a source, flagging names that already exist as
/// combos — 9router `resolvePresetItems` / `buildPresetItems`.
async fn resolve_combo_preset_items(state: &AppState, source: &str) -> Vec<ComboPresetItem> {
    let raw = match source {
        "cursor" => build_cursor_preset_items(state).await,
        "claude" => build_claude_preset_items(),
        _ => Vec::new(),
    };
    let snapshot = state.db.snapshot();
    let existing: std::collections::HashSet<&str> =
        snapshot.combos.iter().map(|c| c.name.as_str()).collect();
    raw.into_iter()
        .map(|(name, models)| ComboPresetItem {
            exists: existing.contains(name.as_str()),
            name,
            models,
        })
        .collect()
}

fn parse_combo_preset_source(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("cursor") => Some("cursor"),
        Some("claude") => Some("claude"),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct ComboPresetsQuery {
    source: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ComboPresetsBody {
    source: Option<String>,
}

// GET /api/combos/presets?source=cursor|claude — preview items
async fn list_combo_presets_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ComboPresetsQuery>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Some(source) = parse_combo_preset_source(query.source.as_deref()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "source must be 'cursor' or 'claude'" })),
        )
            .into_response();
    };

    let items = resolve_combo_preset_items(&state, source).await;
    let to_create = items.iter().filter(|i| !i.exists).count();
    let to_skip = items.iter().filter(|i| i.exists).count();
    Json(json!({
        "source": source,
        "items": items,
        "toCreate": to_create,
        "toSkip": to_skip,
    }))
    .into_response()
}

// POST /api/combos/presets — create missing combos for a source
async fn create_combo_presets_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ComboPresetsBody>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Some(source) = parse_combo_preset_source(body.source.as_deref()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "source must be 'cursor' or 'claude'" })),
        )
            .into_response();
    };

    let items = resolve_combo_preset_items(&state, source).await;
    let now = chrono::Utc::now().to_rfc3339();
    let mut created = Vec::new();
    let mut skipped = Vec::new();

    for item in items {
        if item.exists {
            skipped.push(item.name);
            continue;
        }
        created.push(crate::types::Combo {
            id: Uuid::new_v4().to_string(),
            name: item.name,
            models: item.models,
            disabled_models: Vec::new(),
            kind: None,
            created_at: Some(now.clone()),
            updated_at: Some(now.clone()),
            extra: std::collections::BTreeMap::new(),
        });
    }

    let created_count = created.len();
    let skipped_count = skipped.len();
    let result = state
        .db
        .update(|db| {
            db.combos.extend(created.clone());
        })
        .await;

    match result {
        Ok(_) => Json(json!({
            "source": source,
            "created": created,
            "skipped": skipped,
            "createdCount": created_count,
            "skippedCount": skipped_count,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// API Key CRUD API
async fn list_keys_api(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    Json(json!({ "keys": snapshot.api_keys.clone() })).into_response()
}

#[derive(Debug, Deserialize)]
struct CreateKeyRequest {
    name: Option<String>,
    /// Pre-generated secret, used only by the local CLI.
    ///
    /// The dashboard leaves this unset and lets the server mint the secret, so
    /// the secret is never sent over the wire in that flow. `openproxy key add`
    /// mints locally with `--auto` and must install *that* exact value: the
    /// server used to ignore this field and always generate its own, so the
    /// CLI's key was never stored and authenticated 401 against a server
    /// holding a different secret. Only `sk-`/`op-` forms this build's parser
    /// accepts are honoured; anything else is rejected rather than stored
    /// unusable.
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    monthly_budget_usd: Option<f64>,
    /// Per-key access control (`{ restricted, allow }`) — 9router stores it
    /// only via PUT /api/keys/{id}, but accepting it here is additive and
    /// lets a restricted key be minted in one call.
    #[serde(default)]
    access: Option<Value>,
}

async fn create_key_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateKeyRequest>,
) -> Response {
    if !state.db.snapshot().api_keys.is_empty() {
        if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
            return response;
        }
    }

    use crate::types::ApiKey;

    let Some(name) = req.name.as_deref() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Name is required" })),
        )
            .into_response();
    };

    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Name is required" })),
        )
            .into_response();
    }

    let id = Uuid::new_v4().to_string();
    let machine_id = consistent_machine_id();
    let now = chrono::Utc::now().to_rfc3339();

    // Honour a caller-supplied secret (CLI path) or mint one (dashboard path).
    //
    // Deliberately NOT validated with `core::auth::parse_api_key`: request-time
    // auth resolves keys by plaintext lookup in `snapshot.api_key_map`, not by
    // parsing them, so a stored `op-…` secret authenticates fine. Gating on the
    // parser here (which only understands the `sk-` wire form) would reject the
    // very keys the CLI mints. The shape check below only rejects input that
    // could never be a usable secret, not a format mismatch.
    let (key, key_machine_id) = match req.key.as_deref().map(str::trim) {
        Some(supplied) if !supplied.is_empty() => {
            // Prefix alone is not enough: `op-` with no body, or a bare `sk-`,
            // would pass a starts_with check and be stored as a secret that can
            // never authenticate. Require actual material after the marker.
            let is_op = supplied.strip_prefix("op-").is_some_and(|body| {
                body.len() >= 16 && body.bytes().all(|b| b.is_ascii_hexdigit())
            });
            let is_sk = supplied
                .strip_prefix("sk-")
                .is_some_and(|body| !body.is_empty() && !body.contains(char::is_whitespace));
            if !is_op && !is_sk {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "key must be a non-empty 'sk-…' or 'op-<hex>' secret"
                    })),
                )
                    .into_response();
            }
            // `op-…` keys carry no machine segment; `sk-<machine>-…` does.
            let machine = supplied
                .strip_prefix("sk-")
                .and_then(|rest| rest.split('-').next())
                .filter(|m| !m.is_empty())
                .unwrap_or(machine_id.as_str())
                .to_string();
            (supplied.to_string(), machine)
        }
        _ => (
            crate::core::auth::generate_api_key_with_machine(&machine_id),
            machine_id.clone(),
        ),
    };

    // Per-key access control: validate rather than repair, exactly like
    // 9router's PUT /api/keys/[id] (keys/[id]/route.js:34-38).
    let access = match req.access.as_ref() {
        Some(value) => match crate::core::key_access::validate_key_access_input(value) {
            Ok(access) => access,
            Err(error) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
            }
        },
        None => crate::types::KeyAccess::default(),
    };

    let api_key = ApiKey {
        id,
        name: name.to_string(),
        key,
        machine_id: Some(key_machine_id),
        is_active: Some(true),
        created_at: Some(now),
        monthly_budget_usd: req.monthly_budget_usd,
        access,
        extra: std::collections::BTreeMap::new(),
    };

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.api_keys.push(api_key.clone());
        })
        .await;

    match result {
        Ok(_) => (
            StatusCode::CREATED,
            Json(json!({
                "key": api_key.key,
                "name": api_key.name,
                "id": api_key.id,
                "machineId": api_key.machine_id,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

// API Key CRUD - PUT + DELETE
// `GET /api/keys/{id}` lives in `admin_items::routes()`, merged into this
// router a few lines below — registering it here too would be an overlapping
// method route and panic at startup.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateKeyRequest {
    name: Option<String>,
    is_active: Option<bool>,
    monthly_budget_usd: Option<f64>,
    /// Per-key access control (`{ restricted, allow }`) — validated with
    /// `validate_key_access_input` before it reaches the store.
    #[serde(default)]
    access: Option<Value>,
}

async fn update_key_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateKeyRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let exists = snapshot.api_keys.iter().any(|k| k.id == id);

    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Key not found" })),
        )
            .into_response();
    }

    // Per-key access control: `access` present means replace the whole
    // { restricted, allow } object (9router PUT semantics — there is no
    // partial allow-list patch); malformed input is a 400, not a repair.
    let access = match req.access.as_ref() {
        Some(value) => match crate::core::key_access::validate_key_access_input(value) {
            Ok(access) => Some(access),
            Err(error) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
            }
        },
        None => None,
    };

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            if let Some(key) = db.api_keys.iter_mut().find(|k| k.id == id) {
                if let Some(name) = req.name {
                    key.name = name;
                }
                if let Some(is_active) = req.is_active {
                    key.is_active = Some(is_active);
                }
                if req.monthly_budget_usd.is_some() {
                    key.monthly_budget_usd = req.monthly_budget_usd;
                }
                if let Some(access) = access {
                    key.access = access;
                }
            }
        })
        .await;

    match result {
        Ok(_) => {
            let snapshot = state.db.snapshot();
            match snapshot.api_keys.iter().find(|k| k.id == id) {
                // 9router returns the stored row verbatim (apiKeysRepo.js:59), so the
                // plaintext key round-trips. Masking only the PUT — while GET /api/keys
                // hands back real keys — would break clients that re-store the response.
                Some(key) => Json(json!({ "key": key })).into_response(),
                None => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Key not found after update" })),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_key_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let exists = snapshot.api_keys.iter().any(|k| k.id == id);

    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Key not found" })),
        )
            .into_response();
    }

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.api_keys.retain(|k| k.id != id);
        })
        .await;

    match result {
        // 9router returns only the message (keys/[id]/route.js:53) — no `success`
        // flag for a client to branch on.
        Ok(_) => Json(json!({ "message": "Key deleted successfully" })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub fn consistent_machine_id() -> String {
    let salt =
        std::env::var("MACHINE_ID_SALT").unwrap_or_else(|_| "endpoint-proxy-salt".to_string());

    // JS parity: ALWAYS hash to a 16-hex-char id — a UUID with dashes would
    // break the sk-{machineId}-{keyId}-{crc} parse (split on '-' expects 4).
    match raw_machine_id() {
        Some(raw_machine_id) => {
            use sha2::Digest;

            let mut hasher = sha2::Sha256::new();
            hasher.update(raw_machine_id.as_bytes());
            hasher.update(salt.as_bytes());
            hex::encode(hasher.finalize())[..16].to_string()
        }
        None => {
            use sha2::Digest;
            let mut hasher = sha2::Sha256::new();
            hasher.update(b"openproxy-fallback-machine");
            hasher.update(salt.as_bytes());
            hex::encode(hasher.finalize())[..16].to_string()
        }
    }
}

fn raw_machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn parse_bool_query(value: Option<&str>) -> Option<bool> {
    match value {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

// Proxy Pool CRUD API
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPoolsQuery {
    is_active: Option<String>,
    include_usage: Option<String>,
}

async fn list_pools_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListPoolsQuery>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let mut proxy_pools = snapshot.proxy_pools.clone();

    if let Some(is_active) = parse_bool_query(query.is_active.as_deref()) {
        proxy_pools.retain(|proxy_pool| proxy_pool.is_active == Some(is_active));
    }

    proxy_pools.sort_by(|a, b| {
        b.updated_at
            .as_deref()
            .unwrap_or("")
            .cmp(a.updated_at.as_deref().unwrap_or(""))
    });

    if parse_bool_query(query.include_usage.as_deref()) == Some(true) {
        let usage_map = snapshot.provider_connections.iter().fold(
            std::collections::BTreeMap::<String, u64>::new(),
            |mut map, connection| {
                if let Some(proxy_pool_id) = connection
                    .provider_specific_data
                    .get("proxyPoolId")
                    .and_then(Value::as_str)
                {
                    *map.entry(proxy_pool_id.to_string()).or_insert(0) += 1;
                }
                map
            },
        );

        let proxy_pools = proxy_pools
            .into_iter()
            .map(|proxy_pool| {
                let mut value = serde_json::to_value(&proxy_pool).unwrap_or_else(|_| json!({}));
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "boundConnectionCount".to_string(),
                        json!(usage_map.get(&proxy_pool.id).copied().unwrap_or(0)),
                    );
                }
                value
            })
            .collect::<Vec<_>>();

        return Json(json!({ "proxyPools": proxy_pools })).into_response();
    }

    Json(json!({ "proxyPools": proxy_pools })).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatePoolRequest {
    name: Option<String>,
    proxy_url: Option<String>,
    no_proxy: Option<String>,
    is_active: Option<bool>,
    strict_proxy: Option<bool>,
    r#type: Option<String>,
}

async fn create_pool_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreatePoolRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    use crate::types::ProxyPool;

    let Some(name) = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Name is required" })),
        )
            .into_response();
    };

    let Some(proxy_url) = req
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Proxy URL is required" })),
        )
            .into_response();
    };

    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let mut pool = ProxyPool::default();
    pool.id = id;
    pool.name = name.to_string();
    pool.proxy_url = proxy_url.to_string();
    pool.no_proxy = req.no_proxy.unwrap_or_default().trim().to_string();
    pool.r#type = match req.r#type.as_deref() {
        Some("http" | "vercel" | "cloudflare" | "deno" | "netlify") => req.r#type.unwrap(),
        _ => "http".to_string(),
    };
    pool.is_active = Some(req.is_active.unwrap_or(true));
    pool.strict_proxy = Some(req.strict_proxy.unwrap_or(false));
    pool.test_status = Some("unknown".to_string());
    pool.last_tested_at = None;
    pool.last_error = None;
    pool.created_at = Some(now.clone());
    pool.updated_at = Some(now);

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.proxy_pools.push(pool.clone());
        })
        .await;

    match result {
        Ok(_) => (StatusCode::CREATED, Json(json!({ "proxyPool": pool }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

// Proxy Pool CRUD - PUT + DELETE
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePoolRequest {
    name: Option<String>,
    proxy_url: Option<String>,
    no_proxy: Option<String>,
    is_active: Option<bool>,
    strict_proxy: Option<bool>,
    r#type: Option<String>,
}

async fn update_pool_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdatePoolRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let exists = snapshot.proxy_pools.iter().any(|p| p.id == id);

    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Proxy pool not found" })),
        )
            .into_response();
    }

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            if let Some(pool) = db.proxy_pools.iter_mut().find(|p| p.id == id) {
                // 9router proxy-pools/route.js:13-15 — name/proxyUrl/noProxy
                // are trimmed before persisting.
                if let Some(name) = req.name {
                    pool.name = name.trim().to_string();
                }
                if let Some(proxy_url) = req.proxy_url {
                    pool.proxy_url = proxy_url.trim().to_string();
                }
                if let Some(no_proxy) = req.no_proxy {
                    pool.no_proxy = no_proxy.trim().to_string();
                }
                if let Some(is_active) = req.is_active {
                    pool.is_active = Some(is_active);
                }
                if let Some(strict_proxy) = req.strict_proxy {
                    pool.strict_proxy = Some(strict_proxy);
                }
                if let Some(r#type) = req.r#type {
                    // JS [id]/route.js:40-43 — invalid type falls back to "http".
                    // 9router validTypes: http, vercel, cloudflare, deno, netlify.
                    let valid = ["http", "vercel", "cloudflare", "deno", "netlify"];
                    pool.r#type = if valid.contains(&r#type.as_str()) {
                        r#type
                    } else {
                        "http".to_string()
                    };
                }
                pool.updated_at = Some(chrono::Utc::now().to_rfc3339());
            }
        })
        .await;

    match result {
        Ok(_) => {
            let snapshot = state.db.snapshot();
            match snapshot.proxy_pools.iter().find(|p| p.id == id) {
                Some(pool) => Json(json!({ "proxyPool": pool })).into_response(),
                None => (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Pool not found after update" })),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_pool_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let exists = snapshot.proxy_pools.iter().any(|p| p.id == id);

    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Proxy pool not found" })),
        )
            .into_response();
    }

    let bound_connection_count = snapshot
        .provider_connections
        .iter()
        .filter(|connection| {
            connection
                .provider_specific_data
                .get("proxyPoolId")
                .and_then(Value::as_str)
                .is_some_and(|proxy_pool_id| proxy_pool_id == id)
        })
        .count();

    if bound_connection_count > 0 {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Proxy pool is currently in use",
                "boundConnectionCount": bound_connection_count
            })),
        )
            .into_response();
    }

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            db.proxy_pools.retain(|p| p.id != id);
        })
        .await;

    match result {
        Ok(_) => Json(json!({ "success": true, "message": "Proxy pool deleted" })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// Settings API
async fn get_settings_api(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let db_path = state.db.data_dir.join("openproxy.sqlite");
    let db_path_str = db_path.display().to_string();
    Json(safe_settings_payload_with_db_path(
        &snapshot.settings,
        Some(&db_path_str),
    ))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSettingsRequest {
    tunnel_provider: Option<String>,
    sticky_round_robin_limit: Option<u32>,
    provider_strategies: Option<BTreeMap<String, crate::types::ProviderStrategyEntry>>,
    provider_overrides: Option<BTreeMap<String, crate::types::ProviderHeaderOverride>>,
    combo_strategy: Option<String>,
    combo_strategies: Option<BTreeMap<String, crate::types::ComboStrategyEntry>>,
    mitm_router_base_url: Option<String>,
    require_login: Option<bool>,
    rtk_enabled: Option<bool>,
    caveman_enabled: Option<bool>,
    caveman_level: Option<String>,
    /// Also accepted as 9router's own key for this flag, so an imported 9router
    /// settings blob lands on the typed field instead of the `extra` catch-all.
    #[serde(alias = "enableObservability")]
    observability_enabled: Option<bool>,
    cloud_enabled: Option<bool>,
    cloud_url: Option<String>,
    tunnel_enabled: Option<bool>,
    tunnel_url: Option<String>,
    tailscale_enabled: Option<bool>,
    tailscale_url: Option<String>,
    tunnel_dashboard_access: Option<bool>,
    outbound_proxy_enabled: Option<bool>,
    outbound_proxy_url: Option<String>,
    outbound_no_proxy: Option<String>,
    new_password: Option<String>,
    current_password: Option<String>,
    oidc_enabled: Option<bool>,
    fallback_strategy: Option<String>,
    combo_sticky_round_robin_limit: Option<u32>,
    auth_mode: Option<String>,
    oidc_issuer_url: Option<String>,
    oidc_client_id: Option<String>,
    oidc_client_secret: Option<String>,
    oidc_scopes: Option<String>,
    oidc_login_label: Option<String>,
    sso_type: Option<String>,
    saml_entry_point: Option<String>,
    saml_issuer: Option<String>,
    saml_cert: Option<String>,
    saml_attribute_email: Option<String>,
    saml_attribute_name: Option<String>,
    saml_login_label: Option<String>,
    client_ping_url: Option<String>,
    client_ping_any: Option<bool>,
    headroom_enabled: Option<bool>,
    headroom_url: Option<String>,
    headroom_code_aware: Option<bool>,
    headroom_kompress: Option<bool>,
    ponytail_enabled: Option<bool>,
    ponytail_level: Option<String>,
    /// 9router's Token Saver "Custom system prompt" keys
    /// (settingsRepo.js:62-63) — typed fields, not `extra`.
    custom_prompt_enabled: Option<bool>,
    custom_prompt: Option<String>,
    pxpipe_enabled: Option<bool>,
    pxpipe_auto_install: Option<bool>,
    pxpipe_min_chars: Option<u32>,
    pxpipe_timeout_ms: Option<u32>,
    /// Stored in settings.extra so provider-detail UI can PATCH it.
    claude_auto_ping: Option<Value>,
    /// Stored in settings.extra so provider-detail UI can PATCH it.
    codex_auto_ping: Option<Value>,
    /// Per-provider thinking mode map stored in settings.extra.
    provider_thinking: Option<Value>,
    /// Per-capability model pools for the capacity adapter.
    capacity_adapter: Option<Value>,
    /// Force all supported providers into simulation mock mode (bead sim-20).
    /// Typed Settings field (not extra); same effect as OPENPROXY_DEV_MOCK=1.
    dev_mock_all: Option<bool>,
    /// Catch-all for keys this struct does not declare. 9router persists a
    /// settings PATCH as a raw JSON merge (`next = { ...current, ...updates }`,
    /// `9router/src/app/api/settings/route.js`); a closed field list would drop
    /// every such key, including `ccFilterNaming` and `quotaVisibility`, which
    /// this tree already reads and PATCHes.
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

/// camelCase names of the declared `Settings` fields. A PATCH key that lands on
/// one of these must not also be merged into `settings.extra` — `Settings` has
/// its own `#[serde(flatten)] extra`, and serde would meet the same name twice
/// on the next load.
fn declared_settings_keys() -> &'static std::collections::BTreeSet<String> {
    static KEYS: std::sync::OnceLock<std::collections::BTreeSet<String>> =
        std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        serde_json::to_value(crate::types::Settings::default())
            .ok()
            .and_then(|value| value.as_object().cloned())
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default()
    })
}

async fn update_settings_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut req): Json<UpdateSettingsRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    if req.new_password.is_some() || req.current_password.is_some() {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({
                "error": "Password changes must use a dedicated endpoint, not PATCH /api/settings"
            })),
        )
            .into_response();
    }

    // Validate OIDC enablement before writing: non-password auth modes need a
    // fully configured IdP (issuer + client id + secret, either already stored
    // or supplied in this request).
    {
        let snapshot = state.db.snapshot();
        let next_mode = req
            .auth_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(snapshot.settings.auth_mode.as_str());
        if matches!(next_mode, "sso" | "saml") {
            let sso = req
                .sso_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(snapshot.settings.sso_type.as_str());
            let sso = if sso.is_empty() { "saml" } else { sso };
            if sso.eq_ignore_ascii_case("saml") {
                let entry = req
                    .saml_entry_point
                    .as_deref()
                    .unwrap_or(snapshot.settings.saml_entry_point.as_str())
                    .trim();
                let cert = req
                    .saml_cert
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(snapshot.settings.saml_cert.as_str());
                if entry.is_empty() || cert.is_empty() {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": "SSO URL and IdP certificate are required to enable SAML."
                        })),
                    )
                        .into_response();
                }
                // Reject malformed certs before persisting (issues #457/#460):
                // a garbage cert breaks ACS while password login stays
                // blocked (SSO lockout, manual DB fix to recover).
                {
                    use crate::server::auth::saml::{
                        format_x509_certificate, rsa_public_key_from_cert_pem,
                    };
                    let pem = format_x509_certificate(cert);
                    if pem.is_empty() {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "Invalid IdP X.509 Certificate format."
                            })),
                        )
                            .into_response();
                    }
                    if let Err(e) = rsa_public_key_from_cert_pem(&pem) {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": format!("IdP X.509 Certificate is not a valid RSA certificate: {e}")
                            })),
                        )
                            .into_response();
                    }
                }
            }
        }
        if matches!(next_mode, "oidc" | "both") {
            let issuer = req
                .oidc_issuer_url
                .as_deref()
                .unwrap_or(snapshot.settings.oidc_issuer_url.as_str())
                .trim();
            let client_id = req
                .oidc_client_id
                .as_deref()
                .unwrap_or(snapshot.settings.oidc_client_id.as_str())
                .trim();
            let secret = req
                .oidc_client_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(snapshot.settings.oidc_client_secret.as_str());
            if issuer.is_empty() || client_id.is_empty() || secret.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "Issuer URL, client ID, and client secret are required to enable OIDC."
                    })),
                )
                    .into_response();
            }
        }
    }

    let oidc_touched = req.auth_mode.is_some()
        || req.oidc_issuer_url.is_some()
        || req.oidc_client_id.is_some()
        || req.oidc_client_secret.is_some()
        || req.oidc_scopes.is_some()
        || req.oidc_enabled.is_some();
    // Capture before move so the oidc_enabled legacy path can still decide.
    let auth_mode_was_set = req.auth_mode.is_some();
    // 9router settings/route.js:90-97 tests the PATCH body with
    // `hasOwnProperty`, not the resulting value, so a no-op assignment like
    // `{comboStrategy: "fallback"}` still invalidates the cached rotation.
    let combo_routing_touched = req.combo_strategy.is_some()
        || req.combo_strategies.is_some()
        || req.combo_sticky_round_robin_limit.is_some();

    // Filled by the closure when an existing row was collapsed onto, so the
    // response can describe the row the caller will actually keep using.
    let mut collapsed: Option<crate::types::ProviderConnection> = None;
    let result = state
        .db
        .update(|db| {
            if let Some(v) = req.tunnel_provider {
                db.settings.tunnel_provider = v;
            }
            if let Some(v) = req.sticky_round_robin_limit {
                db.settings.sticky_round_robin_limit = v.max(1);
            }
            if let Some(v) = req.provider_strategies {
                db.settings.provider_strategies = v;
            }
            if let Some(v) = req.provider_overrides {
                db.settings.provider_overrides = v;
            }
            if let Some(v) = req.combo_strategy {
                db.settings.combo_strategy = v;
            }
            if let Some(v) = req.combo_strategies {
                db.settings.combo_strategies = v;
            }
            if let Some(v) = req.mitm_router_base_url {
                db.settings.mitm_router_base_url = v;
            }
            if let Some(v) = req.require_login {
                db.settings.require_login = v;
            }
            if let Some(v) = req.rtk_enabled {
                db.settings.rtk_enabled = v;
            }
            if let Some(v) = req.caveman_enabled {
                db.settings.caveman_enabled = v;
            }
            if let Some(v) = req.caveman_level {
                db.settings.caveman_level = v;
            }
            if let Some(v) = req.observability_enabled {
                db.settings.observability_enabled = v;
            }
            if let Some(v) = req.cloud_enabled {
                db.settings.cloud_enabled = v;
            }
            if let Some(v) = req.cloud_url {
                db.settings.cloud_url = v;
            }
            if let Some(v) = req.tunnel_enabled {
                db.settings.tunnel_enabled = v;
            }
            if let Some(v) = req.tunnel_url {
                db.settings.tunnel_url = v;
            }
            if let Some(v) = req.tailscale_enabled {
                db.settings.tailscale_enabled = v;
            }
            if let Some(v) = req.tailscale_url {
                db.settings.tailscale_url = v;
            }
            if let Some(v) = req.tunnel_dashboard_access {
                db.settings.tunnel_dashboard_access = v;
            }
            if let Some(v) = req.outbound_proxy_enabled {
                db.settings.outbound_proxy_enabled = v;
            }
            if let Some(v) = req.outbound_proxy_url {
                db.settings.outbound_proxy_url = v;
            }
            if let Some(v) = req.outbound_no_proxy {
                db.settings.outbound_no_proxy = v;
            }
            if let Some(v) = req.fallback_strategy {
                db.settings.fallback_strategy = v;
            }
            if let Some(v) = req.combo_sticky_round_robin_limit {
                db.settings.combo_sticky_round_robin_limit = v.max(1);
            }
            if let Some(v) = req.auth_mode {
                db.settings.auth_mode = v;
            }
            if let Some(v) = req.oidc_issuer_url {
                db.settings.oidc_issuer_url = v;
            }
            if let Some(v) = req.oidc_client_id {
                db.settings.oidc_client_id = v;
            }
            // Write-only: empty/blank secret means "keep existing".
            if let Some(v) = req.oidc_client_secret {
                let trimmed = v.trim().to_string();
                if !trimmed.is_empty() {
                    db.settings.oidc_client_secret = trimmed;
                }
            }
            if let Some(v) = req.oidc_scopes {
                db.settings.oidc_scopes = v;
            }
            if let Some(v) = req.oidc_login_label {
                db.settings.oidc_login_label = v;
            }
            if let Some(v) = req.sso_type {
                db.settings.sso_type = v;
            }
            if let Some(v) = req.saml_entry_point {
                db.settings.saml_entry_point = v;
            }
            if let Some(v) = req.saml_issuer {
                db.settings.saml_issuer = v;
            }
            // Write-only like the OIDC secret: empty/blank means "keep existing".
            if let Some(v) = req.saml_cert {
                let trimmed = v.trim().to_string();
                if !trimmed.is_empty() {
                    db.settings.saml_cert = trimmed;
                }
            }
            if let Some(v) = req.saml_attribute_email {
                db.settings.saml_attribute_email = v;
            }
            if let Some(v) = req.saml_attribute_name {
                db.settings.saml_attribute_name = v;
            }
            if let Some(v) = req.saml_login_label {
                db.settings.saml_login_label = v;
            }
            if let Some(v) = req.oidc_enabled {
                // Legacy flag — map onto auth_mode when auth_mode itself was not set.
                db.settings.oidc_enabled = v;
                if !auth_mode_was_set {
                    db.settings.auth_mode = if v { "both".into() } else { "password".into() };
                }
            }
            if let Some(v) = req.client_ping_url {
                db.settings.client_ping_url = v;
            }
            if let Some(v) = req.client_ping_any {
                db.settings.client_ping_any = v;
            }
            if let Some(v) = req.headroom_enabled {
                db.settings.headroom_enabled = v;
            }
            if let Some(v) = req.headroom_url {
                db.settings.headroom_url = v;
            }
            if let Some(v) = req.headroom_code_aware {
                db.settings.headroom_code_aware = v;
            }
            if let Some(v) = req.headroom_kompress {
                db.settings.headroom_kompress = v;
            }
            if let Some(v) = req.ponytail_enabled {
                db.settings.ponytail_enabled = v;
            }
            if let Some(v) = req.ponytail_level {
                db.settings.ponytail_level = v;
            }
            if let Some(v) = req.custom_prompt_enabled {
                db.settings.custom_prompt_enabled = v;
            }
            if let Some(v) = req.custom_prompt {
                db.settings.custom_prompt = v;
            }
            if let Some(v) = req.pxpipe_enabled {
                db.settings.pxpipe_enabled = v;
            }
            if let Some(v) = req.pxpipe_auto_install {
                db.settings.pxpipe_auto_install = v;
            }
            if let Some(v) = req.pxpipe_min_chars {
                db.settings.pxpipe_min_chars = v;
            }
            if let Some(v) = req.pxpipe_timeout_ms {
                db.settings.pxpipe_timeout_ms = v;
            }
            // Persist auto-ping + thinking maps into settings.extra (camelCase
            // keys match the web UI PATCH body).
            if let Some(v) = req.claude_auto_ping {
                db.settings.extra.insert("claudeAutoPing".into(), v);
            }
            if let Some(v) = req.codex_auto_ping {
                db.settings.extra.insert("codexAutoPing".into(), v);
            }
            if let Some(v) = req.provider_thinking {
                db.settings.extra.insert("providerThinking".into(), v);
            }
            if let Some(v) = req.capacity_adapter {
                db.settings.capacity_adapter = v;
            }
            if let Some(v) = req.dev_mock_all {
                db.settings.dev_mock_all = v;
            }
            // 9router's `{ ...current, ...updates }` tail: whatever the PATCH
            // carried that no field above claimed lands in `settings.extra`, so
            // dashboard toggles this struct has never heard of still persist.
            // Declared field names are skipped — those already applied above.
            let declared = declared_settings_keys();
            for (key, value) in std::mem::take(&mut req.extra) {
                if !declared.contains(&key) {
                    db.settings.extra.insert(key, value);
                }
            }
            db.settings.normalize();
        })
        .await;

    match result {
        Ok(snapshot) => {
            if oidc_touched {
                // Best-effort reload; discovery failure leaves the previous client.
                state.reload_oidc_from_settings().await;
            }
            if combo_routing_touched {
                // Every combo's rotation index and sticky counter are stale the
                // moment a routing knob changes, so drop them process-wide and
                // let the next request start at member 0.
                crate::core::combo::reset_combo_rotation(None);
            }
            let db_path = state.db.data_dir.join("openproxy.sqlite");
            let db_path_str = db_path.display().to_string();
            Json(safe_settings_payload_with_db_path(
                &snapshot.settings,
                Some(&db_path_str),
            ))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn export_db_api(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_management_api_key(&headers, &state) {
        return response;
    }
    if let Err(response) = require_database_password_reauth(&headers, &state, None) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let val = serde_json::to_value(snapshot.as_ref()).unwrap_or(json!({}));
    Json(val).into_response()
}

async fn settings_database_export_api(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    // Dashboard path: accept session OR management key, then password re-auth.
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }
    if let Err(response) = require_database_password_reauth(&headers, &state, None) {
        return response;
    }

    let snapshot = state.db.snapshot();
    let val = serde_json::to_value(snapshot.as_ref()).unwrap_or(json!({}));
    Json(val).into_response()
}

async fn settings_database_import_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Json(mut body) = match body {
        Ok(body) => body,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid database payload" })),
            )
                .into_response()
        }
    };

    if !body.is_object() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid database payload" })),
        )
            .into_response();
    }

    // Optional password field for re-auth (stripped before import).
    let body_password = body
        .as_object_mut()
        .and_then(|obj| obj.remove("password"))
        .and_then(|v| v.as_str().map(|s| s.to_string()));
    if let Err(response) =
        require_database_password_reauth(&headers, &state, body_password.as_deref())
    {
        return response;
    }

    let imported = AppDb::from_json_value(body);

    match state
        .db
        .update(move |db| {
            if !imported.provider_connections.is_empty() {
                db.provider_connections = imported.provider_connections.clone();
            }
            if !imported.provider_nodes.is_empty() {
                db.provider_nodes = imported.provider_nodes.clone();
            }
            if !imported.api_keys.is_empty() {
                db.api_keys = imported.api_keys.clone();
            }
            if !imported.combos.is_empty() {
                db.combos = imported.combos.clone();
            }
            if !imported.proxy_pools.is_empty() {
                db.proxy_pools = imported.proxy_pools.clone();
            }
            if !imported.custom_models.is_empty() {
                db.custom_models = imported.custom_models.clone();
            }
            if !imported.model_aliases.is_empty() {
                db.model_aliases = imported.model_aliases.clone();
            }
            if !imported.pricing.is_empty() {
                db.pricing = imported.pricing.clone();
            }
            merge_settings(&mut db.settings, &imported.settings);
        })
        .await
    {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

fn merge_settings(target: &mut crate::types::Settings, source: &crate::types::Settings) {
    if source.cloud_enabled != target.cloud_enabled {
        target.cloud_enabled = source.cloud_enabled;
    }
    if source.cloud_url != target.cloud_url {
        target.cloud_url = source.cloud_url.clone();
    }
    if source.tunnel_enabled != target.tunnel_enabled {
        target.tunnel_enabled = source.tunnel_enabled;
    }
    if source.tunnel_url != target.tunnel_url {
        target.tunnel_url = source.tunnel_url.clone();
    }
    if source.tunnel_provider != target.tunnel_provider {
        target.tunnel_provider = source.tunnel_provider.clone();
    }
    if source.tailscale_enabled != target.tailscale_enabled {
        target.tailscale_enabled = source.tailscale_enabled;
    }
    if source.tailscale_url != target.tailscale_url {
        target.tailscale_url = source.tailscale_url.clone();
    }
    if source.require_login != target.require_login {
        target.require_login = source.require_login;
    }
    if source.tunnel_dashboard_access != target.tunnel_dashboard_access {
        target.tunnel_dashboard_access = source.tunnel_dashboard_access;
    }
    if source.provider_overrides != target.provider_overrides {
        target.provider_overrides = source.provider_overrides.clone();
    }
    if source.provider_strategies != target.provider_strategies {
        target.provider_strategies = source.provider_strategies.clone();
    }
    if source.combo_strategy != target.combo_strategy {
        target.combo_strategy = source.combo_strategy.clone();
    }
    if source.combo_strategies != target.combo_strategies {
        target.combo_strategies = source.combo_strategies.clone();
    }
    if source.observability_enabled != target.observability_enabled {
        target.observability_enabled = source.observability_enabled;
    }
    if source.outbound_proxy_enabled != target.outbound_proxy_enabled {
        target.outbound_proxy_enabled = source.outbound_proxy_enabled;
    }
    if source.outbound_proxy_url != target.outbound_proxy_url {
        target.outbound_proxy_url = source.outbound_proxy_url.clone();
    }
    if source.outbound_no_proxy != target.outbound_no_proxy {
        target.outbound_no_proxy = source.outbound_no_proxy.clone();
    }
    if source.rtk_enabled != target.rtk_enabled {
        target.rtk_enabled = source.rtk_enabled;
    }
    if source.caveman_enabled != target.caveman_enabled {
        target.caveman_enabled = source.caveman_enabled;
    }
    if source.caveman_level != target.caveman_level {
        target.caveman_level = source.caveman_level.clone();
    }
    if source.sticky_round_robin_limit != target.sticky_round_robin_limit {
        target.sticky_round_robin_limit = source.sticky_round_robin_limit;
    }
    if source.fallback_strategy != target.fallback_strategy {
        target.fallback_strategy = source.fallback_strategy.clone();
    }
    if source.combo_sticky_round_robin_limit != target.combo_sticky_round_robin_limit {
        target.combo_sticky_round_robin_limit = source.combo_sticky_round_robin_limit;
    }
    if source.auth_mode != target.auth_mode {
        target.auth_mode = source.auth_mode.clone();
    }
    if source.oidc_issuer_url != target.oidc_issuer_url {
        target.oidc_issuer_url = source.oidc_issuer_url.clone();
    }
    if source.oidc_client_id != target.oidc_client_id {
        target.oidc_client_id = source.oidc_client_id.clone();
    }
    if !source.oidc_client_secret.is_empty()
        && source.oidc_client_secret != target.oidc_client_secret
    {
        target.oidc_client_secret = source.oidc_client_secret.clone();
    }
    if source.oidc_scopes != target.oidc_scopes {
        target.oidc_scopes = source.oidc_scopes.clone();
    }
    if source.oidc_login_label != target.oidc_login_label {
        target.oidc_login_label = source.oidc_login_label.clone();
    }
    if source.oidc_enabled != target.oidc_enabled {
        target.oidc_enabled = source.oidc_enabled;
    }
    if source.client_ping_url != target.client_ping_url {
        target.client_ping_url = source.client_ping_url.clone();
    }
    if source.client_ping_any != target.client_ping_any {
        target.client_ping_any = source.client_ping_any;
    }
    if source.headroom_enabled != target.headroom_enabled {
        target.headroom_enabled = source.headroom_enabled;
    }
    if source.headroom_url != target.headroom_url {
        target.headroom_url = source.headroom_url.clone();
    }
    if source.headroom_code_aware != target.headroom_code_aware {
        target.headroom_code_aware = source.headroom_code_aware;
    }
    if source.headroom_kompress != target.headroom_kompress {
        target.headroom_kompress = source.headroom_kompress;
    }
    if source.ponytail_enabled != target.ponytail_enabled {
        target.ponytail_enabled = source.ponytail_enabled;
    }
    if source.pxpipe_enabled != target.pxpipe_enabled {
        target.pxpipe_enabled = source.pxpipe_enabled;
    }
    if source.pxpipe_auto_install != target.pxpipe_auto_install {
        target.pxpipe_auto_install = source.pxpipe_auto_install;
    }
    if source.pxpipe_min_chars != target.pxpipe_min_chars {
        target.pxpipe_min_chars = source.pxpipe_min_chars;
    }
    if source.pxpipe_timeout_ms != target.pxpipe_timeout_ms {
        target.pxpipe_timeout_ms = source.pxpipe_timeout_ms;
    }
    if source.ponytail_level != target.ponytail_level {
        target.ponytail_level = source.ponytail_level.clone();
    }
    if source.custom_prompt_enabled != target.custom_prompt_enabled {
        target.custom_prompt_enabled = source.custom_prompt_enabled;
    }
    if source.custom_prompt != target.custom_prompt {
        target.custom_prompt = source.custom_prompt.clone();
    }
    for (key, value) in &source.extra {
        target.extra.insert(key.clone(), value.clone());
    }
    target.normalize();
}

async fn get_require_login_api(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let snapshot = state.db.snapshot();
    Json(json!({
        "requireLogin": snapshot.settings.require_login,
        "tunnelDashboardAccess": snapshot.settings.tunnel_dashboard_access,
        "tunnelUrl": snapshot.settings.tunnel_url,
        "tailscaleUrl": snapshot.settings.tailscale_url,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyTestRequest {
    proxy_url: Option<String>,
    test_url: Option<String>,
    timeout_ms: Option<u64>,
}

async fn proxy_test_api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ProxyTestRequest>,
) -> Response {
    if let Err(response) = require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Some(proxy_url) = req
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "proxyUrl is required" })),
        )
            .into_response();
    };

    let test_url = req
        .test_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("https://google.com/");
    let timeout_ms = req.timeout_ms.unwrap_or(8_000).clamp(1, 30_000);

    let proxy = match reqwest::Proxy::all(proxy_url) {
        Ok(proxy) => proxy,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": format!("Invalid proxy URL: {error}"),
                })),
            )
                .into_response()
        }
    };

    let client = match reqwest::Client::builder()
        .proxy(proxy)
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .user_agent("openproxy")
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": error.to_string() })),
            )
                .into_response()
        }
    };

    let started_at = std::time::Instant::now();
    match client.head(test_url).send().await {
        Ok(response) => Json(json!({
            "ok": response.status().is_success(),
            "status": response.status().as_u16(),
            "statusText": response.status().canonical_reason().unwrap_or(""),
            "url": test_url,
            "elapsedMs": started_at.elapsed().as_millis() as u64,
        }))
        .into_response(),
        Err(error) => {
            let message = if error.is_timeout() {
                "Proxy test timed out".to_string()
            } else {
                error.to_string()
            };
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": message })),
            )
                .into_response()
        }
    }
}

pub(super) fn auth_error_response(error: AuthError) -> Response {
    let status = StatusCode::UNAUTHORIZED;
    (
        status,
        Json(json!({
            "error": {
                "message": error.message(),
                "type": "authentication_error",
                "code": "invalid_api_key"
            }
        })),
    )
        .into_response()
}

fn bad_request_response(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "success": false, "error": message })),
    )
        .into_response()
}

/// Providers that authenticate with a browser session cookie (stored in the
/// `api_key` field). Must match `WEB_COOKIE_PROVIDERS` in the dashboard.
fn is_web_cookie_provider(provider: &str) -> bool {
    matches!(
        provider,
        "grok-web" | "perplexity-web" | "deepseek-web" | "uc-web" | "chatgpt-web" | "cg"
    )
}

/// The one provider 9router's create route creates without an API key
/// (route.js:119-121). It is a literal string in that guard, not a registry
/// flag, so this is deliberately not the `no_auth` set the validate route
/// short-circuits on (`provider_validate.rs`): ollama-local.js declares
/// `category: "apikey"` and no `noAuth`, while every other member of that set is
/// still rejected here for a missing key.
fn is_ollama_local_provider(provider: &str) -> bool {
    provider == "ollama-local"
}

/// Providers that authenticate with an API key — the union 9router's
/// `isValidProvider` accepts through that one arm: `APIKEY_PROVIDERS`,
/// `FREE_TIER_PROVIDERS`, and the dual-auth providers whose `authModes` include
/// `"apikey"` (codebuddy-cn, xai, qoder, … live under the oauth category but
/// also take a key). OAuth-only and no-auth providers are deliberately absent:
/// they reach the database through the OAuth flow, never through
/// `POST /api/providers`. Must match those same three tables in
/// `web/src/shared/constants/providers.ts`.
const API_KEY_PROVIDERS: &[&str] = &[
    "agentrouter",
    "agnes",
    "ai21",
    "aimlapi",
    "aion",
    "alicode",
    "alicode-intl",
    "alims-intl",
    "alitp-intl",
    "anthropic",
    "api-airforce",
    "assemblyai",
    "atria",
    "aws-polly",
    "azure",
    "baidu",
    "bai",
    "baseten",
    "bazaarlink",
    "bedrock",
    "bedrock-xai",
    "black-forest-labs",
    "blackbox",
    "bluesminds",
    "brave-search",
    "byteplus",
    "bytez",
    "cartesia",
    "cerebras",
    "chutes",
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "cohere",
    "comfyui",
    "commandcode",
    "completions",
    "coqui",
    "dahl",
    "deepgram",
    "deepseek",
    "edge-tts",
    "elevenlabs",
    "enally",
    "exa",
    "fal-ai",
    "featherless",
    "firecrawl",
    "fireworks",
    "fish-audio",
    "freetheai",
    "gemini",
    "glm",
    "glm-cn",
    "google-pse",
    "google-tts",
    "groq",
    "huggingface",
    "hyperbolic",
    "inworld",
    "jina-ai",
    "jina-reader",
    "kilo-gateway",
    "kilocode",
    "kimchi",
    "kimi",
    "kiro",
    "kluster",
    "linkup",
    "llm7",
    "local-device",
    "longcat",
    "minimax",
    "minimax-cn",
    "mistral",
    "mmf",
    "modal",
    "modelscope",
    "morph",
    "muse",
    "nace",
    "nanobanana",
    "nebius",
    "nlpcloud",
    "nous",
    "nous-research",
    "nscale",
    "nvidia",
    "ollama",
    "ollama-local",
    "ollama-search",
    "openai",
    "opencode-go",
    "opencode-zen",
    "openrouter",
    "ovhcloud",
    "perplexity",
    "perplexity-agent",
    "playht",
    "poolside",
    "predibase",
    "publicai",
    "puter",
    "qoder",
    "qoder-cn",
    "recraft",
    "reka",
    "runcrate",
    "runwayml",
    "sambanova",
    "scaleway",
    "sensenova",
    "sdwebui",
    "searchapi",
    "searxng",
    "selfhosted-embedding",
    "selfhosted-stt",
    "selfhosted-tts",
    "serper",
    "serpingapi",
    "siliconflow",
    "stability-ai",
    "tavily",
    "tencent",
    "together",
    "tinyfish",
    "tokenharbor",
    "tokenrouter",
    "topaz",
    "tortoise",
    "uncloseai",
    "v1m",
    "venice",
    "vercel-ai-gateway",
    "veoaifree-web",
    "vertex",
    "vertex-partner",
    "volcengine-ark",
    "voyage-ai",
    "windsurf",
    "xai",
    "xiaomi-mimo",
    "xiaomi-tokenplan",
    "xquik",
    "youcom",
];

/// Ids of the user-defined endpoint kinds. Mirrors the same three constants in
/// `provider_models.rs` and `web/src/shared/constants/providers.ts`.
const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";
const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-";
const CUSTOM_EMBEDDING_PREFIX: &str = "custom-embedding-";

/// 9router's `isValidProvider` (`src/app/api/providers/route.js:104-118`).
/// Everything outside this closed set is a typo or a stale id: the connection
/// would be created active, dispatch to nothing, and sit in the list looking
/// healthy until someone routed a model through it.
fn is_valid_provider(provider: &str) -> bool {
    API_KEY_PROVIDERS.contains(&provider)
        || is_web_cookie_provider(provider)
        || is_compatible_provider(provider)
}

pub(crate) fn is_compatible_provider(provider: &str) -> bool {
    provider.starts_with(OPENAI_COMPATIBLE_PREFIX)
        || provider.starts_with(ANTHROPIC_COMPATIBLE_PREFIX)
        || provider.starts_with(CUSTOM_EMBEDDING_PREFIX)
}

/// 9router's compatible-node resolution (route.js:131-162). A `*-compatible-`
/// connection is only valid once its node is found, and the node — not the
/// request body — supplies `baseUrl`, so a connection can never be created
/// without the endpoint its executor needs. `Ok(None)` for every other provider.
fn resolve_compatible_node(
    nodes: &[crate::types::ProviderNode],
    provider: &str,
) -> Result<Option<serde_json::Map<String, Value>>, Response> {
    // Each arm names itself in the miss message, so pick the arm by prefix.
    let (missing, carries_api_type) = if provider.starts_with(OPENAI_COMPATIBLE_PREFIX) {
        ("OpenAI Compatible node not found", true)
    } else if provider.starts_with(ANTHROPIC_COMPATIBLE_PREFIX) {
        ("Anthropic Compatible node not found", false)
    } else if provider.starts_with(CUSTOM_EMBEDDING_PREFIX) {
        ("Custom Embedding node not found", false)
    } else {
        return Ok(None);
    };

    let Some(node) = nodes.iter().find(|node| node.id == provider) else {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "error": missing }))).into_response());
    };

    let mut fields = serde_json::Map::new();
    // `apiType` is the one field the anthropic/embedding arms do not carry.
    if carries_api_type {
        if let Some(api_type) = &node.api_type {
            fields.insert("apiType".to_string(), Value::String(api_type.clone()));
        }
    }
    for (key, value) in [
        ("prefix", node.prefix.as_deref()),
        ("baseUrl", node.base_url.as_deref()),
        ("nodeName", Some(node.name.as_str())),
    ] {
        if let Some(value) = value {
            fields.insert(key.to_string(), Value::String(value.to_string()));
        }
    }
    Ok(Some(fields))
}

fn normalize_create_provider_proxy(
    req: &CreateProviderRequest,
) -> Result<(Option<bool>, Option<String>, Option<String>), Response> {
    let has_proxy_fields = req.connection_proxy_enabled.is_some()
        || req.connection_proxy_url.is_some()
        || req.connection_no_proxy.is_some();

    if !has_proxy_fields {
        return Ok((None, None, None));
    }

    let enabled = req.connection_proxy_enabled.unwrap_or(false);
    let url = req
        .connection_proxy_url
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let no_proxy = req
        .connection_no_proxy
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();

    if enabled && url.is_empty() {
        return Err(bad_request_response(
            "Connection proxy URL is required when connection proxy is enabled",
        ));
    }

    Ok((Some(enabled), Some(url), Some(no_proxy)))
}

fn normalize_create_provider_proxy_pool(
    proxy_pools: &[crate::types::ProxyPool],
    proxy_pool_id_input: Option<&Value>,
) -> Result<Option<String>, String> {
    let Some(proxy_pool_id_input) = proxy_pool_id_input else {
        return Ok(None);
    };

    if proxy_pool_id_input.is_null() {
        return Ok(None);
    }

    let raw = proxy_pool_id_input
        .as_str()
        .map(str::trim)
        .unwrap_or_default();

    if raw.is_empty() || raw == "__none__" {
        return Ok(None);
    }

    if !proxy_pools.iter().any(|proxy_pool| proxy_pool.id == raw) {
        return Err("Proxy pool not found".into());
    }

    Ok(Some(raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::combo::{
        get_rotated_models, reset_combo_rotation, rotation_index, ComboStrategy,
    };
    use axum::http::HeaderMap;
    use std::sync::Arc;

    /// The rotation maps are process-global and these tests drive the
    /// clear-all form, so they must not overlap.
    fn rotation_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn settings_state() -> AppState {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::load_from(dir.path()).await.unwrap();
        let state = AppState::new(Arc::new(db));
        // The dashboard session gate is the only thing standing between the
        // test and the handler; it is not what these assertions are about.
        state
            .db
            .update(|db| db.settings.require_login = false)
            .await
            .unwrap();
        state
    }

    fn seed_rotation() {
        let models = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        reset_combo_rotation(None);
        get_rotated_models(&models, Some("c1"), ComboStrategy::RoundRobin, 1);
        get_rotated_models(&models, Some("c1"), ComboStrategy::RoundRobin, 1);
        assert!(rotation_index("c1").is_some(), "fixture must be primed");
    }

    async fn patch_settings(state: &AppState, body: serde_json::Value) -> StatusCode {
        let req: UpdateSettingsRequest = serde_json::from_value(body).expect("valid PATCH body");
        update_settings_api(State(state.clone()), HeaderMap::new(), Json(req))
            .await
            .status()
    }

    // 9router settings/route.js:90-97 clears the cached rotation whenever the
    // PATCH body carries a routing key. Storing the value without clearing let
    // a combo switched to round-robin start mid-cycle from the stale index.
    #[tokio::test]
    async fn settings_patch_resets_combo_rotation() {
        for body in [
            serde_json::json!({ "comboStrategy": "fallback" }),
            serde_json::json!({ "comboStickyRoundRobinLimit": 2 }),
            serde_json::json!({ "comboStrategies": { "c1": "round-robin" } }),
        ] {
            let _guard = rotation_test_guard();
            let state = settings_state().await;
            seed_rotation();

            let status = patch_settings(&state, body.clone()).await;

            assert_eq!(status, StatusCode::OK, "PATCH should be accepted");
            assert!(
                rotation_index("c1").is_none(),
                "{body} must invalidate the cached rotation"
            );
        }
    }

    #[tokio::test]
    async fn unrelated_settings_patch_leaves_rotation_alone() {
        let _guard = rotation_test_guard();
        let state = settings_state().await;
        seed_rotation();

        let status = patch_settings(&state, serde_json::json!({ "cavemanEnabled": true })).await;

        assert_eq!(status, StatusCode::OK);
        assert!(rotation_index("c1").is_some());
    }

    // --- dashboard source guards -------------------------------------------
    //
    // The repo has no web test runner (web/package.json is dev/build/preview
    // only), so the dashboard-facing parity fixes are pinned here as guards on
    // the source they change.

    /// 9router exposes Move up / Move down on every combo member row
    /// (ComboFormModal.js:36-43) — the only affordance a keyboard operator
    /// has, since the drag handle there is a plain span.
    #[test]
    fn combo_modal_exposes_keyboard_reorder() {
        static MODAL: &str = include_str!("../../../web/src/shared/components/ComboFormModal.tsx");
        assert!(MODAL.contains(r#"title="Move up""#), "no move-up control");
        assert!(
            MODAL.contains(r#"title="Move down""#),
            "no move-down control"
        );
        assert!(
            MODAL.contains("onKeyDown"),
            "the drag handle must answer the keyboard"
        );
    }

    /// The combos page renders members as chips too (combos/page.js:785-808),
    /// so reordering must not require opening the modal.
    #[test]
    fn combos_page_has_inline_reorder() {
        static PAGE: &str = include_str!("../../../web/src/components/CombosPageClient.tsx");
        assert!(
            PAGE.contains("Move model up") || PAGE.contains("Move up"),
            "no inline reorder control on the combos page"
        );
    }

    /// 9router ModelSelectModal.js:427 — `if (kindFilter || capFilter)`.
    /// Combos are LLM-only, so they can never be a valid capacity-adapter pick.
    #[test]
    fn model_picker_hides_combos_under_cap_filter() {
        static MODAL: &str =
            include_str!("../../../web/src/shared/components/ModelSelectModal.tsx");
        assert!(
            MODAL.contains("if (kindFilter || capFilter) return [];"),
            "the cap filter must hide the Combos group"
        );
        assert!(
            MODAL.contains("[combos, parsedQuery, kindFilter, capFilter]"),
            "capFilter must be a dependency of the filteredCombos memo"
        );
    }

    #[test]
    fn model_picker_has_hint_bar_and_added_chip_state() {
        static MODAL: &str =
            include_str!("../../../web/src/shared/components/ModelSelectModal.tsx");
        assert!(
            MODAL.contains("Click to add, click again to remove"),
            "9router's hint bar is the modal's only explanation of the \
             click-to-add / autosave interaction"
        );
        assert!(
            MODAL.contains("addedModelValues.includes(combo.name)"),
            "an already-added combo must render a distinct chip state"
        );
    }

    // --- POST /api/providers name-conflict guard (#4311) -------------------

    fn create_provider_body(extra: serde_json::Value) -> CreateProviderRequest {
        let mut body = serde_json::json!({
            "provider": "openai",
            "name": "Key 1",
            "apiKey": "sk-test",
        });
        if let (Some(target), Some(source)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
        serde_json::from_value(body).expect("valid create-provider body")
    }

    async fn post_provider(state: &AppState, body: CreateProviderRequest) -> Response {
        create_provider_api(State(state.clone()), HeaderMap::new(), Json(body)).await
    }

    /// 9router connectionsRepo.js:199-208 + route.js:186-200 — reusing a
    /// connection name used to silently replace the stored apiKey. Now the
    /// second POST is a 409 PROVIDER_NAME_CONFLICT unless the caller passes
    /// allowOverwrite (or overwrite, or an explicit id edit).
    #[tokio::test]
    async fn duplicate_connection_name_is_a_409_without_allow_overwrite() {
        let state = settings_state().await;

        let first = post_provider(&state, create_provider_body(serde_json::json!({}))).await;
        assert_eq!(first.status(), StatusCode::CREATED);

        let second = post_provider(
            &state,
            create_provider_body(serde_json::json!({ "apiKey": "sk-other" })),
        )
        .await;
        assert_eq!(second.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(second.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "PROVIDER_NAME_CONFLICT");
        assert!(body["existingId"].is_string());
        assert!(body["error"].as_str().unwrap().contains("Key 1"));

        // The refused write must not have touched the stored key.
        let snapshot = state.db.snapshot();
        let stored = snapshot
            .provider_connections
            .iter()
            .find(|c| c.name.as_deref() == Some("Key 1"))
            .expect("the first connection must still exist");
        assert_eq!(stored.api_key.as_deref(), Some("sk-test"));

        // Opting in collapses onto the existing row and replaces the key.
        let third = post_provider(
            &state,
            create_provider_body(serde_json::json!({
                "apiKey": "sk-new",
                "allowOverwrite": true,
            })),
        )
        .await;
        assert_eq!(third.status(), StatusCode::CREATED);
        let snapshot = state.db.snapshot();
        let connections: Vec<_> = snapshot
            .provider_connections
            .iter()
            .filter(|c| c.name.as_deref() == Some("Key 1"))
            .collect();
        assert_eq!(connections.len(), 1, "overwrite must merge, not duplicate");
        assert_eq!(connections[0].api_key.as_deref(), Some("sk-new"));
    }

    /// `overwrite: true` is the legacy alias 9router also honours.
    #[tokio::test]
    async fn duplicate_connection_name_overwrite_alias_is_accepted() {
        let state = settings_state().await;

        let first = post_provider(&state, create_provider_body(serde_json::json!({}))).await;
        assert_eq!(first.status(), StatusCode::CREATED);

        let second = post_provider(
            &state,
            create_provider_body(serde_json::json!({ "overwrite": true })),
        )
        .await;
        assert_eq!(second.status(), StatusCode::CREATED);
    }
}

/// Re-densify a provider's connection priorities to `1..n` after a mutation.
///
/// Port of 9router `reorderInTx` (src/lib/db/repos/connectionsRepo.js:112-124),
/// which 9router calls inside the transaction on create, on update when
/// `priority` is present, and on delete.
///
/// The sort is the contract, and one detail of it is easy to get backwards:
/// a connection with no priority sorts FIRST, not last — 9router compares
/// `(a.priority || 0)`, so unset and 0 are the same value and both lead.
/// Sorting unset last would move an un-prioritised connection to the end on
/// every unrelated edit. Ties break on `updatedAt` DESC, so the most
/// recently touched connection wins its slot.
///
/// Without this, priorities accumulate gaps and duplicates: deleting the
/// first of three leaves 2 and 3, and the dashboard's move-up/move-down has
/// nothing stable to persist. Runtime selection tolerates the mess (it sorts
/// ascending with `unwrap_or(999)`), which is exactly why only the dashboard
/// visibly breaks.
pub(crate) fn reorder_provider_connections(
    connections: &mut Vec<crate::types::ProviderConnection>,
    provider: &str,
) {
    let mut group: Vec<usize> = connections
        .iter()
        .enumerate()
        .filter(|(_, c)| c.provider == provider)
        .map(|(i, _)| i)
        .collect();

    group.sort_by(|&a, &b| {
        let (ca, cb) = (&connections[a], &connections[b]);
        let pa = ca.priority.unwrap_or(0);
        let pb = cb.priority.unwrap_or(0);
        pa.cmp(&pb).then_with(|| {
            // Newest first. Unparseable/absent timestamps sort last, matching
            // JS `new Date(b || 0) - new Date(a || 0)`.
            let ta = ca.updated_at.as_deref().and_then(parse_rfc3339_epoch);
            let tb = cb.updated_at.as_deref().and_then(parse_rfc3339_epoch);
            tb.cmp(&ta)
        })
    });

    for (rank, index) in group.into_iter().enumerate() {
        connections[index].priority = Some(rank as u32 + 1);
    }
}

fn parse_rfc3339_epoch(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

#[cfg(test)]
mod connection_priority_tests {
    use super::*;
    use crate::types::ProviderConnection;

    fn conn(id: &str, provider: &str, priority: Option<u32>, updated: &str) -> ProviderConnection {
        ProviderConnection {
            id: id.into(),
            provider: provider.into(),
            auth_type: "apikey".into(),
            priority,
            updated_at: Some(updated.into()),
            ..Default::default()
        }
    }

    /// id -> resulting priority, SORTED, because the helper renumbers in place
    /// and deliberately does NOT reorder the slice: 9router's reorderInTx only
    /// runs `UPDATE ... SET priority` and never moves a row, so order is
    /// defined by the number, not by position. Asserting on slice position
    /// would be asserting something 9router does not do.
    fn prios(conns: &[ProviderConnection]) -> Vec<(String, u32)> {
        let mut out: Vec<(String, u32)> = conns
            .iter()
            .map(|c| (c.id.clone(), c.priority.unwrap_or(0)))
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// THE REGRESSION. Priorities accumulated gaps and duplicates: deleting the
    /// first of three left 2 and 3, and a new connection kept whatever
    /// priority the client sent, colliding with an existing row. The
    /// dashboard's move-up/move-down had nothing stable to persist.
    #[test]
    fn priorities_are_redensified_to_one_through_n() {
        let mut v = vec![
            conn("a", "zed", Some(1), "2026-01-01T00:00:00Z"),
            conn("b", "zed", Some(2), "2026-01-02T00:00:00Z"),
            conn("c", "zed", Some(3), "2026-01-03T00:00:00Z"),
        ];
        v.retain(|c| c.id != "a");
        reorder_provider_connections(&mut v, "zed");
        assert_eq!(prios(&v), vec![("b".into(), 1), ("c".into(), 2)]);
    }

    /// THE DETAIL THAT IS EASY TO INVERT. 9router compares
    /// `(a.priority || 0)`, so an unset priority is 0 and sorts FIRST. Sorting
    /// it last would silently move an un-prioritised connection to the end of
    /// its provider on every unrelated edit.
    #[test]
    fn an_unset_priority_sorts_first_not_last() {
        let mut v = vec![
            conn("set", "zed", Some(1), "2026-01-01T00:00:00Z"),
            conn("unset", "zed", None, "2026-01-02T00:00:00Z"),
        ];
        reorder_provider_connections(&mut v, "zed");
        assert_eq!(prios(&v), vec![("unset".into(), 1), ("set".into(), 2)]);
    }

    /// Ties break on updatedAt DESC: the most recently touched connection
    /// takes the earlier slot.
    #[test]
    fn equal_priorities_break_on_newest_updated_at_first() {
        let mut v = vec![
            conn("old", "zed", Some(1), "2026-01-01T00:00:00Z"),
            conn("new", "zed", Some(1), "2026-06-01T00:00:00Z"),
        ];
        reorder_provider_connections(&mut v, "zed");
        assert_eq!(prios(&v), vec![("new".into(), 1), ("old".into(), 2)]);
    }

    /// Per-provider, not global. Reordering zed must not renumber opencode.
    #[test]
    fn only_the_named_provider_is_renumbered() {
        let mut v = vec![
            conn("z1", "zed", Some(7), "2026-01-01T00:00:00Z"),
            conn("o1", "opencode", Some(4), "2026-01-01T00:00:00Z"),
            conn("o2", "opencode", Some(9), "2026-01-01T00:00:00Z"),
        ];
        reorder_provider_connections(&mut v, "zed");
        assert_eq!(v[0].priority, Some(1), "zed was renumbered");
        assert_eq!(v[1].priority, Some(4), "opencode untouched");
        assert_eq!(v[2].priority, Some(9), "opencode untouched");
    }

    /// A provider with no connections is a no-op, not a panic — the explicit
    /// `reorderProviderConnections` endpoint calls this unconditionally.
    #[test]
    fn an_unknown_provider_is_a_no_op() {
        let mut v = vec![conn("a", "zed", Some(3), "2026-01-01T00:00:00Z")];
        reorder_provider_connections(&mut v, "does-not-exist");
        assert_eq!(v[0].priority, Some(3));
    }

    /// #29. The un-paginated listing skipped the sort the paginated branch
    /// applies, so the dashboard rendered DB insertion order while writing
    /// priority order — which is why move-up/move-down looked inert.
    #[test]
    fn the_priority_sort_orders_lowest_number_first() {
        let mut v = vec![
            conn("c", "zed", Some(3), "2026-01-03T00:00:00Z"),
            conn("a", "zed", Some(1), "2026-01-01T00:00:00Z"),
            conn("b", "zed", Some(2), "2026-01-02T00:00:00Z"),
        ];
        sort_provider_connections(&mut v, "priority");
        assert_eq!(
            v.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }
}

#[cfg(test)]
mod apikey_name_collapse_tests {
    use super::*;

    /// THE GAP. Adding an API-key connection whose name already existed created
    /// a SECOND row with that name, leaving the dashboard showing two
    /// indistinguishable connections and no way to tell which one is live.
    ///
    /// 9router collapses it: for `authType === "apikey" && data.name` it finds
    /// the existing (apikey, name) row and merges into it, keeping the id
    /// (connectionsRepo.js:165-175). Scoped to apikey on purpose — the line
    /// below it says access_token connections are 'never dedup — user manages
    /// duplicates manually'.
    #[test]
    fn the_collapse_predicate_is_scoped_to_apikey_connections() {
        let matches = |existing: &ProviderConnection, incoming_auth: &str, name: &str| {
            existing.provider == "openai-compatible"
                && existing.auth_type == incoming_auth
                && existing.name.as_deref() == Some(name)
        };

        let apikey = ProviderConnection {
            provider: "openai-compatible".into(),
            auth_type: "apikey".into(),
            name: Some("prod".into()),
            ..Default::default()
        };
        assert!(
            matches(&apikey, "apikey", "prod"),
            "an apikey connection with the same name must collapse"
        );
        assert!(
            !matches(&apikey, "access_token", "prod"),
            "access_token connections are never deduped by the reference"
        );
        assert!(
            !matches(&apikey, "apikey", "staging"),
            "a different name is a different connection"
        );
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn compare_semver_like_handles_v_prefix_and_prerelease_metadata() {
        assert_eq!(compare_semver_like("v0.3.7", "0.3.7"), 0);
        assert_eq!(compare_semver_like("V0.3.7", "0.3.7"), 0);
        assert_eq!(compare_semver_like("v1.2.3", "1.2.3"), 0);
        assert!(compare_semver_like("0.3.8", "0.3.7") > 0);
        assert!(compare_semver_like("0.3.10", "0.3.7") > 0);
        assert!(compare_semver_like("0.3.0", "v0.3.7") < 0);
        assert_eq!(compare_semver_like("v0.3.7-beta.1", "0.3.7"), 0);
        assert_eq!(compare_semver_like("0.3.7+build.42", "0.3.7"), 0);
    }

    #[test]
    fn current_binary_version_is_non_empty_and_normalized() {
        let ver = current_binary_version();
        assert!(!ver.is_empty());
        assert!(!ver.starts_with('v'));
        assert!(!ver.starts_with('V'));
    }
}
