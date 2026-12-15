//! Extra `/v1/*` handlers, registered in `lib.rs`
//! (`build_router_with_state_and_dir`).
//!
//! Routes:
//!
//! - `POST /v1/search` — oracle `js/9router/src/app/api/v1/search/route.js`
//!   `js/9router/src/sse/handlers/search.js` + `open-sse/handlers/search/`.
//!   All dedicated search providers (tavily, searxng, brave-search,
//!   serper, serpingapi, exa, glm, google-pse, linkup, ollama-search,
//!   searchapi, tinyfish, xquik, youcom) and chat-based search
//!   (`searchViaChat`:
//!   openai, perplexity, gemini, kimi, minimax, xai, antigravity,
//!   vercel-ai-gateway, perplexity-agent) via
//!   `openproxy_http_api::search`. Credential fallback:
//!   ollama-search reuses the `ollama` connection (oracle search.js).
//! - `POST /v1/web/fetch` — oracle `js/9router/src/app/api/v1/web/fetch/route.js`
//!   `js/9router/src/sse/handlers/fetch.js` +
//!   `open-sse/handlers/fetch/index.js`. Extraction providers
//!   (jina-reader, tavily, exa, firecrawl, ollama, tinyfish) with the
//!   oracle's `buildData` shape. Target URL passes the DNS-resolution
//!   SSRF guard (`ssrfGuard.js:assertPublicUrlResolved`); provider
//!   redirects are followed manually with revalidation
//!   (`fetchPublic`, ssrfGuard.js:190).
//! - `POST /v1/messages` — oracle `js/9router/src/app/api/v1/messages/route.js`
//!   (Claude Messages through the chat pipeline): Claude → OpenAI,
//!   `v1_post_chat`, then back. `stream:true` translates the OpenAI
//!   SSE stream to Claude Messages SSE events incrementally.
//! - `GET /v1beta/models`, `POST /v1beta/models/{*path}` — oracle
//!   `js/9router/src/app/api/v1beta/models/{route,[...path]/route}.js`:
//!   `:generateContent` / `:streamGenerateContent` (Gemini SSE, no
//!   `[DONE]`), Gemini-native TTS forwarding.
//! - `POST /v1/messages/count_tokens` — oracle
//!   `api/v1/messages/count_tokens/route.js`: local estimation.
//! - `GET /v1/audio/voices` — oracle `api/v1/audio/voices/route.js`.
//! - `POST /v1/api/chat` — oracle `api/v1/api/chat/route.js`
//!   (Ollama NDJSON over the chat pipeline).
//! - `POST /v1/responses/compact` — oracle
//!   `js/9router/src/app/api/v1/responses/compact/route.js`: the same
//!   chat pipeline with `body._compact = true`. The consumer is the
//!   oracle Codex executor (`open-sse/executors/codex.js:415-416`
//!   `transformRequest` records `_isCompact` and deletes the flag;
//!   `buildUrl` at `:243-246` then appends `/compact` to the upstream
//!   URL). The Rust port implements that switch atomically per
//!   request (`executors_codex::prepare_codex_request_from`, wired
//!   in `v1_post_chat_translated`/`v1_responses_native_attempt`);
//!   the oracle singleton's one-request lag is deliberately not
//!   replicated.
//!
//! NOT implemented: `POST /v1/audio/music` — the oracle has no route
//! file for it (`js/9router/src/app/api/v1/audio/` holds only
//! `speech/`, `transcriptions/`, `voices/`) and no registry provider
//! carries a `musicConfig`; only the UI kind table
//! (`MEDIA_PROVIDER_KINDS` in `providers.js`) names the endpoint.
//! Inventing a route for it would be inventing behavior.
//!
//! Already complete in `lib.rs` (verified, not duplicated here):
//! `POST /v1/audio/transcriptions` (`v1_audio_transcriptions_post`:
//! multipart validation + OpenAI-like proxy) and `GET /v1/videos/{id}`
//! (`v1_video_get_handler`: xAI poll with connection resolution).

use openproxy_core::upstream_body::{
    read_body_capped, read_text_capped, SseLineBuffer, MAX_UPSTREAM_BODY_BYTES,
    MAX_UPSTREAM_MEDIA_BYTES,
};
use std::time::Instant;

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::AppState;

// ---------------------------------------------------------------------------
// Small local helpers (lib.rs has its own private copies; this module
// must not depend on them).
// ---------------------------------------------------------------------------

fn cors(map: &serde_json::Map<String, Value>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            if let Ok(name) = axum::http::HeaderName::from_bytes(k.as_bytes()) {
                if let Ok(value) = HeaderValue::from_str(s) {
                    headers.insert(name, value);
                }
            }
        }
    }
    headers
}

/// Turn a `{status, headers, body}` core Value into an axum response.
fn core_value_to_response(v: &Value) -> Response {
    let status = v
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|n| StatusCode::from_u16(n as u16).ok())
        .unwrap_or(StatusCode::OK);
    let mut resp = match v.get("body") {
        Some(body) => (status, Json(body.clone())).into_response(),
        None => status.into_response(),
    };
    if let Some(map) = v.get("headers").and_then(Value::as_object) {
        resp.headers_mut().extend(cors(map));
    }
    resp
}

/// All active connections for a provider, in store order (the
/// credential fallback loop tries each in turn, oracle search.js
/// `excludeConnectionIds` loop).
fn active_connections(
    store: &openproxy_db::sqlite_store::SqliteStore,
    provider: &str,
) -> Vec<Value> {
    store
        .get_connections_by_provider(provider)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.get("isActive").and_then(Value::as_bool).unwrap_or(true))
        .collect()
}

/// Combo expansion shared by search/fetch (oracle `getCombos` +
/// `getComboModelsFromData` + strategy settings): returns
/// `(ordered_members, is_combo)`. Non-combo input is a single member.
fn combo_members(
    store: &openproxy_db::sqlite_store::SqliteStore,
    provider_input: &str,
) -> (Vec<String>, bool) {
    let combos = store.get_combos().unwrap_or_default();
    let models = openproxy_core::combo::get_combo_models_from_data_value(
        json!(provider_input),
        json!(combos),
    )
    .ok()
    .and_then(|v| v.as_array().cloned())
    .map(|a| {
        a.iter()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    })
    .filter(|m| !m.is_empty());
    match models {
        Some(models) => {
            let settings = store.get_settings().unwrap_or(Value::Null);
            let strategy_raw = settings
                .get("comboStrategies")
                .and_then(|c| c.get(provider_input))
                .and_then(|c| c.get("fallbackStrategy"))
                .and_then(Value::as_str)
                .or_else(|| settings.get("comboStrategy").and_then(Value::as_str));
            let strategy = openproxy_http_api::search_combo::ComboStrategy::parse(strategy_raw);
            let sticky = openproxy_http_api::search_combo::normalize_sticky_limit(
                settings.get("comboStickyRoundRobinLimit"),
            );
            let ordered = openproxy_http_api::search_combo::order_combo_models_global(
                &models,
                Some(provider_input),
                strategy,
                sticky,
            );
            (ordered, true)
        }
        None => (vec![provider_input.to_string()], false),
    }
}

fn connection_api_key(conn: &Value) -> String {
    conn.get("apiKey")
        .and_then(Value::as_str)
        .or_else(|| conn.get("accessToken").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string()
}

fn connection_base_url(conn: &Value) -> Option<String> {
    conn.get("providerSpecificData")
        .and_then(|p| p.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `provider`/`model` input → provider id. The oracle resolves an
/// alias to a provider id (`resolveProviderId`); the search/fetch
/// providers have no Rust alias table yet, so only the `brave`,
/// `gpse`, and `sping` (web catalog alias for serpingapi) aliases
/// are mapped and a `provider/model` input takes the part before
/// the `/`.
fn provider_input_to_id(input: &str) -> String {
    let first = input.split('/').next().unwrap_or(input);
    match first {
        "brave" => "brave-search".to_string(),
        "gpse" => "google-pse".to_string(),
        "sping" => "serpingapi".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// reqwest adapter for the http-api + gateway upstream transports.
// ---------------------------------------------------------------------------

/// `reqwest` implementation of both upstream-transport traits (the
/// http-api and gateway crates each declare their own shape so they
/// need no new dependency).
pub struct ReqwestTransport {
    pub client: reqwest::Client,
    timeout: std::time::Duration,
}

impl ReqwestTransport {
    pub fn with_timeout(timeout: std::time::Duration) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { client, timeout })
    }

    /// `fetchPublic` (ssrfGuard.js:190) hardened against DNS-rebinding
    /// TOCTOU: for a public origin every hop is resolved once, *all*
    /// resolved IPs are validated, and the connection is pinned to
    /// those IPs (`resolve_to_addrs`) while the URL host — hence the
    /// `Host` header and TLS SNI — stays the original hostname.
    /// Redirects are followed manually (max 5) with the same
    /// resolve-validate-pin cycle per hop, so a public URL cannot
    /// 30x to a private target and DNS cannot change between check
    /// and connect. A non-public origin (admin-configured local
    /// searxng/ollama/mock base URL) keeps the plain client, as in
    /// the oracle.
    async fn send_public(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<reqwest::Response, String> {
        if assert_public_url(url).is_err() {
            return self.send_plain(method, url, headers, body).await;
        }
        send_pinned_public(method, url, headers, body, self.timeout).await
    }

    async fn send_plain(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<reqwest::Response, String> {
        let mut current = url.to_string();
        for hop in 0..=5 {
            let mut req = if method == "GET" {
                self.client.get(&current)
            } else {
                self.client.post(&current)
            };
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            match (resp.status().is_redirection(), location) {
                (true, Some(loc)) => {
                    if hop >= 5 {
                        return Err("Blocked URL: too many redirects".to_string());
                    }
                    current = reqwest::Url::parse(&current)
                        .and_then(|base| base.join(&loc))
                        .map_err(|e| e.to_string())?
                        .to_string();
                }
                _ => return Ok(resp),
            }
        }
        Err("Blocked URL: too many redirects".to_string())
    }
}

fn response_headers(resp: &reqwest::Response) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|s| (k.as_str().to_string(), s.to_string()))
        })
        .collect()
}

impl openproxy_http_api::v1::UpstreamTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<openproxy_http_api::v1::UpstreamResponse, String> {
        let resp = self.send_public("POST", url, headers, Some(body)).await?;
        let status = resp.status().as_u16();
        let headers = response_headers(&resp);
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        Ok(openproxy_http_api::v1::UpstreamResponse {
            status,
            headers,
            body: text,
        })
    }

    async fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<openproxy_http_api::v1::UpstreamResponse, String> {
        let resp = self.send_public("GET", url, headers, None).await?;
        let status = resp.status().as_u16();
        let headers = response_headers(&resp);
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        Ok(openproxy_http_api::v1::UpstreamResponse {
            status,
            headers,
            body: text,
        })
    }
}

impl openproxy_gateway::v1_messages::UpstreamTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<openproxy_gateway::v1_messages::UpstreamResponse, String> {
        let resp = self.send_public("POST", url, headers, Some(body)).await?;
        let status = resp.status().as_u16();
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        Ok(openproxy_gateway::v1_messages::UpstreamResponse { status, body: text })
    }
}

// ---------------------------------------------------------------------------
// POST /v1/search
// ---------------------------------------------------------------------------

/// OPTIONS handler — `api/v1/search/route.js` (POST, OPTIONS).
pub async fn search_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    if let Some(map) = openproxy_http_api::search::cors_headers().as_object() {
        resp.headers_mut().extend(cors(map));
    }
    resp
}

/// One combo member's search failure. `AllLocked` carries the
/// oracle `unavailableResponse` state (search.js:185-191);
/// `Message` is a plain upstream/local error with its status.
enum SearchSingleError {
    Message {
        status: Option<u16>,
        message: String,
    },
    AllLocked {
        locked: crate::AllAccountsLocked,
        last_status: Option<u16>,
        last_error: Option<String>,
    },
}

impl SearchSingleError {
    fn status(&self) -> Option<u16> {
        match self {
            SearchSingleError::Message { status, .. } => *status,
            SearchSingleError::AllLocked {
                last_status,
                locked,
                ..
            } => last_status.or(locked.last_error_code),
        }
    }
    fn message(&self) -> String {
        match self {
            SearchSingleError::Message { message, .. } => message.clone(),
            SearchSingleError::AllLocked {
                last_error, locked, ..
            } => last_error
                .clone()
                .or_else(|| locked.last_error.clone())
                .unwrap_or_else(|| "Unavailable".to_string()),
        }
    }
    fn is_no_credentials(&self) -> bool {
        self.message().to_lowercase().contains("no credentials")
    }
}

/// Search-core error → HTTP response (single-provider mapping).
fn search_error_response(e: &str) -> Response {
    if e.starts_with("No credentials for provider")
        || e.contains("does not support web search")
        || e.starts_with("Missing required field")
        || e.starts_with("Query contains")
        || e.contains("requires both apiKey and cx")
        || e.contains("requires an API key")
        || e.contains("Unsupported TinyFish")
        || e.contains("TinyFish search offset")
        || e.contains("Xquik queryType")
        || e.contains("projectId")
    {
        crate::v1_chat_error(StatusCode::BAD_REQUEST, e)
    } else if e.starts_with("Missing credentials") {
        crate::v1_chat_error(StatusCode::UNAUTHORIZED, e)
    } else {
        crate::v1_chat_error(StatusCode::BAD_GATEWAY, e)
    }
}

/// POST /v1/search — oracle `handleSearch` (search.js): validation,
/// combo expansion (`getComboModelsFromData` + strategy/sticky
/// settings), then per-member `handleSingleProviderSearch` with
/// its credential fallback loop. Combo advances on member error
/// and on empty (zero-result) responses; the last member's empty
/// result is returned as-is. Credential fallback: ollama-search
/// reuses the `ollama` connections (search.js:158-181).
pub async fn search_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let provider_input = body
        .get("provider")
        .or_else(|| body.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(provider_input) = provider_input else {
        return crate::v1_chat_error(
            StatusCode::BAD_REQUEST,
            "Missing required field: provider (or model)",
        );
    };
    if body
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return crate::v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: query");
    }
    let provider_input = provider_input.to_string();
    let (members, is_combo) = combo_members(&state.store, &provider_input);
    // Oracle search.js:74-79: enforceKeyAccessProvider (provider IS
    // the model) before combo expansion / credential lookup.
    if let Some(denied) = crate::key_access::enforce_key_access_provider(
        &state.store,
        &headers,
        crate::key_access::query_key_owned(&uri).as_deref(),
        &provider_input,
        is_combo,
    ) {
        return denied;
    }
    let mut last_error = String::new();
    let mut last_status: Option<u16> = None;
    let mut all_no_credentials = true;
    let mut last_all_locked: Option<SearchSingleError> = None;
    let mut last_message: Option<(Option<u16>, String)> = None;
    for (i, member) in members.iter().enumerate() {
        let is_last = i + 1 == members.len();
        match search_single(&state, &body, member).await {
            Ok(response) => {
                if openproxy_http_api::search_combo::search_response_is_empty(&response) && !is_last
                {
                    if last_status.is_none() {
                        last_status = Some(200);
                    }
                    last_error = "Zero usable content".to_string();
                    all_no_credentials = false;
                    continue;
                }
                return core_value_to_response(&response);
            }
            Err(e) => {
                if last_status.is_none() {
                    last_status = e.status();
                }
                all_no_credentials = all_no_credentials && e.is_no_credentials();
                last_error = e.message();
                match e {
                    SearchSingleError::AllLocked { .. } => last_all_locked = Some(e),
                    SearchSingleError::Message { status, message } => {
                        last_message = Some((status, message));
                    }
                }
            }
        }
    }
    if !is_combo {
        if let Some(SearchSingleError::AllLocked {
            mut locked,
            last_status: member_last_status,
            last_error: member_last_error,
        }) = last_all_locked
        {
            if let Some(error) = member_last_error.filter(|e| !e.is_empty()) {
                locked.last_error = Some(error);
            }
            let status = member_last_status
                .or(locked.last_error_code)
                .and_then(|n| StatusCode::from_u16(n).ok())
                .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
            return locked
                .into_response_with_status(status, openproxy_http_api::search::cors_headers());
        }
        // Single provider: upstream status passes through
        // (handleSearchCore result), local errors keep their
        // mapped status.
        return match last_message {
            Some((Some(status), message)) => crate::v1_chat_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &message,
            ),
            _ => search_error_response(&last_error),
        };
    }
    if all_no_credentials && !last_error.is_empty() {
        // combo.js: all-disabled exhaustion is 503, not 406/400.
        crate::v1_chat_error(StatusCode::SERVICE_UNAVAILABLE, &last_error)
    } else {
        match last_status.filter(|s| *s != 200) {
            Some(status) => crate::v1_chat_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &last_error,
            ),
            None => search_error_response(&last_error),
        }
    }
}

/// One `handleSingleProviderSearch` (search.js:152-237): credential
/// loop excluding tried accounts, locks scoped to
/// `websearch:{providerId}` so a shared chat key (credential
/// fallback) is not taken offline for chat. Only
/// fallback-eligible failures rotate accounts; request-scoped
/// failures return to the combo loop immediately.
async fn search_single(
    state: &AppState,
    body: &Value,
    member: &str,
) -> Result<Value, SearchSingleError> {
    let provider_id = provider_input_to_id(member);
    let dedicated = openproxy_http_api::search::search_provider_config(&provider_id);
    let chat = openproxy_http_api::search::chat_search_config(&provider_id);
    if dedicated.is_none() && chat.is_none() {
        return Err(SearchSingleError::Message {
            status: Some(400),
            message: format!("Provider {provider_id} does not support web search"),
        });
    }
    let no_auth = dedicated.is_some_and(|c| c.auth == openproxy_http_api::search::SearchAuth::None);
    if no_auth {
        // No-auth providers (searxng) bypass credential lookup
        // (search.js:140-150); no account to lock or rotate.
        return search_attempt(body, &provider_id, None)
            .await
            .map_err(|message| SearchSingleError::Message {
                status: search_error_status_of(&message),
                message,
            });
    }
    let lock_key = format!("websearch:{provider_id}");
    // Registry credentialFallback (search.js:161): ollama-search
    // reuses `ollama` connections when it has none of its own.
    let fallback_provider = if provider_id == "ollama-search" {
        Some("ollama")
    } else {
        None
    };
    let mut exclude_ids: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    loop {
        // Provider that actually owns the connection in use; error
        // locks are attributed to it (search.js:171-181). Own
        // accounts all-locked does NOT fall back (oracle: the
        // allRateLimited result is truthy), only no-credentials
        // does.
        let (credential_provider, conn) = match crate::select_active_connection_excluding(
            &state.store,
            &provider_id,
            Some(&lock_key),
            &exclude_ids,
        ) {
            Ok(conn) => (provider_id.clone(), conn),
            Err(crate::TargetError::AllLocked(locked)) => {
                return Err(SearchSingleError::AllLocked {
                    locked,
                    last_status,
                    last_error,
                });
            }
            Err(crate::TargetError::Plain(_, _)) => {
                let Some(fallback) = fallback_provider else {
                    return Err(no_credentials_or_last(
                        &provider_id,
                        last_status,
                        last_error,
                    ));
                };
                match crate::select_active_connection_excluding(
                    &state.store,
                    fallback,
                    Some(&lock_key),
                    &exclude_ids,
                ) {
                    Ok(conn) => (fallback.to_string(), conn),
                    Err(crate::TargetError::AllLocked(locked)) => {
                        return Err(SearchSingleError::AllLocked {
                            locked,
                            last_status,
                            last_error,
                        });
                    }
                    Err(crate::TargetError::Plain(_, _)) => {
                        return Err(no_credentials_or_last(
                            &provider_id,
                            last_status,
                            last_error,
                        ));
                    }
                }
            }
        };
        match search_attempt(body, &provider_id, Some(&conn)).await {
            Ok(response) => {
                // Oracle onRequestSuccess: clearAccountError(id,
                // credentials) — no model, expired locks only.
                crate::record_account_outcome_for(
                    &state.store,
                    &credential_provider,
                    None,
                    Some(&conn),
                    200,
                    "",
                );
                return Ok(response);
            }
            Err(message) => {
                let status = search_error_status_of(&message).unwrap_or(502);
                let should_fallback = crate::record_account_outcome_for(
                    &state.store,
                    &credential_provider,
                    Some(&lock_key),
                    Some(&conn),
                    status,
                    &message,
                );
                if !should_fallback {
                    return Err(SearchSingleError::Message {
                        status: Some(status),
                        message,
                    });
                }
                let conn_id = conn
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                match conn_id {
                    Some(id) if !exclude_ids.contains(&id) && exclude_ids.len() < 128 => {
                        exclude_ids.push(id);
                        last_status = Some(status);
                        last_error = Some(message);
                    }
                    _ => {
                        return Err(SearchSingleError::Message {
                            status: Some(status),
                            message,
                        });
                    }
                }
            }
        }
    }
}

fn no_credentials_or_last(
    provider_id: &str,
    last_status: Option<u16>,
    last_error: Option<String>,
) -> SearchSingleError {
    match last_error {
        Some(message) => SearchSingleError::Message {
            status: last_status,
            message,
        },
        None => SearchSingleError::Message {
            status: Some(400),
            message: format!("No credentials for provider: {provider_id}"),
        },
    }
}

/// Upstream status embedded in a search-core error
/// (`{provider} returned {status}: …`), else a local-validation
/// 400 / missing-credentials 401 classification.
fn search_error_status_of(message: &str) -> Option<u16> {
    if let Some(status) = openproxy_http_api::search_combo::search_error_status(message) {
        return Some(status);
    }
    if message.starts_with("Missing credentials") {
        Some(401)
    } else if message.starts_with("No credentials")
        || message.contains("does not support web search")
        || message.starts_with("Missing required field")
        || message.contains("requires")
    {
        Some(400)
    } else {
        None
    }
}

/// One search upstream attempt against one connection (or none
/// for no-auth providers).
async fn search_attempt(
    body: &Value,
    provider_id: &str,
    conn: Option<&Value>,
) -> Result<Value, String> {
    let dedicated = openproxy_http_api::search::search_provider_config(provider_id);
    let (conn_base_url, api_key, provider_specific_data) = match conn {
        Some(c) => (
            connection_base_url(c),
            Some(connection_api_key(c)).filter(|s| !s.is_empty()),
            c.get("providerSpecificData").cloned(),
        ),
        None => (None, None, None),
    };
    // searxng default base URL (SEARXNG_URL env or the oracle default).
    // TinyFish endpoint is fixed (callers.js:365: client baseUrl
    // overrides must not receive the key); chat endpoints are fixed
    // registry URLs, so connection baseUrl is not forwarded for them.
    let base_url = if dedicated.is_some() && provider_id != "tinyfish" {
        conn_base_url.or_else(|| {
            if provider_id == "searxng" {
                Some(
                    std::env::var("SEARXNG_URL")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "http://localhost:8888/search".to_string()),
                )
            } else {
                None
            }
        })
    } else {
        None
    };
    let timeout_ms = dedicated.map(|c| c.timeout_ms).unwrap_or(15_000);
    let transport = ReqwestTransport::with_timeout(std::time::Duration::from_millis(timeout_ms))?;
    let resolved = openproxy_http_api::search::SearchUpstream {
        provider_id: provider_id.to_string(),
        base_url,
        api_key,
        provider_specific_data,
    };
    openproxy_http_api::search::post_with_upstream(body.clone(), &resolved, &transport).await
}

// ---------------------------------------------------------------------------
// POST /v1/web/fetch
// ---------------------------------------------------------------------------

/// A fetch provider's `fetchConfig` (ported from
/// `open-sse/providers/registry/{id}.js`).
/// `max_characters` / `auth_header` are registry data kept for
/// parity with the oracle's `fetchConfig`; the fetch path below does
/// not consume them yet.
#[allow(dead_code)]
struct FetchProviderConfig {
    base_url: &'static str,
    formats: &'static [&'static str],
    max_characters: usize,
    timeout_ms: u64,
    cost_per_query: f64,
    /// Auth header name; `None` means the key is optional/absent.
    auth_header: Option<&'static str>,
}

fn fetch_provider_config(provider_id: &str) -> Option<FetchProviderConfig> {
    Some(match provider_id {
        "jina-reader" => FetchProviderConfig {
            base_url: "https://r.jina.ai",
            formats: &["markdown", "text", "html"],
            max_characters: 200_000,
            timeout_ms: 30_000,
            cost_per_query: 0.0,
            auth_header: Some("Authorization"),
        },
        "tavily" => FetchProviderConfig {
            base_url: "https://api.tavily.com/extract",
            formats: &["markdown", "text"],
            max_characters: 100_000,
            timeout_ms: 15_000,
            cost_per_query: 0.008,
            auth_header: Some("Authorization"),
        },
        "exa" => FetchProviderConfig {
            base_url: "https://api.exa.ai/contents",
            formats: &["text", "markdown"],
            max_characters: 100_000,
            timeout_ms: 15_000,
            cost_per_query: 0.001,
            auth_header: Some("x-api-key"),
        },
        "firecrawl" => FetchProviderConfig {
            base_url: "https://api.firecrawl.dev/v1/scrape",
            formats: &["markdown", "html", "text"],
            max_characters: 200_000,
            timeout_ms: 30_000,
            cost_per_query: 0.002,
            auth_header: Some("Authorization"),
        },
        "ollama" => FetchProviderConfig {
            base_url: "https://ollama.com/api/web_fetch",
            formats: &["markdown"],
            max_characters: 200_000,
            timeout_ms: 30_000,
            cost_per_query: 0.0,
            auth_header: Some("Authorization"),
        },
        // tinyfish.js:26 fetchConfig; runTinyfish (fetch/index.js:152)
        "tinyfish" => FetchProviderConfig {
            base_url: "https://api.fetch.tinyfish.ai",
            formats: &["markdown", "html"],
            max_characters: 100_000,
            timeout_ms: 150_000,
            cost_per_query: 0.0,
            auth_header: Some("X-API-Key"),
        },
        _ => return None,
    })
}

/// `buildData`: the normalized
/// fetch result shape shared by all providers.
/// Nine positional args mirror the oracle's `buildData` signature.
#[allow(clippy::too_many_arguments)]
pub fn build_fetch_data(
    provider: &str,
    url: &str,
    title: Option<&str>,
    format: &str,
    text: &str,
    links: Option<Value>,
    cost_usd: Option<f64>,
    response_ms: u64,
    upstream_ms: u64,
) -> Value {
    let mut data = json!({
        "provider": provider,
        "url": url,
        "title": title,
        "content": {"format": format, "text": text, "length": text.chars().count()},
        "metadata": {"author": Value::Null, "published_at": Value::Null, "language": Value::Null},
        "usage": {"fetch_cost_usd": cost_usd},
        "metrics": {"response_time_ms": response_ms, "upstream_latency_ms": upstream_ms},
    });
    if let Some(l) = links {
        if l.is_array() {
            data["links"] = l;
        }
    }
    data
}

fn truncate_text(text: &str, max: usize) -> String {
    if max == 0 {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

// ---------------------------------------------------------------------------
// SSRF guard (oracle `src/shared/utils/ssrfGuard.js`)
// ---------------------------------------------------------------------------
//
// Single implementation in `openproxy_core::ssrf_guard`:
// canonical-host URL rewriting so pin key = Host = SNI/cert name,
// full IANA special-purpose ranges, embedded-IPv4 forms, exotic
// IPv4 spellings, per-hop resolve-validate-pin. Re-exported here
// for existing callers/tests; no duplicate implementation.
pub use openproxy_core::ssrf_guard::{
    assert_public_url, canonical_host, is_blocked_host, is_blocked_ip, resolve_pinned_target,
    resolve_pinned_target_with, send_pinned_loop, send_pinned_once, send_pinned_public,
    PinnedTarget,
};

/// `assertPublicUrlResolved` with injected
/// resolver: literal checks + DNS; any resolved non-global address
/// blocks. Resolution failure is not an SSRF signal (oracle lets
/// fetch fail itself).
pub async fn assert_public_url_resolved_with<F, Fut>(
    target: &str,
    resolver: F,
) -> Result<(), String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<std::net::IpAddr>, String>>,
{
    assert_public_url(target)?;
    let host = canonical_host(target)?;
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(());
    }
    if let Ok(addrs) = resolver(host.clone()).await {
        for ip in addrs {
            if is_blocked_ip(ip) {
                return Err(format!(
                    "Blocked URL: hostname resolves to an internal host: {host} -> {ip}"
                ));
            }
        }
    }
    Ok(())
}

/// Default resolver: system DNS via tokio.
pub async fn assert_public_url_resolved(target: &str) -> Result<(), String> {
    assert_public_url_resolved_with(target, |host| async move {
        tokio::net::lookup_host((host.as_str(), 443))
            .await
            .map(|it| it.map(|sa| sa.ip()).collect())
            .map_err(|e| e.to_string())
    })
    .await
}

/// Redirect-hop guard (`fetchPublic`, ssrfGuard.js:190): public
/// origins may only redirect to resolved-public targets;
/// admin-configured non-public origins may redirect locally.
pub async fn assert_redirect_allowed(
    original_was_public: bool,
    location: &str,
) -> Result<(), String> {
    if !original_was_public {
        return Ok(());
    }
    assert_public_url_resolved(location).await
}

/// OPTIONS handler — `api/v1/web/fetch/route.js` (POST, OPTIONS).
pub async fn web_fetch_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, OPTIONS"),
    );
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
    resp
}

/// POST /v1/web/fetch — oracle `handleFetch` validation (provider,
/// url, URL format, SSRF guard on the target), combo expansion, then
/// per-member `handleSingleProviderFetch` with account fallback
/// (`open-sse/handlers/fetch/index.js` extractors incl. tinyfish).
/// The connection *we* make to the provider endpoint is
/// resolve-validate-pinned per redirect hop (`send_pinned_public`);
/// the target URL itself is fetched by the provider, so it keeps the
/// oracle's resolved-SSRF guard.
pub async fn web_fetch_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let started = Instant::now();
    let provider_input = body
        .get("provider")
        .or_else(|| body.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(provider_input) = provider_input else {
        return crate::v1_chat_error(
            StatusCode::BAD_REQUEST,
            "Missing required field: provider (or model)",
        );
    };
    let provider_input = provider_input.to_string();
    let target_url = body
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(target_url) = target_url else {
        return crate::v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: url");
    };
    let target_url = target_url.to_string();
    if reqwest::Url::parse(&target_url).is_err() {
        return crate::v1_chat_error(StatusCode::BAD_REQUEST, "Invalid URL format");
    }
    // assertPublicUrlResolved (fetch.js:86): DNS-resolution guard.
    if let Err(e) = assert_public_url_resolved(&target_url).await {
        return crate::v1_chat_error(StatusCode::BAD_REQUEST, &e);
    }
    let format = body
        .get("format")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("markdown")
        .to_string();
    let max_characters = body
        .get("max_characters")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);
    let (members, is_combo) = combo_members(&state.store, &provider_input);
    // Oracle fetch.js:94-99: enforceKeyAccessProvider (provider IS
    // the model) before combo expansion / credential lookup.
    if let Some(denied) = crate::key_access::enforce_key_access_provider(
        &state.store,
        &headers,
        crate::key_access::query_key_owned(&uri).as_deref(),
        &provider_input,
        is_combo,
    ) {
        return denied;
    }
    // Fetch combo advances on member error (oracle
    // handleComboChat); a 2xx extraction — even with empty text —
    // is a success.
    let mut last_error = String::new();
    let mut last_status: Option<u16> = None;
    let mut all_no_credentials = true;
    let mut last_all_locked: Option<SearchSingleError> = None;
    for member in &members {
        match web_fetch_single(
            &state,
            member,
            &target_url,
            &format,
            max_characters,
            started,
        )
        .await
        {
            Ok(data) => {
                let mut resp = (StatusCode::OK, Json(data)).into_response();
                resp.headers_mut().insert(
                    axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    HeaderValue::from_static("*"),
                );
                return resp;
            }
            Err(e) => {
                if last_status.is_none() {
                    last_status = e.status();
                }
                all_no_credentials = all_no_credentials && e.is_no_credentials();
                last_error = e.message();
                if matches!(e, SearchSingleError::AllLocked { .. }) {
                    last_all_locked = Some(e);
                }
            }
        }
    }
    if !is_combo {
        if let Some(SearchSingleError::AllLocked {
            mut locked,
            last_status: member_last_status,
            last_error: member_last_error,
        }) = last_all_locked
        {
            if let Some(error) = member_last_error.filter(|e| !e.is_empty()) {
                locked.last_error = Some(error);
            }
            let status = member_last_status
                .or(locked.last_error_code)
                .and_then(|n| StatusCode::from_u16(n).ok())
                .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
            let mut resp = locked
                .into_response_with_status(status, json!({"Access-Control-Allow-Origin": "*"}));
            resp.headers_mut().insert(
                axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
            return resp;
        }
    }
    if is_combo && all_no_credentials && !last_error.is_empty() {
        crate::v1_chat_error(StatusCode::SERVICE_UNAVAILABLE, &last_error)
    } else {
        crate::v1_chat_error(
            last_status
                .and_then(|s| StatusCode::from_u16(s).ok())
                .unwrap_or(StatusCode::BAD_GATEWAY),
            &last_error,
        )
    }
}

/// One `handleSingleProviderFetch` (fetch.js:163-238): format
/// check, credential loop excluding tried accounts with locks
/// scoped to `webfetch:{providerId}` (a shared chat key is not
/// taken offline for LLM requests), extractor call, `buildData`
/// shaping. Only fallback-eligible failures rotate accounts.
async fn web_fetch_single(
    state: &AppState,
    member: &str,
    target_url: &str,
    format: &str,
    max_characters: usize,
    started: Instant,
) -> Result<Value, SearchSingleError> {
    let provider_id = provider_input_to_id(member);
    let Some(cfg) = fetch_provider_config(&provider_id) else {
        return Err(SearchSingleError::Message {
            status: Some(400),
            message: format!("Provider {provider_id} does not support web fetch"),
        });
    };
    if !cfg.formats.contains(&format) {
        return Err(SearchSingleError::Message {
            status: Some(400),
            message: format!(
                "Unsupported format for {provider_id}. Supported: {}",
                cfg.formats.join(", ")
            ),
        });
    }
    let lock_key = format!("webfetch:{provider_id}");
    let mut exclude_ids: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    loop {
        // No active connection at all: one anonymous attempt
        // (jina-reader works keyless; others surface the upstream
        // auth error) — pre-existing Rust behavior, kept. Accounts
        // that exist but are all locked do NOT go anonymous.
        let conn = match crate::select_active_connection_excluding(
            &state.store,
            &provider_id,
            Some(&lock_key),
            &exclude_ids,
        ) {
            Ok(conn) => Some(conn),
            Err(crate::TargetError::AllLocked(locked)) => {
                return Err(SearchSingleError::AllLocked {
                    locked,
                    last_status,
                    last_error,
                });
            }
            Err(crate::TargetError::Plain(_, _)) => {
                if exclude_ids.is_empty() {
                    None
                } else {
                    return Err(SearchSingleError::Message {
                        status: last_status,
                        message: last_error
                            .unwrap_or_else(|| "All accounts unavailable".to_string()),
                    });
                }
            }
        };
        let api_key = conn.as_ref().map(connection_api_key).unwrap_or_default();
        let base_override = conn.as_ref().and_then(connection_base_url);
        let upstream_start = Instant::now();
        let result = run_fetch_provider(
            &provider_id,
            &cfg,
            target_url,
            format,
            &api_key,
            base_override.as_deref(),
        )
        .await;
        let upstream_ms = upstream_start.elapsed().as_millis() as u64;
        let parsed = result.and_then(|upstream| {
            parse_fetch_upstream(&provider_id, format, &upstream).map(|t| (t, upstream_ms))
        });
        match parsed {
            Ok(((title, text, links, metadata), upstream_ms)) => {
                if let Some(conn) = &conn {
                    // Oracle: clearAccountError(id, credentials,
                    // fetchLockKey) on success (fetch.js:212).
                    crate::record_account_outcome_for(
                        &state.store,
                        &provider_id,
                        Some(&lock_key),
                        Some(conn),
                        200,
                        "",
                    );
                }
                let text = truncate_text(&text, max_characters);
                let mut data = build_fetch_data(
                    &provider_id,
                    target_url,
                    title.as_deref(),
                    format,
                    &text,
                    links,
                    Some(cfg.cost_per_query),
                    started.elapsed().as_millis() as u64,
                    upstream_ms,
                );
                if let Some(m) = metadata {
                    data["metadata"] = m;
                }
                return Ok(data);
            }
            Err((status, message)) => {
                let Some(conn) = &conn else {
                    return Err(SearchSingleError::Message {
                        status: Some(status.as_u16()),
                        message,
                    });
                };
                let should_fallback = crate::record_account_outcome_for(
                    &state.store,
                    &provider_id,
                    Some(&lock_key),
                    Some(conn),
                    status.as_u16(),
                    &message,
                );
                if !should_fallback {
                    return Err(SearchSingleError::Message {
                        status: Some(status.as_u16()),
                        message,
                    });
                }
                let conn_id = conn
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                match conn_id {
                    Some(id) if !exclude_ids.contains(&id) && exclude_ids.len() < 128 => {
                        exclude_ids.push(id);
                        last_status = Some(status.as_u16());
                        last_error = Some(message);
                    }
                    _ => {
                        return Err(SearchSingleError::Message {
                            status: Some(status.as_u16()),
                            message,
                        });
                    }
                }
            }
        }
    }
}

/// One upstream fetch attempt: `(status, content_type, body)`.
type FetchUpstream = (u16, String, String);

async fn run_fetch_provider(
    provider_id: &str,
    cfg: &FetchProviderConfig,
    target_url: &str,
    format: &str,
    api_key: &str,
    base_override: Option<&str>,
) -> Result<FetchUpstream, (StatusCode, String)> {
    // Admin-configured connection baseUrl replaces the registry
    // endpoint (private/self-hosted extractor, loopback tests);
    // the SSRF pin below still governs public endpoints.
    let endpoint = base_override
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .unwrap_or(cfg.base_url)
        .to_string();
    let auth_value = |header: &str| -> Option<(String, String)> {
        if api_key.is_empty() {
            return None;
        }
        let value = if header == "Authorization" {
            format!("Bearer {api_key}")
        } else {
            api_key.to_string()
        };
        Some((header.to_string(), value))
    };
    let (url, headers, json_body): (String, Vec<(String, String)>, Option<Value>) =
        match provider_id {
            // `runJina`: POST https://r.jina.ai/ {url}, x-respond-with: fmt.
            "jina-reader" => (
                endpoint.clone(),
                {
                    let mut h = vec![
                        ("content-type".to_string(), "application/json".to_string()),
                        ("x-respond-with".to_string(), format.to_string()),
                    ];
                    if let Some(hv) = auth_value("Authorization") {
                        h.push(hv);
                    }
                    h
                },
                Some(json!({"url": target_url})),
            ),
            // `runTavily`: POST https://api.tavily.com/extract {urls, extract_depth, format}.
            "tavily" => (
                endpoint.clone(),
                {
                    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
                    if let Some(hv) = auth_value("Authorization") {
                        h.push(hv);
                    }
                    h
                },
                Some(json!({"urls": [target_url], "extract_depth": "basic", "format": format})),
            ),
            // `runExa`: POST https://api.exa.ai/contents {ids, text: true}.
            "exa" => (
                endpoint.clone(),
                {
                    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
                    if let Some(hv) = auth_value("x-api-key") {
                        h.push(hv);
                    }
                    h
                },
                Some(json!({"ids": [target_url], "text": true})),
            ),
            // `runFirecrawl`: POST https://api.firecrawl.dev/v1/scrape {url, formats: [fmt]}.
            "firecrawl" => (
                endpoint.clone(),
                {
                    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
                    if let Some(hv) = auth_value("Authorization") {
                        h.push(hv);
                    }
                    h
                },
                Some(json!({"url": target_url, "formats": [format]})),
            ),
            // `runOllama`: POST {baseUrl} {url}; baseUrl is the
            // connection's baseUrl when set, else the registry default.
            "ollama" => (
                endpoint.clone(),
                {
                    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
                    if let Some(hv) = auth_value("Authorization") {
                        h.push(hv);
                    }
                    h
                },
                Some(json!({"url": target_url})),
            ),
            // `runTinyfish`: POST https://api.fetch.tinyfish.ai
            // {urls: [url], format: fmt}, X-API-Key (fetch/index.js:156).
            "tinyfish" => (
                endpoint.clone(),
                {
                    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
                    if let Some(hv) = auth_value("X-API-Key") {
                        h.push(hv);
                    }
                    h
                },
                Some(json!({"urls": [target_url], "format": format})),
            ),
            _ => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Unsupported provider: {provider_id}"),
                ));
            }
        };
    // Provider endpoint connection: public endpoints go through
    // resolve-validate-pin per redirect hop; a non-public endpoint
    // (local mock/admin base) uses the plain transport.
    let header_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let timeout = std::time::Duration::from_millis(cfg.timeout_ms);
    let resp = if assert_public_url(&url).is_ok() {
        send_pinned_public("POST", &url, &header_refs, json_body.as_ref(), timeout)
            .await
            .map_err(|e| {
                if e.starts_with("Blocked URL") {
                    (StatusCode::BAD_REQUEST, e)
                } else {
                    (StatusCode::BAD_GATEWAY, e)
                }
            })?
    } else {
        let transport = ReqwestTransport::with_timeout(timeout)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        transport
            .send_plain("POST", &url, &header_refs, json_body.as_ref())
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e))?
    };
    let status = resp.status().as_u16();
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok((status, ct, text))
}

/// Parse an upstream fetch response into `(title, text, links)`,
/// mirroring the per-provider runners in
/// `open-sse/handlers/fetch/index.js`.
/// Parsed fetch-upstream result: `(title, text, links, metadata)`.
type FetchUpstreamParsed =
    Result<(Option<String>, String, Option<Value>, Option<Value>), (StatusCode, String)>;

fn parse_fetch_upstream(
    provider_id: &str,
    format: &str,
    upstream: &FetchUpstream,
) -> FetchUpstreamParsed {
    let (status, _ct, text) = upstream;
    let status = *status;
    if !(200..300).contains(&status) {
        let snippet: String = text.chars().take(500).collect();
        return Err((
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            if snippet.is_empty() {
                format!("{provider_id} error: {status}")
            } else {
                snippet
            },
        ));
    }
    match provider_id {
        "jina-reader" => {
            // Plain-text/markdown body; title from `Title:` metadata or `# H1`.
            let title = text
                .lines()
                .find_map(|l| {
                    let t = l.trim();
                    t.strip_prefix("Title:")
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                })
                .or_else(|| {
                    text.lines().find_map(|l| {
                        let t = l.trim();
                        t.strip_prefix("# ")
                            .map(|v| v.trim().to_string())
                            .filter(|v| !v.is_empty())
                    })
                });
            Ok((title, text.clone(), None, None))
        }
        "tavily" => {
            let data: Value = serde_json::from_str(text).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Tavily returned a non-JSON response".to_string(),
                )
            })?;
            let first = data
                .get("results")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            Ok((
                None,
                first
                    .get("raw_content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                None,
                None,
            ))
        }
        "exa" => {
            let data: Value = serde_json::from_str(text).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Exa returned a non-JSON response".to_string(),
                )
            })?;
            let first = data
                .get("results")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            Ok((
                first
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                first
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                None,
                None,
            ))
        }
        "firecrawl" => {
            let data: Value = serde_json::from_str(text).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Firecrawl returned a non-JSON response".to_string(),
                )
            })?;
            let d = data.get("data").cloned().unwrap_or(Value::Null);
            let body = if format == "markdown" {
                d.get("markdown").and_then(Value::as_str).unwrap_or("")
            } else if format == "html" {
                d.get("html").and_then(Value::as_str).unwrap_or("")
            } else {
                d.get("text").and_then(Value::as_str).unwrap_or("")
            };
            Ok((
                d.get("metadata")
                    .and_then(|m| m.get("title"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                body.to_string(),
                None,
                None,
            ))
        }
        "ollama" => {
            let data: Value = serde_json::from_str(text).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Ollama returned a non-JSON response".to_string(),
                )
            })?;
            if !data.get("content").is_some_and(Value::is_string) {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    "Ollama returned an empty or invalid web fetch response".to_string(),
                ));
            }
            Ok((
                data.get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                data.get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                data.get("links").cloned(),
                None,
            ))
        }
        "tinyfish" => {
            // runTinyfish (fetch/index.js:160-175)
            let data: Value = serde_json::from_str(text).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "TinyFish returned a non-JSON response".to_string(),
                )
            })?;
            if let Some(failure) = data
                .get("errors")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
            {
                let st = failure
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|n| StatusCode::from_u16(n as u16).ok())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                return Err((
                    st,
                    format!(
                        "TinyFish fetch failed: {}",
                        failure
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                    ),
                ));
            }
            let page = data
                .get("results")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            let Some(page_text) = page.get("text").and_then(Value::as_str) else {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    "TinyFish returned no extractable content".to_string(),
                ));
            };
            Ok((
                page.get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                page_text.to_string(),
                page.get("links").cloned(),
                Some(json!({
                    "author": page.get("author").cloned().unwrap_or(Value::Null),
                    "published_at": page.get("published_date").cloned().unwrap_or(Value::Null),
                    "language": page.get("language").cloned().unwrap_or(Value::Null),
                })),
            ))
        }
        _ => Ok((None, text.clone(), None, None)),
    }
}

// ---------------------------------------------------------------------------
// POST /v1/messages
// ---------------------------------------------------------------------------

/// OPTIONS handler — `api/v1/messages/route.js` (GET, POST, OPTIONS).
pub async fn messages_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    if let Some(map) = openproxy_gateway::v1_messages::cors_headers().as_object() {
        resp.headers_mut().extend(cors(map));
    }
    resp
}

/// POST /v1/messages — Claude Messages through the server's chat
/// pipeline: translate Claude → OpenAI, run `v1_post_chat` (provider
/// resolution, upstream, 401/403 refresh retry, usage recording),
/// translate back. `stream:true` translates OpenAI SSE chunks to
/// Claude Messages SSE events incrementally
/// (`ClaudeStreamTranslator`).
pub async fn messages_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let requested_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut openai_body = match openproxy_gateway::v1_messages::build_openai_request_body(&body) {
        Ok(b) => b,
        Err(e) => {
            // Guard already emits oracle "Missing model" first; this
            // is defense-in-depth for direct handler calls, so map
            // the gateway translator's wording to the oracle text.
            let message = if e == "Model is required" {
                "Missing model"
            } else {
                &e
            };
            return crate::v1_chat_error(
                if e == "Model is required" || e == "messages is required" {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::BAD_GATEWAY
                },
                message,
            );
        }
    };
    // Simulation (mock) mode, native Messages shape: key access
    // first (exactly as chat, chat.js:58-100 — `v1_post_chat`
    // re-checks on the real path), then the seam, before any
    // credential resolution. `None` in real mode: zero change.
    let requested_stripped =
        openproxy_core::models_markers::strip_model_context_marker(&requested_model).model;
    if let Some(denied) = crate::key_access::enforce_key_access(
        &state.store,
        &headers,
        crate::key_access::query_key_owned(&uri).as_deref(),
        &requested_stripped,
    ) {
        return denied;
    }
    if let Some(resp) =
        crate::mock_routes::simulated_messages_response(&state, &requested_stripped, &body)
    {
        let mut resp = resp;
        if let Some(map) = openproxy_gateway::v1_messages::cors_headers().as_object() {
            resp.headers_mut().extend(cors(map));
        }
        return resp;
    }
    // build_openai_request_body strips the provider prefix for direct
    // upstreams; the chat pipeline resolves provider/model itself
    // (oracle handleChat receives the original model), so restore it.
    if !requested_model.is_empty() {
        if let Some(obj) = openai_body.as_object_mut() {
            obj.insert("model".to_string(), Value::String(requested_model.clone()));
        }
    }
    let resp = crate::v1_post_chat(
        axum::extract::State(state.clone()),
        headers,
        uri,
        Json(openai_body),
    )
    .await;
    if !resp.status().is_success() {
        return resp;
    }
    if stream {
        let translator = std::sync::Arc::new(std::sync::Mutex::new(
            openproxy_gateway::v1_messages::ClaudeStreamTranslator::new(&requested_model),
        ));
        let tr_line = translator.clone();
        let transformed = transform_sse_body(
            resp.into_body(),
            move |line| {
                let Some(data) = line.trim().strip_prefix("data:") else {
                    return String::new();
                };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    return String::new();
                }
                match serde_json::from_str::<Value>(data) {
                    Ok(chunk) => {
                        let events = tr_line
                            .lock()
                            .map(|mut t| t.push_chunk(&chunk))
                            .unwrap_or_default();
                        openproxy_gateway::v1_messages::render_claude_sse(&events)
                    }
                    Err(_) => String::new(),
                }
            },
            move || {
                let events = translator
                    .lock()
                    .map(|mut t| t.finish())
                    .unwrap_or_default();
                openproxy_gateway::v1_messages::render_claude_sse(&events)
            },
        );
        let mut out = (StatusCode::OK, transformed).into_response();
        out.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        out.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        );
        if let Some(map) = openproxy_gateway::v1_messages::cors_headers().as_object() {
            out.headers_mut().extend(cors(map));
        }
        return out;
    }
    let (parts, resp_body) = resp.into_parts();
    let bytes = match axum::body::to_bytes(resp_body, 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return crate::v1_chat_error(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            return crate::v1_chat_error(
                StatusCode::BAD_GATEWAY,
                "Upstream returned a non-JSON response",
            );
        }
    };
    let claude = match openproxy_gateway::chat_core::translate_non_streaming_response(
        &payload,
        &json!("openai"),
        &json!("claude"),
        None,
    ) {
        Ok(v) => v,
        Err(e) => {
            return crate::v1_chat_error(
                StatusCode::BAD_GATEWAY,
                &format!("OpenAI→Claude response translation failed: {e}"),
            );
        }
    };
    let mut out = (parts.status, Json(claude)).into_response();
    out.headers_mut().extend(parts.headers);
    out
}

// ---------------------------------------------------------------------------
// POST /v1/responses/compact
// ---------------------------------------------------------------------------

/// OPTIONS handler — `api/v1/responses/compact/route.js` (GET, POST, OPTIONS).
pub async fn responses_compact_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    if let Some(map) = openproxy_http_api::v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors(map));
    }
    resp
}

/// POST /v1/responses/compact — the oracle sets `body._compact = true`
/// and reuses the chat pipeline (`handleChat`). This handler does the
/// same through the server's `v1_post_chat`. The Codex executor
/// port consumes the flag (delete it, append `/compact` to the
/// upstream URL; see module docs).
pub async fn responses_compact_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(mut body): Json<Value>,
) -> Response {
    if let Some(obj) = body.as_object_mut() {
        obj.insert("_compact".to_string(), Value::Bool(true));
    }
    crate::v1_post_chat(axum::extract::State(state), headers, uri, Json(body)).await
}

// ---------------------------------------------------------------------------
// Incremental SSE line transform (OpenAI SSE -> Claude / Gemini SSE)
// ---------------------------------------------------------------------------

/// Transform an SSE response body line-by-line without buffering the
/// whole stream: `on_line` maps each complete line to output text
/// (possibly empty), `on_finish` runs at stream end. A line over
/// [`openproxy_core::upstream_body::MAX_SSE_LINE_BYTES`] ends the
/// body with an error (after any output completed before it)
/// instead of accumulating without bound or truncating silently;
/// `on_finish` does not run in that case.
fn transform_sse_body(
    body: axum::body::Body,
    on_line: impl FnMut(&str) -> String + Send + 'static,
    on_finish: impl FnMut() -> String + Send + 'static,
) -> axum::body::Body {
    use futures_util::StreamExt;
    struct State {
        stream: std::pin::Pin<
            Box<dyn futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send>,
        >,
        buffer: SseLineBuffer,
        on_line: Box<dyn FnMut(&str) -> String + Send>,
        on_finish: Box<dyn FnMut() -> String + Send>,
        pending_out: String,
        pending_error: Option<String>,
        done: bool,
    }
    let state = State {
        stream: Box::pin(body.into_data_stream()),
        buffer: SseLineBuffer::new(),
        on_line: Box::new(on_line),
        on_finish: Box::new(on_finish),
        pending_out: String::new(),
        pending_error: None,
        done: false,
    };
    let out = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if !st.pending_out.is_empty() {
                let text = std::mem::take(&mut st.pending_out);
                return Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(text)), st));
            }
            if let Some(error) = st.pending_error.take() {
                st.done = true;
                return Some((
                    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
                    st,
                ));
            }
            if st.done {
                return None;
            }
            match st.stream.next().await {
                Some(Ok(bytes)) => {
                    let push = st.buffer.push(&String::from_utf8_lossy(&bytes));
                    for line in &push.lines {
                        let text = (st.on_line)(line.trim_end_matches(['\r', '\n']));
                        st.pending_out.push_str(&text);
                    }
                    if let Some(error) = push.error {
                        st.pending_error = Some(error.to_string());
                    }
                }
                Some(Err(_)) | None => {
                    st.done = true;
                    match st.buffer.finish() {
                        Ok(Some(rest)) => {
                            if !rest.trim().is_empty() {
                                let text = (st.on_line)(rest.trim());
                                st.pending_out.push_str(&text);
                            }
                        }
                        Ok(None) => {}
                        Err(error) => st.pending_error = Some(error.to_string()),
                    }
                    if st.pending_error.is_none() {
                        let text = (st.on_finish)();
                        st.pending_out.push_str(&text);
                    }
                }
            }
        }
    });
    axum::body::Body::from_stream(out)
}

// ---------------------------------------------------------------------------
// /v1beta/models (Gemini compatibility)
// ---------------------------------------------------------------------------

/// OPTIONS /v1beta/models{/*path} — oracle route.js OPTIONS.
pub async fn v1beta_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    if let Some(map) = openproxy_gateway::v1beta_models_path::cors_headers().as_object() {
        resp.headers_mut().extend(cors(map));
    }
    resp
}

/// GET /v1beta/models — oracle `v1beta/models/route.js:21` over the
/// embedded catalog (Rust `PROVIDER_MODELS` equivalent).
pub async fn v1beta_models_get(headers: HeaderMap) -> Response {
    // ~321 KB pure function of the embedded catalog: serialize /
    // hash / compress once, serve ETag/304/gzip (see
    // `conditional_json`); identity bytes are unchanged.
    static BODY: std::sync::OnceLock<crate::conditional_json::ConditionalJsonBody> =
        std::sync::OnceLock::new();
    let mut resp = BODY
        .get_or_init(|| {
            let rows = openproxy_http_api::catalog::ai_models();
            let body = openproxy_gateway::v1beta_models::models_list_body(&rows);
            crate::conditional_json::ConditionalJsonBody::from_vec(
                serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec()),
                crate::conditional_json::VARY_API_KEY,
            )
            .expose_validators()
        })
        .respond(&headers);
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

/// POST /v1beta/models/{*path} — `:generateContent` /
/// `:streamGenerateContent`.
/// Path forms: `{model}:action`, `{provider}/{model}:action`.
/// Gemini-native TTS requests forward directly to Google with the
/// gemini connection credential (`forwardGeminiNativeRequest`);
/// everything else converts to the internal chat body
/// (`convertGeminiToInternal`), runs `v1_post_chat`, and translates
/// back (JSON via `convertOpenAIResponseToGemini`, SSE via
/// `transformOpenAISSEToGeminiSSE`).
pub async fn v1beta_models_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    axum::extract::Path(path): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let segments: Vec<String> = path.split('/').map(str::to_string).collect();
    let (model, action, stream) = openproxy_gateway::v1beta_models_path::parse_path(&segments);

    if openproxy_gateway::v1beta_models_path::is_gemini_native_tts_request(&model, &body) {
        return v1beta_native_forward(&state, &headers, &model, &action, &query, body).await;
    }

    // Chat-pipeline model: provider/model as given; bare or models/*
    // defaults to the gemini provider (oracle handleChat resolves
    // bare Gemini ids against the catalog).
    let chat_model = if model.contains('/') && !model.starts_with("models/") {
        model.clone()
    } else {
        format!(
            "gemini/{}",
            openproxy_gateway::v1beta_models_path::normalize_native_model(&model)
        )
    };
    let internal = openproxy_gateway::v1beta_models_path::convert_gemini_to_internal(
        &body,
        &chat_model,
        stream,
    );
    let resp = crate::v1_post_chat(axum::extract::State(state), headers, uri, Json(internal)).await;
    if !resp.status().is_success() {
        return resp; // oracle: upstream error passes through
    }
    if stream {
        let model_for_stream = model.clone();
        let transformed = transform_sse_body(
            resp.into_body(),
            move |line| {
                let Some(data) = line.trim().strip_prefix("data:") else {
                    return String::new();
                };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    return String::new();
                }
                match serde_json::from_str::<Value>(data) {
                    Ok(chunk) => {
                        openproxy_gateway::v1beta_models_path::openai_chunk_to_gemini_chunk(
                            &chunk,
                            &model_for_stream,
                        )
                        .map(|g| format!("data: {g}\r\n\r\n"))
                        .unwrap_or_default()
                    }
                    Err(_) => String::new(),
                }
            },
            String::new, // Gemini SSE ends by stream close
        );
        let mut out = (StatusCode::OK, transformed).into_response();
        out.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        out.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        );
        out.headers_mut().insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        return out;
    }
    let bytes = match axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return crate::v1_chat_error(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            return crate::v1_chat_error(
                StatusCode::BAD_GATEWAY,
                "Upstream returned a non-JSON response",
            );
        }
    };
    // convertOpenAIResponseToGemini: candidates/error pass through.
    let gemini = if payload.get("candidates").is_some()
        || payload.get("error").is_some()
        || payload.get("choices").is_none()
    {
        payload
    } else {
        openproxy_gateway::v1beta_models_path::gemini_response(&payload, &model)
    };
    let mut out = Json(gemini).into_response();
    out.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    out
}

/// Gemini-native forwarding (`forwardGeminiNativeRequest`,
/// route.js:239-373): direct POST to
/// `generativelanguage.googleapis.com/v1beta/models/{model}{action}`
/// with a gemini connection's `x-goog-api-key` (or Bearer access
/// token), query params forwarded except `key`, 45s timeout
/// (`GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS`, env-overridable). Account
/// fallback loop: on upstream/network failure, advance to the next
/// active gemini connection while `markAccountUnavailable`'s
/// credential-fault verdict (`native_tts_fallback_decision`) says
/// fall back; request-scoped errors return as-is. Connection
/// `providerSpecificData.baseUrl` overrides the native base (tests /
/// private endpoints).
async fn v1beta_native_forward(
    state: &AppState,
    headers: &HeaderMap,
    model: &str,
    action: &str,
    query: &std::collections::HashMap<String, String>,
    body: Value,
) -> Response {
    let model_id = openproxy_gateway::v1beta_models_path::normalize_native_model(model);
    if !openproxy_gateway::v1beta_models_path::is_valid_native_model(&model_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "Invalid model"}})),
        )
            .into_response();
    }
    // Oracle [...path]/route.js:248-251: enforceKeyAccessResolved
    // on ("gemini", modelId) before any credential lookup.
    if let Some(denied) = crate::key_access::enforce_key_access_resolved(
        &state.store,
        headers,
        query.get("key").map(String::as_str),
        model,
        Some("gemini"),
        Some(&model_id),
    ) {
        return denied;
    }
    if active_connections(&state.store, "gemini").is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": "No active credentials for provider: gemini"}})),
        )
            .into_response();
    }
    let timeout_ms = std::env::var("GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(openproxy_gateway::v1beta_models_path::GEMINI_NATIVE_TTS_TIMEOUT_MS);
    let query_pairs: Vec<(String, String)> =
        query.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<StatusCode> = None;
    let mut exclude_ids: Vec<String> = Vec::new();
    loop {
        // Lock-aware selection (model-scoped locks), excluding
        // accounts already tried in this request.
        let conn = match crate::select_active_connection_excluding(
            &state.store,
            "gemini",
            Some(&model_id),
            &exclude_ids,
        ) {
            Ok(conn) => conn,
            Err(_) => break,
        };
        let conn = &conn;
        let api_key = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let access_token = conn
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some((auth_name, auth_value)) =
            openproxy_gateway::v1beta_models_path::native_tts_auth_header(api_key, access_token)
        else {
            // Oracle: selected credential without auth material is a
            // hard 404, not a fallback trigger.
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"message": "No Gemini API key configured"}})),
            )
                .into_response();
        };
        let base = connection_base_url(conn).unwrap_or_else(|| {
            openproxy_gateway::v1beta_models_path::GEMINI_NATIVE_BASE_URL.to_string()
        });
        let url = openproxy_gateway::v1beta_models_path::build_native_url(
            &base,
            &model_id,
            action,
            &query_pairs,
        );
        let client = match reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(timeout_ms))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                return crate::v1_chat_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
            }
        };
        match client
            .post(&url)
            .header(auth_name, &auth_value)
            .json(&body)
            .send()
            .await
        {
            Ok(upstream) if upstream.status().is_success() => {
                let status = StatusCode::from_u16(upstream.status().as_u16())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                crate::record_account_outcome_for(
                    &state.store,
                    "gemini",
                    Some(&model_id),
                    Some(conn),
                    status.as_u16(),
                    "",
                );
                let content_type = upstream
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let mut out = (
                    status,
                    axum::body::Body::from_stream(upstream.bytes_stream()),
                )
                    .into_response();
                if let Ok(v) = HeaderValue::from_str(&content_type) {
                    out.headers_mut()
                        .insert(axum::http::header::CONTENT_TYPE, v);
                }
                out.headers_mut().insert(
                    axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    HeaderValue::from_static("*"),
                );
                return out;
            }
            Ok(upstream) => {
                let status = StatusCode::from_u16(upstream.status().as_u16())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                let content_type = upstream
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let error_text = read_text_capped(upstream, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .unwrap_or_default();
                let should_fallback = crate::record_account_outcome_for(
                    &state.store,
                    "gemini",
                    Some(&model_id),
                    Some(conn),
                    status.as_u16(),
                    &error_text,
                );
                if should_fallback {
                    if let Some(id) = conn.get("id").and_then(Value::as_str) {
                        if !exclude_ids.iter().any(|e| e == id) && exclude_ids.len() < 128 {
                            exclude_ids.push(id.to_string());
                            last_error = Some(error_text);
                            last_status = Some(status);
                            continue;
                        }
                    }
                }
                let mut out = (status, error_text).into_response();
                if let Ok(v) = HeaderValue::from_str(&content_type) {
                    out.headers_mut()
                        .insert(axum::http::header::CONTENT_TYPE, v);
                }
                out.headers_mut().insert(
                    axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    HeaderValue::from_static("*"),
                );
                return out;
            }
            Err(e) => {
                // Oracle: timeout -> 504, other fetch failure -> 502,
                // both through markAccountUnavailable fallback.
                let status = if e.is_timeout() {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::BAD_GATEWAY
                };
                let error_text = e.to_string();
                let should_fallback = crate::record_account_outcome_for(
                    &state.store,
                    "gemini",
                    Some(&model_id),
                    Some(conn),
                    status.as_u16(),
                    &error_text,
                );
                if should_fallback {
                    if let Some(id) = conn.get("id").and_then(Value::as_str) {
                        if !exclude_ids.iter().any(|e| e == id) && exclude_ids.len() < 128 {
                            exclude_ids.push(id.to_string());
                            last_error = Some(error_text);
                            last_status = Some(status);
                            continue;
                        }
                    }
                }
                return (status, Json(json!({"error": {"message": error_text}}))).into_response();
            }
        }
    }
    // All accounts exhausted via fallback (oracle loop exit).
    (
        last_status.unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        Json(json!({"error": {"message": last_error.unwrap_or_else(|| {
            "No active credentials for provider: gemini".to_string()
        })}})),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Pure-helper unit tests (run once the coordinator registers this
// module in lib.rs; the http-api/gateway cores have their own tests).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// POST /v1/messages/count_tokens
// ---------------------------------------------------------------------------

fn count_tokens_cors(resp: &mut Response) {
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, OPTIONS"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
}

/// OPTIONS — oracle `api/v1/messages/count_tokens/route.js:4-15`.
pub async fn count_tokens_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    count_tokens_cors(&mut resp);
    resp
}

/// POST /v1/messages/count_tokens — local estimation only, no
/// upstream forward and no key-access gate in the oracle
/// (count_tokens/route.js:24-44: parse JSON, `estimateAnthropicInputTokens`,
/// return `{input_tokens}`; invalid JSON → 400 `{error: "Invalid
/// JSON body"}`). The estimator is the ported count-tokens crate
/// (`openproxy_usage::tokens`, ceil(utf16 chars/4) over
/// system/tools/messages). Guard auth (`/v1` public LLM API) still
/// applies at the router layer, as in the oracle.
pub async fn count_tokens_post(req: axum::http::Request<axum::body::Body>) -> Response {
    let bytes = match axum::body::to_bytes(req.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            let mut resp = (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Invalid JSON body"})),
            )
                .into_response();
            count_tokens_cors(&mut resp);
            return resp;
        }
    };
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            let mut resp = (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Invalid JSON body"})),
            )
                .into_response();
            count_tokens_cors(&mut resp);
            return resp;
        }
    };
    match openproxy_usage::tokens::estimate_anthropic_input_tokens(&body) {
        Ok(input_tokens) => {
            let mut resp = Json(json!({ "input_tokens": input_tokens })).into_response();
            count_tokens_cors(&mut resp);
            resp
        }
        // Oracle: the estimator throws (null body) uncaught → 500.
        Err(e) => {
            let mut resp =
                (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
            count_tokens_cors(&mut resp);
            resp
        }
    }
}

// ---------------------------------------------------------------------------
// GET /v1/audio/voices
// ---------------------------------------------------------------------------

/// OPTIONS — oracle `api/v1/audio/voices/route.js:14-18`.
pub async fn audio_voices_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, OPTIONS"),
    );
    resp
}

fn voices_error(status: StatusCode, message: &str) -> Response {
    let mut resp = (
        status,
        Json(json!({"error": {"message": message, "type": "server_error"}})),
    )
        .into_response();
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

/// GET /v1/audio/voices?provider={p}[&lang=xx] — oracle
/// `api/v1/audio/voices/route.js:20-75`, plus the OpenProxy
/// extension `nlpcloud` (deployment provider with a vendor speech
/// API; static `woman`/`man` voices, English only — see
/// `docs/migration/deployment-audio-evidence.md`). Provider must
/// be one of elevenlabs/deepgram/inworld/edge-tts/local-device/
/// nlpcloud (else 400 `invalid_request_error`); no key-access
/// gate in the oracle (the
/// guard's `/v1` API-key auth is the only gate, route.js:42-44
/// comment). edge-tts/local-device reuse the internal
/// `listTtsVoices` service directly; the other three go through
/// the internal dashboard voices handlers (the oracle self-fetches
/// them; in-process calls are the same handlers). Output is the
/// OpenAI-style list with `model: "{alias}/{voiceId}"` ready for
/// `/v1/audio/speech` (route.js:61-68).
pub async fn audio_voices_get(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let provider = query.get("provider").map(String::as_str).unwrap_or("");
    let lang = query.get("lang").cloned().filter(|l| !l.is_empty());
    const PROVIDERS: [&str; 6] = [
        "elevenlabs",
        "deepgram",
        "inworld",
        "edge-tts",
        "local-device",
        "nlpcloud",
    ];
    if !PROVIDERS.contains(&provider) {
        let mut resp = (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {
                "message": format!("provider must be one of: {}", PROVIDERS.join(", ")),
                "type": "invalid_request_error",
            }})),
        )
            .into_response();
        resp.headers_mut().insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        return resp;
    }

    // nlpcloud has no upstream voices endpoint; the vendor pair is
    // static (`deployment_voices`). `model` names the speech model
    // (the voice travels in the speech body's `voice` field, not
    // the model id — `nlpcloud/woman` would resolve model `woman`
    // upstream). English only: a non-`en` lang filter yields [].
    if provider == "nlpcloud" {
        let data_out: Vec<Value> =
            openproxy_providers::executors_deployment::deployment_voices("nlpcloud")
                .iter()
                .filter(|_| lang.as_deref().is_none_or(|l| l == "en"))
                .map(|voice| {
                    json!({
                        "id": voice,
                        "name": voice,
                        "lang": "en",
                        "gender": if *voice == "woman" { "female" } else { "male" },
                        "model": "nlpcloud/speech-t5",
                    })
                })
                .collect();
        let mut resp = Json(json!({ "object": "list", "data": data_out })).into_response();
        resp.headers_mut().insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        return resp;
    }

    let internal = match provider {
        "edge-tts" | "local-device" => {
            crate::missing_api_routes::tts_voices_get(
                axum::extract::State(state),
                axum::extract::Query(crate::missing_api_routes::TtsVoicesQuery {
                    provider: Some(provider.to_string()),
                    lang: lang.clone(),
                    api_key: None,
                }),
            )
            .await
        }
        "elevenlabs" => {
            crate::missing_api_routes::tts_elevenlabs_voices_get(
                axum::extract::State(state),
                axum::extract::Query(crate::missing_api_routes::TtsProviderVoicesQuery {
                    lang: lang.clone(),
                }),
            )
            .await
        }
        "deepgram" => {
            crate::missing_api_routes::tts_deepgram_voices_get(
                axum::extract::State(state),
                axum::extract::Query(crate::missing_api_routes::TtsProviderVoicesQuery {
                    lang: lang.clone(),
                }),
            )
            .await
        }
        _ => {
            crate::missing_api_routes::tts_inworld_voices_get(
                axum::extract::State(state),
                axum::extract::Query(crate::missing_api_routes::TtsProviderVoicesQuery {
                    lang: lang.clone(),
                }),
            )
            .await
        }
    };
    let status = internal.status();
    let bytes = match axum::body::to_bytes(internal.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return voices_error(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !status.is_success() || data.get("error").is_some() {
        // Oracle route.js:48-55: upstream status + message; the
        // edge/local direct-service path throws into the catch →
        // 502 (route.js:70-74).
        let message = data
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Upstream {}", status.as_u16()));
        let out_status = if matches!(provider, "edge-tts" | "local-device") {
            StatusCode::BAD_GATEWAY
        } else {
            status
        };
        return voices_error(out_status, &message);
    }

    // Internal shape: {voices} with lang filter, else {byLang, languages}.
    let raw_voices: Vec<Value> = if lang.is_some() {
        data.get("voices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    } else {
        data.get("byLang")
            .and_then(Value::as_object)
            .map(|by_lang| {
                by_lang
                    .values()
                    .flat_map(|entry| {
                        entry
                            .get("voices")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let alias = openproxy_core::constants::get_provider_alias_value(json!(provider))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| provider.to_string());
    let data_out: Vec<Value> = raw_voices
        .iter()
        .map(|v| {
            let id = v.get("id").cloned().unwrap_or(Value::Null);
            json!({
                "id": id,
                "name": v.get("name").cloned().unwrap_or(Value::Null),
                "lang": v.get("lang").and_then(Value::as_str).unwrap_or(""),
                "gender": v.get("gender").and_then(Value::as_str).unwrap_or(""),
                "model": format!("{alias}/{}", id.as_str().unwrap_or_default()),
            })
        })
        .collect();
    let mut resp = Json(json!({ "object": "list", "data": data_out })).into_response();
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

// ---------------------------------------------------------------------------
// POST /v1/api/chat (Ollama-compatible)
// ---------------------------------------------------------------------------

/// OPTIONS — oracle `api/v1/api/chat/route.js:14-23`.
pub async fn api_chat_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
    resp
}

/// One OpenAI SSE chunk → Ollama NDJSON lines, port of
/// `open-sse/utils/ollamaTransform.js:6-66` transform step
/// (content lines, tool_calls accumulation flushed on
/// finish_reason tool_calls/stop, `[DONE]` → done line; the
/// stream flush adds a final done line, as the oracle does).
struct OllamaTransform {
    model: String,
    pending_tool_calls: std::collections::BTreeMap<i64, Value>,
}

impl OllamaTransform {
    fn line(&self, message: Value, done: bool) -> String {
        format!(
            "{}\n",
            json!({ "model": self.model, "message": message, "done": done })
        )
    }

    fn done_line(&self) -> String {
        self.line(json!({"role": "assistant", "content": ""}), true)
    }

    fn on_sse_line(&mut self, line: &str) -> String {
        let Some(data) = line.trim().strip_prefix("data:") else {
            return String::new();
        };
        let data = data.trim();
        if data == "[DONE]" {
            return self.done_line();
        }
        let Ok(parsed) = serde_json::from_str::<Value>(data) else {
            return String::new();
        };
        let choice = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let delta = choice.get("delta").cloned().unwrap_or_else(|| json!({}));
        let content = delta.get("content").and_then(Value::as_str).unwrap_or("");
        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tool_calls {
                let idx = tc.get("index").and_then(Value::as_i64).unwrap_or(0);
                let entry = self
                    .pending_tool_calls
                    .entry(idx)
                    .or_insert_with(|| json!({"name": "", "arguments": ""}));
                if let Some(name) = tc.pointer("/function/name").and_then(Value::as_str) {
                    let cur = entry["name"].as_str().unwrap_or_default().to_string();
                    entry["name"] = json!(format!("{cur}{name}"));
                }
                if let Some(args) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                    let cur = entry["arguments"].as_str().unwrap_or_default().to_string();
                    entry["arguments"] = json!(format!("{cur}{args}"));
                }
            }
        }
        let mut out = String::new();
        if !content.is_empty() {
            out.push_str(&self.line(json!({"role": "assistant", "content": content}), false));
        }
        let finish = choice.get("finish_reason").and_then(Value::as_str);
        if finish == Some("tool_calls") || finish == Some("stop") {
            if !self.pending_tool_calls.is_empty() {
                let formatted: Vec<Value> = self
                    .pending_tool_calls
                    .values()
                    .map(|tc| {
                        let args: Value = serde_json::from_str(
                            tc.get("arguments").and_then(Value::as_str).unwrap_or("{}"),
                        )
                        .unwrap_or_else(|_| json!({}));
                        json!({"function": {"name": tc.get("name").cloned().unwrap_or(Value::Null), "arguments": args}})
                    })
                    .collect();
                self.pending_tool_calls.clear();
                out.push_str(&self.line(
                    json!({"role": "assistant", "content": "", "tool_calls": formatted}),
                    true,
                ));
            } else if finish == Some("stop") {
                out.push_str(&self.done_line());
            }
        }
        out
    }
}

/// POST /v1/api/chat — Ollama-compatible chat: oracle
/// `api/v1/api/chat/route.js:25-39` runs `handleChat` (so guard
/// auth + per-key access enforcement apply exactly as chat,
/// chat.js:78-100) and pipes the OpenAI SSE through
/// `transformToOllama` as NDJSON. `model` defaults to `llama3.2`
/// for the transform label. Deviations, documented: an error
/// response from the chat pipeline is returned as-is instead of
/// being flattened to a 200 NDJSON done line (preserves 401/403
/// key-access semantics); a missing `stream` defaults to true
/// (Ollama API default) and explicit `stream:false` converts the
/// JSON completion to one NDJSON line instead of dropping its
/// content as the oracle transform does.
pub async fn api_chat_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(mut body): Json<Value>,
) -> Response {
    let model_name = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("llama3.2")
        .to_string();
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(true);
    if let Some(obj) = body.as_object_mut() {
        obj.insert("stream".to_string(), Value::Bool(stream));
    }
    let resp = crate::v1_post_chat(axum::extract::State(state), headers, uri, Json(body)).await;
    if !resp.status().is_success() {
        return resp;
    }
    if stream {
        let transform = std::sync::Arc::new(std::sync::Mutex::new(OllamaTransform {
            model: model_name.clone(),
            pending_tool_calls: std::collections::BTreeMap::new(),
        }));
        let tr_line = transform.clone();
        let transformed = transform_sse_body(
            resp.into_body(),
            move |line| {
                tr_line
                    .lock()
                    .map(|mut t| t.on_sse_line(line))
                    .unwrap_or_default()
            },
            move || transform.lock().map(|t| t.done_line()).unwrap_or_default(),
        );
        let mut out = (StatusCode::OK, transformed).into_response();
        out.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-ndjson"),
        );
        out.headers_mut().insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        return out;
    }
    let bytes = match axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return crate::v1_chat_error(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let message = payload
        .pointer("/choices/0/message")
        .cloned()
        .unwrap_or_else(|| json!({"role": "assistant", "content": ""}));
    let transform = OllamaTransform {
        model: model_name,
        pending_tool_calls: std::collections::BTreeMap::new(),
    };
    let mut out = (StatusCode::OK, transform.line(message, true)).into_response();
    out.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    out.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    out
}

// ---------------------------------------------------------------------------
// Deployment-provider audio (nlpcloud speech / transcriptions)
// ---------------------------------------------------------------------------
//
// Server wiring for the provider-side plans in
// `openproxy_providers::executors_deployment` (evidence:
// `docs/migration/deployment-audio-evidence.md`). Only `nlpcloud`
// has a vendor audio API; the other deployment providers
// (completions/enally/modal/predibase) are chat-only and keep the
// precise 501 in `lib.rs`. These attempt functions live here
// because `lib.rs` owns the rotation driver; it calls them from
// `v1_audio_speech_attempt` / `v1_audio_transcriptions_attempt`
// (deployment-audio targets resolve there instead of hitting the
// deployment-501 branch) and wraps the outcome in
// `ChatAttempt::from_response`.
// The connection `providerSpecificData.baseUrl` override is the
// loopback-mock seam (`nlpcloud_host` in the provider crate).

/// One deployment-audio attempt's outcome, shaped for the
/// `lib.rs` rotation driver: `ChatAttempt::from_response(response,
/// should_fallback, error)`. `should_fallback` is the
/// `record_account_outcome_for` verdict (already recorded here,
/// mirroring the other audio attempts); local validation /
/// translation failures carry `false` (member-fallback only).
pub struct DeploymentAudioOutcome {
    pub response: Response,
    pub should_fallback: bool,
    pub error: String,
}

fn audio_local_error(status: StatusCode, message: &str) -> DeploymentAudioOutcome {
    DeploymentAudioOutcome {
        response: crate::v1_chat_error(status, message),
        should_fallback: false,
        error: message.to_string(),
    }
}

fn audio_cors(resp: &mut Response) {
    if let Some(map) = openproxy_http_api::v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors(map));
    }
}

fn deployment_credentials(api_key: &str, connection: Option<&Value>) -> Value {
    json!({
        "apiKey": api_key,
        "providerSpecificData": connection
            .and_then(|c| c.get("providerSpecificData"))
            .cloned()
            .unwrap_or_else(|| json!({})),
    })
}

/// POST a deployment plan and return `(status, payload, raw_text)`,
/// recording the account outcome for transport failures and
/// upstream statuses exactly like `v1_post_chat_deployment`:
/// network error → recorded 502 outcome; non-JSON 2xx → local 502;
/// non-2xx → upstream payload/status with the fallback verdict.
async fn deployment_audio_post(
    state: &AppState,
    provider: &str,
    model: &str,
    connection: Option<&Value>,
    plan: &openproxy_providers::executors_deployment::ChatRequestPlan,
    timeout_secs: u64,
) -> Result<(StatusCode, Value), DeploymentAudioOutcome> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| audio_local_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    let mut request = client.post(&plan.url).json(&plan.body);
    for (name, value) in &plan.headers {
        request = request.header(name, value);
    }
    let upstream = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = crate::record_account_outcome_for(
                &state.store,
                provider,
                Some(model),
                connection,
                502,
                &error,
            );
            return Err(DeploymentAudioOutcome {
                response: crate::v1_chat_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("Upstream request failed: {e}"),
                ),
                should_fallback,
                error,
            });
        }
    };
    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    let text = match read_text_capped(upstream, MAX_UPSTREAM_MEDIA_BYTES).await {
        Ok(t) => t,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = crate::record_account_outcome_for(
                &state.store,
                provider,
                Some(model),
                connection,
                502,
                &error,
            );
            return Err(DeploymentAudioOutcome {
                response: crate::v1_chat_error(StatusCode::BAD_GATEWAY, &error),
                should_fallback,
                error,
            });
        }
    };
    let payload: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => {
            if (200..300).contains(&status_code) {
                return Err(audio_local_error(
                    StatusCode::BAD_GATEWAY,
                    "Upstream returned a non-JSON response",
                ));
            }
            json!({"error": text.clone()})
        }
    };
    let should_fallback = crate::record_account_outcome_for(
        &state.store,
        provider,
        Some(model),
        connection,
        status_code,
        &text,
    );
    if !(200..300).contains(&status_code) {
        let mut resp = (status, Json(payload)).into_response();
        audio_cors(&mut resp);
        return Err(DeploymentAudioOutcome {
            response: resp,
            should_fallback,
            error: text,
        });
    }
    Ok((status, payload))
}

/// `scheme://host[:port]` origin of a URL, for the speech-audio
/// fetch guard below.
fn url_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    if authority.is_empty() {
        return None;
    }
    Some(format!(
        "{}://{}",
        scheme.to_lowercase(),
        authority.to_lowercase()
    ))
}

/// Fetch synthesized audio from an upstream-returned URL. The URL
/// comes from the vendor reply, so it is only fetched when it is
/// same-origin with the (admin-configured) plan URL — loopback
/// mocks and a vendor-hosted file, redirects not followed — or a
/// public URL fetched resolve-validate-pinned per redirect hop;
/// a vendor reply pointing at an internal address (or a public
/// name resolving/redirecting to one) is a 502, never fetched.
/// The literal-only `assert_public_url` check this replaced left
/// DNS rebinding open: the plain client re-resolved at connect.
async fn fetch_speech_audio(
    plan_url: &str,
    audio_url: &str,
) -> Result<(Vec<u8>, String), DeploymentAudioOutcome> {
    let same_origin =
        url_origin(plan_url).is_some() && url_origin(plan_url) == url_origin(audio_url);
    if !same_origin && assert_public_url(audio_url).is_err() {
        return Err(audio_local_error(
            StatusCode::BAD_GATEWAY,
            "nlpcloud speech reply audio URL is not a public or same-origin URL",
        ));
    }
    let upstream = if same_origin {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| audio_local_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
        client.get(audio_url).send().await.map_err(|e| {
            audio_local_error(
                StatusCode::BAD_GATEWAY,
                &format!("Upstream audio fetch failed: {e}"),
            )
        })?
    } else {
        send_pinned_public(
            "GET",
            audio_url,
            &[],
            None,
            std::time::Duration::from_secs(120),
        )
        .await
        .map_err(|e| {
            audio_local_error(
                StatusCode::BAD_GATEWAY,
                &format!("Upstream audio fetch failed: {e}"),
            )
        })?
    };
    if !upstream.status().is_success() {
        return Err(audio_local_error(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Upstream audio fetch returned {}",
                upstream.status().as_u16()
            ),
        ));
    }
    let content_type = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = read_body_capped(upstream, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .map_err(|e| audio_local_error(StatusCode::BAD_GATEWAY, &e.to_string()))?;
    Ok((bytes.to_vec(), content_type))
}

/// One `/v1/audio/speech` attempt against a deployment provider
/// with a vendor audio API (today: nlpcloud `speech-t5`). `body`
/// is the client OpenAI-shaped body (`input`, optional `voice`
/// `woman`/`man`, optional `response_format` for the base64
/// reply's content type). Build errors (bad voice/input/key) are
/// 400; reply-translation errors are 502 — the vendor speech
/// reply field name is undocumented, so an unrecognized reply is
/// an honest 502, never fabricated audio.
pub async fn deployment_speech_attempt(
    state: &AppState,
    provider: &str,
    model: &str,
    api_key: &str,
    connection: Option<&Value>,
    body: &Value,
) -> DeploymentAudioOutcome {
    use base64::Engine as _;
    let credentials = deployment_credentials(api_key, connection);
    let plan = match openproxy_providers::executors_deployment::build_speech_request(
        provider,
        model,
        body,
        &credentials,
    ) {
        Ok(plan) => plan,
        Err(e) => return audio_local_error(StatusCode::BAD_REQUEST, &e),
    };
    let (_status, payload) =
        match deployment_audio_post(state, provider, model, connection, &plan, 120).await {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };
    let audio = match openproxy_providers::executors_deployment::translate_speech_response(
        provider, &payload,
    ) {
        Ok(audio) => audio,
        Err(e) => return audio_local_error(StatusCode::BAD_GATEWAY, &e),
    };
    let (bytes, content_type) = match audio {
        openproxy_providers::executors_deployment::SpeechAudio::Url(url) => {
            match fetch_speech_audio(&plan.url, &url).await {
                Ok(v) => v,
                Err(outcome) => return outcome,
            }
        }
        openproxy_providers::executors_deployment::SpeechAudio::Base64(data) => {
            let encoded = data
                .trim()
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(',').map(|(_, b64)| b64))
                .unwrap_or(data.trim());
            let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded) {
                Ok(b) if !b.is_empty() => b,
                _ => {
                    return audio_local_error(
                        StatusCode::BAD_GATEWAY,
                        "nlpcloud speech reply audio field is not valid base64",
                    );
                }
            };
            // No upstream content type on this branch: honor the
            // client's requested response_format when it names a
            // known audio type, else octet-stream (never guess).
            let content_type = match body.get("response_format").and_then(Value::as_str) {
                Some("mp3") => "audio/mpeg",
                Some("opus") => "audio/opus",
                Some("aac") => "audio/aac",
                Some("flac") => "audio/flac",
                Some("wav") => "audio/wav",
                Some("pcm") => "audio/pcm",
                _ => "application/octet-stream",
            }
            .to_string();
            (bytes, content_type)
        }
    };
    let mut resp = (StatusCode::OK, axum::body::Body::from(bytes)).into_response();
    if let Ok(ct) = HeaderValue::from_str(&content_type) {
        resp.headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, ct);
    }
    audio_cors(&mut resp);
    DeploymentAudioOutcome {
        response: resp,
        should_fallback: false,
        error: String::new(),
    }
}

/// Byte-level multipart part extraction: returns `(file_bytes,
/// language, response_format)` for the named text/file fields.
/// Binary-safe (the file part is never lossy-decoded); the part
/// content excludes the CRLF preceding the next boundary.
fn multipart_audio_fields(
    bytes: &[u8],
    content_type: &str,
) -> (Option<Vec<u8>>, Option<String>, Option<String>) {
    let Some(boundary) = content_type
        .split("boundary=")
        .nth(1)
        .map(|b| b.trim().trim_matches('"').to_string())
        .filter(|b| !b.is_empty())
    else {
        return (None, None, None);
    };
    let delimiter = format!("--{boundary}").into_bytes();
    let mut file: Option<Vec<u8>> = None;
    let mut language: Option<String> = None;
    let mut response_format: Option<String> = None;
    let mut pos = 0usize;
    while let Some(rel) = bytes[pos..]
        .windows(delimiter.len())
        .position(|w| w == delimiter.as_slice())
    {
        let part_start = pos + rel + delimiter.len();
        // Closing delimiter `--boundary--`.
        if bytes[part_start..].starts_with(b"--") {
            break;
        }
        let Some(header_rel) = bytes[part_start..]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4))
            .or_else(|| {
                bytes[part_start..]
                    .windows(2)
                    .position(|w| w == b"\n\n")
                    .map(|p| (p, 2))
            })
        else {
            break;
        };
        let headers =
            String::from_utf8_lossy(&bytes[part_start..part_start + header_rel.0]).into_owned();
        let content_start = part_start + header_rel.0 + header_rel.1;
        // Content runs to the CRLF (or LF) before the next delimiter.
        let next_rel = bytes[content_start..]
            .windows(delimiter.len())
            .position(|w| w == delimiter.as_slice());
        let Some(next_rel) = next_rel else { break };
        let mut content_end = content_start + next_rel;
        if content_end >= 2 && &bytes[content_end - 2..content_end] == b"\r\n" {
            content_end -= 2;
        } else if content_end >= 1 && bytes[content_end - 1] == b'\n' {
            content_end -= 1;
        }
        let content = &bytes[content_start..content_end];
        if headers.contains("name=\"file\"") {
            file = Some(content.to_vec());
        } else if headers.contains("name=\"language\"") {
            language = Some(String::from_utf8_lossy(content).trim().to_string());
        } else if headers.contains("name=\"response_format\"") {
            response_format = Some(String::from_utf8_lossy(content).trim().to_string());
        }
        pos = content_start + next_rel;
    }
    (file, language, response_format)
}

/// One `/v1/audio/transcriptions` attempt against a deployment
/// provider with a vendor audio API (today: nlpcloud `whisper`
/// ASR). The multipart `file` bytes are base64-encoded into the
/// vendor `encoded_file` field; `language` maps to
/// `input_language`. Reply is the OpenAI `{text, duration?,
/// language?, segments?}` shape, or plain text when the client
/// asked `response_format=text`.
pub async fn deployment_transcription_attempt(
    state: &AppState,
    provider: &str,
    model: &str,
    api_key: &str,
    connection: Option<&Value>,
    multipart_bytes: &[u8],
    content_type: &str,
) -> DeploymentAudioOutcome {
    use base64::Engine as _;
    let (file, language, response_format) = multipart_audio_fields(multipart_bytes, content_type);
    let Some(file) = file.filter(|f| !f.is_empty()) else {
        return audio_local_error(StatusCode::BAD_REQUEST, "Missing required field: file");
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(&file);
    let credentials = deployment_credentials(api_key, connection);
    let plan = match openproxy_providers::executors_deployment::build_transcription_request(
        provider,
        model,
        Some(&encoded),
        None,
        language.as_deref(),
        &credentials,
    ) {
        Ok(plan) => plan,
        Err(e) => return audio_local_error(StatusCode::BAD_REQUEST, &e),
    };
    let (status, payload) =
        match deployment_audio_post(state, provider, model, connection, &plan, 300).await {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };
    let translated =
        match openproxy_providers::executors_deployment::translate_transcription_response(
            provider, &payload,
        ) {
            Ok(v) => v,
            Err(e) => return audio_local_error(StatusCode::BAD_GATEWAY, &e),
        };
    let mut resp = if response_format.as_deref() == Some("text") {
        let text = translated
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut resp = (status, text).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        resp
    } else {
        (status, Json(translated)).into_response()
    };
    audio_cors(&mut resp);
    DeploymentAudioOutcome {
        response: resp,
        should_fallback: false,
        error: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_guard_blocks_private_targets() {
        assert!(assert_public_url("https://example.com/page").is_ok());
        assert!(assert_public_url("http://127.0.0.1:8080/x").is_err());
        assert!(assert_public_url("http://10.0.0.5/").is_err());
        assert!(assert_public_url("http://172.16.0.9/").is_err());
        assert!(assert_public_url("http://172.31.255.1/").is_err());
        assert!(assert_public_url("http://192.168.1.1/").is_err());
        assert!(assert_public_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(assert_public_url("http://localhost:3000/").is_err());
        assert!(assert_public_url("http://[::1]/").is_err());
        assert!(assert_public_url("ftp://example.com/").is_err());
        assert!(assert_public_url("not a url").is_err());
        assert!(assert_public_url("https://example.com:8443/a?b=c").is_ok());
    }

    #[tokio::test]
    async fn transform_sse_body_caps_oversize_line() {
        use openproxy_core::upstream_body::MAX_SSE_LINE_BYTES;
        // Under cap: lines + finish pass through unchanged.
        let body = transform_sse_body(
            axum::body::Body::from("data: a\n\ndata: b"),
            |line| format!("{line}\n"),
            || "data: [DONE]\n".to_string(),
        );
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            "data: a\n\ndata: b\ndata: [DONE]\n"
        );
        // Oversize newline-free line: body errors instead of
        // accumulating/truncating; on_finish does not run.
        let body = transform_sse_body(
            axum::body::Body::from(format!("data: a\n{}", "x".repeat(MAX_SSE_LINE_BYTES + 1))),
            |line| format!("{line}\n"),
            || "data: [DONE]\n".to_string(),
        );
        let err = axum::body::to_bytes(body, usize::MAX).await.unwrap_err();
        assert!(err.to_string().contains("stream line larger than"), "{err}");
    }

    #[test]
    fn fetch_data_shape_matches_oracle_build_data() {
        let data = build_fetch_data(
            "jina-reader",
            "https://example.com",
            Some("Title"),
            "markdown",
            "hello",
            None,
            Some(0.0),
            12,
            9,
        );
        assert_eq!(data["provider"], "jina-reader");
        assert_eq!(data["content"]["format"], "markdown");
        assert_eq!(data["content"]["length"], 5);
        assert_eq!(data["metrics"]["response_time_ms"], 12);
        assert_eq!(data["metadata"]["author"], Value::Null);
        assert_eq!(data["usage"]["fetch_cost_usd"], 0.0);
    }

    #[test]
    fn provider_input_mapping() {
        assert_eq!(provider_input_to_id("brave"), "brave-search");
        assert_eq!(provider_input_to_id("sping"), "serpingapi");
        assert_eq!(provider_input_to_id("serpingapi"), "serpingapi");
        assert_eq!(provider_input_to_id("tavily"), "tavily");
        assert_eq!(provider_input_to_id("tavily/model-x"), "tavily");
    }

    #[test]
    fn fetch_provider_table() {
        assert!(fetch_provider_config("jina-reader").is_some());
        assert!(fetch_provider_config("tavily").is_some());
        assert!(fetch_provider_config("exa").is_some());
        assert!(fetch_provider_config("firecrawl").is_some());
        assert!(fetch_provider_config("ollama").is_some());
        assert!(fetch_provider_config("tinyfish").is_some());
        assert!(fetch_provider_config("nope").is_none());
        assert_eq!(
            fetch_provider_config("tavily").unwrap().base_url,
            "https://api.tavily.com/extract"
        );
    }

    #[test]
    fn parse_jina_title_and_text() {
        let up = (
            200,
            "text/plain".to_string(),
            "Title: Hello World\n\n# Hello World\n\nbody text".to_string(),
        );
        let (title, text, _, _) = parse_fetch_upstream("jina-reader", "markdown", &up).unwrap();
        assert_eq!(title.as_deref(), Some("Hello World"));
        assert!(text.contains("body text"));
        let err_up = (502, "text/plain".to_string(), "boom".to_string());
        assert!(parse_fetch_upstream("tavily", "markdown", &err_up).is_err());
    }

    #[test]
    fn ssrf_guard_resolved_blocks_private_dns() {
        // Injected resolver seam: hostname resolving to loopback/private
        // is blocked even though the literal host looks public.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let blocked = rt.block_on(assert_public_url_resolved_with(
            "https://evil.example.com/x",
            |_host| async { Ok(vec!["127.0.0.1".parse().unwrap()]) },
        ));
        assert!(blocked.is_err(), "{blocked:?}");
        let blocked6 = rt.block_on(assert_public_url_resolved_with(
            "https://evil.example.com/x",
            |_host| async { Ok(vec!["fd00::1".parse().unwrap()]) },
        ));
        assert!(blocked6.is_err());
        let ok = rt.block_on(assert_public_url_resolved_with(
            "https://example.com/x",
            |_host| async { Ok(vec!["93.184.216.34".parse().unwrap()]) },
        ));
        assert!(ok.is_ok());
        // Resolution failure is not an SSRF signal (oracle).
        let ok = rt.block_on(assert_public_url_resolved_with(
            "https://nope.example.com/x",
            |_host| async { Err("nxdomain".to_string()) },
        ));
        assert!(ok.is_ok());
        // Literal checks: trailing dot, CGNAT, mapped v6, metadata.
        assert!(assert_public_url("http://localhost./").is_err());
        assert!(assert_public_url("http://100.64.1.1/").is_err());
        assert!(assert_public_url("http://[::ffff:127.0.0.1]/").is_err());
        assert!(assert_public_url("http://[fe80::1]/").is_err());
        assert!(assert_public_url("https://example.com./").is_ok());
    }

    #[test]
    fn parse_tinyfish_upstream() {
        let up = (200, "application/json".to_string(),
            r#"{"results":[{"title":"T","text":"hello","links":["https://a"],"author":"au","published_date":"2026-01-01","language":"en"}]}"#.to_string());
        let (title, text, links, meta) = parse_fetch_upstream("tinyfish", "markdown", &up).unwrap();
        assert_eq!(title.as_deref(), Some("T"));
        assert_eq!(text, "hello");
        assert_eq!(links.unwrap()[0], "https://a");
        assert_eq!(meta.unwrap()["author"], "au");
        let err_up = (
            200,
            "application/json".to_string(),
            r#"{"errors":[{"status":403,"error":"blocked"}]}"#.to_string(),
        );
        let (st, msg) = parse_fetch_upstream("tinyfish", "markdown", &err_up).unwrap_err();
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert!(msg.contains("blocked"), "{msg}");
    }

    #[test]
    fn ssrf_pinned_resolution_validates_all_ips() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // One private address in the answer blocks the whole name.
        let mixed = rt.block_on(resolve_pinned_target_with(
            "https://good.example.com/x",
            true,
            |_h, _p| async {
                Ok(vec![
                    "93.184.216.34".parse().unwrap(),
                    "10.0.0.1".parse().unwrap(),
                ])
            },
        ));
        assert!(mixed.is_err(), "{mixed:?}");
        // IPv4-mapped loopback via DNS is blocked.
        let mapped = rt.block_on(resolve_pinned_target_with(
            "https://evil.example.com/x",
            true,
            |_h, _p| async { Ok(vec!["::ffff:127.0.0.1".parse().unwrap()]) },
        ));
        assert!(mapped.is_err());
        // All-public answer pins exactly those addresses.
        let ok = rt
            .block_on(resolve_pinned_target_with(
                "https://example.com:8443/x",
                true,
                |_h, _p| async {
                    Ok(vec![
                        "93.184.216.34".parse().unwrap(),
                        "2606:2800:21f:cb07:6820:80da:af6b:8b2c".parse().unwrap(),
                    ])
                },
            ))
            .unwrap();
        assert_eq!(ok.host, "example.com");
        assert_eq!(ok.port, 8443);
        assert_eq!(ok.addrs.len(), 2);
        assert!(!ok.literal_ip);
        // Non-global ranges beyond the oracle set.
        for url in [
            "http://192.0.2.1/",
            "http://198.18.0.1/",
            "http://240.0.0.1/",
            "http://[2001:db8::1]/",
            "http://[fec0::1]/",
            "http://[64:ff9b:1::a00:1]/",
            "http://metadata.google.internal/",
        ] {
            assert!(assert_public_url(url).is_err(), "{url}");
        }
    }

    /// Spawn a one-shot raw HTTP fixture; returns (port, captured
    /// request receiver). Response is the given raw HTTP text.
    fn spawn_fixture(response: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, rx)
    }

    #[test]
    fn ssrf_pinned_connect_preserves_host() {
        // fixture.test does not resolve in DNS: a successful connect
        // proves the dial used the pinned IP, and the captured Host
        // header proves the original hostname was preserved.
        let (port, rx) = spawn_fixture(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello",
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let url = format!("http://fixture.test:{port}/page");
        let body = rt.block_on(async {
            let target = resolve_pinned_target_with(&url, false, |_h, _p| async {
                Ok(vec!["127.0.0.1".parse().unwrap()])
            })
            .await
            .unwrap();
            let resp =
                send_pinned_once(&target, "GET", &[], None, std::time::Duration::from_secs(5))
                    .await
                    .unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            resp.text().await.unwrap()
        });
        assert_eq!(body, "hello");
        let request = rx.recv().unwrap();
        assert!(
            request
                .to_lowercase()
                .contains(&format!("host: fixture.test:{port}")),
            "{request}"
        );
    }

    #[test]
    fn ssrf_redirect_to_private_is_blocked() {
        // Public-looking origin (fixture) 302s to a loopback literal:
        // the redirect hop must be re-validated and blocked before
        // connecting (fixture only ever sees the first request).
        let (port, _rx) = spawn_fixture(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:9/private\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let url = format!("http://fixture.test:{port}/start");
        let result = rt.block_on(send_pinned_loop(
            "GET",
            &url,
            &[],
            None,
            std::time::Duration::from_secs(5),
            false, // fixture origin is local by construction
            true,  // redirect hops fully enforced (production setting)
            |_h, _p| async { Ok(vec!["127.0.0.1".parse().unwrap()]) },
        ));
        let err = result.expect_err("redirect to private must block");
        assert!(err.contains("non-public"), "{err}");
        // DNS-rebinding variant: redirect host resolves private.
        let (port2, _rx2) = spawn_fixture(
            "HTTP/1.1 302 Found\r\nlocation: http://rebind.test/private\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        );
        let url2 = format!("http://fixture.test:{port2}/start");
        let result = rt.block_on(send_pinned_loop(
            "GET",
            &url2,
            &[],
            None,
            std::time::Duration::from_secs(5),
            false,
            true,
            |host, _p| async move {
                if host == "rebind.test" {
                    Ok(vec!["169.254.169.254".parse().unwrap()])
                } else {
                    Ok(vec!["127.0.0.1".parse().unwrap()])
                }
            },
        ));
        let err = result.expect_err("rebinding redirect must block");
        assert!(err.contains("internal host"), "{err}");
    }

    /// Multi-request mock upstream routing by path prefix; records
    /// request paths. Local fixture only, no external network.
    fn spawn_mock_router() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let hits2 = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let hits = hits2.clone();
                std::thread::spawn(move || {
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 8192];
                    loop {
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        let text = String::from_utf8_lossy(&raw);
                        if let Some(hend) = text.find("\r\n\r\n") {
                            let len = text[..hend]
                                .lines()
                                .find_map(|l| {
                                    l.to_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if raw.len() >= hend + 4 + len {
                                break;
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let path = text
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    hits.lock().unwrap().push(path.clone());
                    let (status, payload) = if path.starts_with("/tavily") {
                        (200, r#"{"results":[]}"#.to_string())
                    } else if path.starts_with("/exa") {
                        (
                            200,
                            r#"{"results":[{"title":"T","url":"https://example.com","text":"snip"}]}"#
                                .to_string(),
                        )
                    } else if path.starts_with("/serper-bad") {
                        (500, r#"{"error":"down"}"#.to_string())
                    } else if path.starts_with("/serper-good") {
                        (
                            200,
                            r#"{"organic":[{"title":"S","link":"https://example.org","snippet":"x"}]}"#
                                .to_string(),
                        )
                    } else if path.starts_with("/bad/") {
                        (429, r#"{"error":{"message":"quota"}}"#.to_string())
                    } else if path.starts_with("/good/") {
                        (
                            200,
                            r#"{"candidates":[{"content":{"parts":[{"inlineData":{"data":"AAAA"}}]}}]}"#
                                .to_string(),
                        )
                    } else {
                        (404, r#"{"error":"nf"}"#.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                });
            }
        });
        (port, hits)
    }

    #[test]
    fn search_combo_and_account_fallback_mocked() {
        let (port, hits) = spawn_mock_router();
        let td = std::env::temp_dir().join(format!("op-d3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let store = std::sync::Arc::new(
            openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap(),
        );
        let conn = |provider: &str, name: &str, base: String| {
            store
                .create_provider_connection(&json!({
                    "provider": provider, "authType": "apikey", "name": name,
                    "apiKey": "test-key", "isActive": true,
                    "providerSpecificData": {"baseUrl": base},
                }))
                .unwrap();
        };
        conn("tavily", "t1", format!("http://127.0.0.1:{port}/tavily"));
        conn("exa", "e1", format!("http://127.0.0.1:{port}/exa"));
        conn(
            "serper",
            "s-bad",
            format!("http://127.0.0.1:{port}/serper-bad"),
        );
        conn(
            "serper",
            "s-good",
            format!("http://127.0.0.1:{port}/serper-good"),
        );
        conn("gemini", "g-bad", format!("http://127.0.0.1:{port}/bad"));
        conn("gemini", "g-good", format!("http://127.0.0.1:{port}/good"));
        store
            .create_combo(
                "c1",
                "search-combo",
                Some("webSearch"),
                &json!(["tavily", "exa"]),
                "2026-01-01T00:00:00Z",
            )
            .unwrap();
        let state = AppState {
            store,
            data_dir: Some(td),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // Combo: tavily returns zero results -> exa serves.
            let resp = search_post(
                axum::extract::State(state.clone()),
                HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                Json(json!({"provider": "search-combo", "query": "hello"})),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["provider"], "exa", "{v}");
            assert_eq!(v["results"][0]["url"], "https://example.com");

            // Account fallback: first serper account 500s, second serves.
            let resp = search_post(
                axum::extract::State(state.clone()),
                HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                Json(json!({"provider": "serper", "query": "hello"})),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["provider"], "serper", "{v}");
            assert_eq!(v["results"][0]["url"], "https://example.org");

            // v1beta TTS: first gemini account 429s, second serves.
            let resp = v1beta_models_post(
                axum::extract::State(state.clone()),
                HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                axum::extract::Path("gemini-2.5-flash-preview-tts:generateContent".to_string()),
                axum::extract::Query(Default::default()),
                Json(json!({
                    "contents": [{"role": "user", "parts": [{"text": "say hi"}]}],
                    "generationConfig": {"responseModalities": ["AUDIO"]},
                })),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&bytes).contains("inlineData"));
        });
        let hits = hits.lock().unwrap();
        assert!(hits.iter().any(|h| h.starts_with("/tavily")), "{hits:?}");
        assert!(hits.iter().any(|h| h.starts_with("/exa")), "{hits:?}");
        assert!(hits.iter().any(|h| h.starts_with("/bad/")), "{hits:?}");
        assert!(hits.iter().any(|h| h.starts_with("/good/")), "{hits:?}");
    }
}
