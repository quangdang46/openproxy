//! Server wiring for the precise-501 transports
//! (`crates/providers/PRECISE501.md`).
//!
//! Chat: chatgpt-web, deepseek-web, grok-web, perplexity-web, cursor,
//! windsurf, devin-cli (spawn_blocking), qoder/qoder-cn (PAT
//! exchange and live model_config, cached), trae, zed — all through
//! `v1_chat_attempt`, so account/combo rotation, account-lock
//! recording, key access, /v1/messages and /v1/responses (via chat)
//! inherit. uc-web chat is media-only in the oracle (400); gemini-web
//! / muse-web chat run DOM automation on a pooled browser lease
//! (`dom_web`) — validation (400/401) runs before acquiring
//! a browser, muse session renewal runs inside the transport and
//! the rotated cookie is persisted. ChatGPT-web runs plain HTTP
//! first; a sentinel Turnstile demand (precise 501 from the HTTP
//! transport) retries via the oracle browser clean-room path on a
//! pooled lease when a cookie session + browser exist, and stays
//! the precise 501 otherwise. Cursor chat dispatches to the
//! AgentService bidi transport for agent-capable requests (legacy
//! Connect otherwise); devin-cli passes the full body so client
//! tools reach the MCP bridge.
//!
//! Media: google-tts / edge-tts / local-device (spawn_blocking)
//! speech; comfyui / grok-web / uc-web / veoaifree-web /
//! chatgpt-web / gemini-web / muse-web images; grok-web / uc-web /
//! veoaifree-web / muse-web executor video.
//!
//! Credentials come from the stored connection fields the oracle
//! executors read (apiKey/accessToken/displayName/email +
//! providerSpecificData). `providerSpecificData.baseUrl` is the
//! override seam passed through to each transport (root base for
//! most; full endpoint or root for windsurf/perplexity/grok, whose
//! canonical path is appended to a root override). Buffered
//! `ChatOutcome`s become OpenAI JSON, or SSE re-emitted from the
//! ordered deltas when the client asked to stream.

use openproxy_core::upstream_body::{
    read_body_capped, read_json_capped, read_text_capped, MAX_UPSTREAM_BODY_BYTES,
};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::{
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
};
use openproxy_providers::{
    dom_web as dw, precise_chat as pc, precise_ide as pi, precise_media as pm, precise_web as pw,
};
use serde_json::{json, Value};

use crate::{
    aggregate_chat_chunks, cors_headers, image_data_response, media_audio_success,
    media_json_success, now_epoch_ms, record_account_outcome, record_account_outcome_for,
    record_v1_usage, resolve_chat_target, select_active_connection_excluding, v1, v1_chat_error,
    v1_video_error, v1_video_response, AppState, ChatAttempt, ResolvedChatTarget,
};

type TransportError = pm::TransportError;

// ---------------------------------------------------------------------------
// Connection field helpers
// ---------------------------------------------------------------------------

fn conn(target: &ResolvedChatTarget) -> Value {
    target.connection.clone().unwrap_or_else(|| json!({}))
}

fn psd_of(connection: &Value) -> Value {
    connection
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}))
}

fn field(connection: &Value, key: &str) -> Option<String> {
    connection
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn psd_field(psd: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        psd.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn api_key_of(connection: &Value) -> String {
    field(connection, "apiKey").unwrap_or_default()
}

fn access_token_of(connection: &Value) -> String {
    field(connection, "accessToken").unwrap_or_default()
}

/// First non-empty of apiKey / accessToken (oracle cookie executors
/// store the session in apiKey; OAuth imports use accessToken).
fn credential_of(connection: &Value) -> String {
    let key = api_key_of(connection);
    if !key.is_empty() {
        key
    } else {
        access_token_of(connection)
    }
}

/// First non-empty of accessToken / apiKey — the reverse
/// precedence of `credential_of`, for the IDE transports
/// (trae/windsurf/cursor) whose OAuth access token is the
/// primary credential and apiKey only a fallback import slot.
fn access_token_or_api_key(connection: &Value) -> String {
    let access = access_token_of(connection);
    if !access.is_empty() {
        access
    } else {
        api_key_of(connection)
    }
}

fn base_override(psd: &Value) -> Option<String> {
    psd_field(psd, &["baseUrl"]).map(|base| base.trim_end_matches('/').to_string())
}

/// Endpoint-style transports (windsurf/perplexity/grok) take a full
/// endpoint URL; accept a root override too by appending the
/// canonical path (a trailing `/v1` gateway prefix is dropped).
fn endpoint_override(base: Option<String>, canonical_path: &str, tail: &str) -> Option<String> {
    let base = base?;
    if base.contains(tail) {
        return Some(base);
    }
    let root = base.strip_suffix("/v1").unwrap_or(&base);
    Some(format!("{root}{canonical_path}"))
}

fn conn_id(connection: &Value) -> Option<String> {
    field(connection, "id").filter(|id| id != "noauth")
}

/// Persist a rotated credential field back to the connection
/// (UC Clerk `__client`, muse renewed cookie). Best-effort: a failed
/// write never fails the already-completed request.
fn persist_api_key(state: &AppState, connection: &Value, value: &str) {
    if let Some(id) = conn_id(connection) {
        let _ = state
            .store
            .update_provider_connection(&id, &json!({ "apiKey": value }));
    }
}

// ---------------------------------------------------------------------------
// DOM web transports (gemini-web / muse-web, round 7)
// ---------------------------------------------------------------------------

/// Acquire a pooled browser lease for a DOM provider. Pool acquire
/// is blocking (may launch Chromium), so it runs on a blocking
/// thread (web-login precedent). No browser binary is an honest
/// 503 with the oracle message, never a 501.
async fn dom_lease(
    provider: &str,
    connection: &Value,
) -> Result<crate::BrowserSessionLease, TransportError> {
    let account = conn_id(connection).unwrap_or_else(|| "default".to_string());
    let provider_owned = provider.to_string();
    let provider_for_msg = provider_owned.clone();
    tokio::task::spawn_blocking(move || crate::acquire_browser_session(&provider_owned, &account))
        .await
        .map_err(|e| TransportError::new(500, e.to_string()))?
        .map_err(|e| {
            if e.is_unavailable() {
                TransportError::new(503, dw::browser_unavailable_message(&provider_for_msg))
            } else {
                TransportError::new(503, format!("browser pool unavailable: {e}"))
            }
        })
}

fn psd_duration_ms(psd: &Value, key: &str) -> Option<Duration> {
    psd.get(key)
        .and_then(Value::as_u64)
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

/// DOM fixture/timing knobs from providerSpecificData (all
/// optional): `pageUrl` is the page override seam (never the
/// `baseUrl` API override), `domPollIntervalMs` the poll interval,
/// `domTimeoutMs` the reply/chat/image/video timeouts.
fn gemini_options(psd: &Value) -> dw::GeminiDomOptions {
    let mut options = dw::GeminiDomOptions {
        page_url: psd_field(psd, &["pageUrl"]),
        ..Default::default()
    };
    if let Some(poll) = psd_duration_ms(psd, "domPollIntervalMs") {
        options.poll_interval = poll;
    }
    if let Some(timeout) = psd_duration_ms(psd, "domTimeoutMs") {
        options.composer_timeout = timeout;
        options.reply_timeout = timeout;
        options.first_token_timeout = timeout;
        options.image_timeout = timeout;
    }
    options
}

/// ChatGPT browser-fallback knobs from providerSpecificData:
/// `pageUrl` fixture seam, `domPollIntervalMs`, `domTimeoutMs`
/// (ready/discovery/turn budgets), `pluginHints` (oracle
/// `resolveChatGptWebPluginHints`).
fn chatgpt_browser_options(psd: &Value) -> dw::ChatGptBrowserOptions {
    let mut options = dw::ChatGptBrowserOptions {
        page_url: psd_field(psd, &["pageUrl"]),
        ..Default::default()
    };
    if let Some(poll) = psd_duration_ms(psd, "domPollIntervalMs") {
        options.poll_interval = poll;
    }
    if let Some(timeout) = psd_duration_ms(psd, "domTimeoutMs") {
        options.ready_timeout = timeout;
        options.discovery_timeout = timeout;
        options.turn_timeout = timeout;
    }
    if let Some(hints) = psd.get("pluginHints") {
        if let Ok(resolved) =
            openproxy_providers::chatgpt_web_adapter::resolve_chat_gpt_web_plugin_hints(
                hints.clone(),
            )
        {
            if let Some(items) = resolved.as_array() {
                options.plugin_hints = items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect();
            }
        }
    }
    options
}

fn muse_options(psd: &Value) -> dw::MuseDomOptions {
    let mut options = dw::MuseDomOptions {
        page_url: psd_field(psd, &["pageUrl"]),
        ..Default::default()
    };
    if let Some(poll) = psd_duration_ms(psd, "domPollIntervalMs") {
        options.poll_interval = poll;
    }
    if let Some(timeout) = psd_duration_ms(psd, "domTimeoutMs") {
        options.page_ready_timeout = timeout;
        options.chat_timeout = timeout;
        options.first_token_timeout = timeout;
        options.image_timeout = timeout;
        options.video_timeout = timeout;
    }
    options
}

/// Gemini cookie: stored credential, else `psd.cookie`, else the
/// `__Secure-1PSID` / `__Secure-1PSIDTS` pair (oracle
/// `resolveGeminiWebCookie` parity; `dom_web` normalizes the
/// header/JSON/bare-PSID shapes).
fn gemini_cookie(connection: &Value, psd: &Value) -> String {
    let credential = credential_of(connection);
    if !credential.is_empty() {
        return credential;
    }
    if let Some(cookie) = psd_field(psd, &["cookie"]) {
        return cookie;
    }
    let mut pairs = Vec::new();
    for name in ["__Secure-1PSID", "__Secure-1PSIDTS"] {
        if let Some(value) = psd_field(psd, &[name]) {
            pairs.push(format!("{name}={value}"));
        }
    }
    pairs.join("; ")
}

/// Muse cookie: stored credential, else `psd.cookie`.
fn muse_cookie(connection: &Value, psd: &Value) -> String {
    let credential = credential_of(connection);
    if !credential.is_empty() {
        credential
    } else {
        psd_field(psd, &["cookie"]).unwrap_or_default()
    }
}

fn dom_media_artifacts(media: Vec<dw::DomMedia>) -> Vec<pm::MediaArtifact> {
    media
        .into_iter()
        .map(|item| pm::MediaArtifact::Base64 {
            b64: item.b64,
            mime: item.mime,
        })
        .collect()
}

/// Strict-proxy intent for the cursor AgentService transport
/// a strict proxy is configured for
/// this connection — via its proxy pool (`proxyPoolId` -> pool
/// `strictProxy`) or `psd.strictProxy` — together with an actual
/// proxy target (pool / connection proxy enabled+url), and the
/// target is not a Vercel relay (which the oracle can honor).
/// The h2 transport cannot honor a strict proxy, so it fails
/// closed instead of leaking a direct connection.
fn cursor_strict_proxy_intended(state: &AppState, psd: &Value) -> bool {
    let vercel_relay = psd_field(psd, &["vercelRelayUrl"]).is_some();
    let mut strict = psd.get("strictProxy").and_then(Value::as_bool) == Some(true);
    let mut intended = (psd.get("connectionProxyEnabled").and_then(Value::as_bool) == Some(true)
        && psd_field(psd, &["connectionProxyUrl"]).is_some())
        || (psd.get("proxyEnabled").and_then(Value::as_bool) == Some(true)
            && psd_field(psd, &["proxyUrl"]).is_some());
    let mut pool_is_vercel = false;
    if let Some(pool_id) = psd_field(psd, &["proxyPoolId", "connectionProxyPoolId"]) {
        if let Ok(Some(pool)) = state.store.get_proxy_pool_by_id(&pool_id) {
            let active = pool.get("isActive").and_then(Value::as_bool) != Some(false);
            if active && psd_field(&pool, &["proxyUrl"]).is_some() {
                intended = true;
                if pool.get("strictProxy").and_then(Value::as_bool) == Some(true) {
                    strict = true;
                }
                pool_is_vercel = pool.get("type").and_then(Value::as_str) == Some("vercel");
            }
        }
    }
    strict && intended && !vercel_relay && !pool_is_vercel
}

/// Resolved model for the cursor `default`/`auto` picker alias
/// (oracle `resolveAutoModelSelection` over the live catalog),
/// when available: an explicit `psd.autoModel` wins, else the
/// cached live-catalog resolver (5 min TTL) is consulted. Any
/// failure yields `None` and the alias is sent as-is.
async fn cursor_auto_model(
    connection: &Value,
    psd: &Value,
    machine_id: Option<&str>,
    agent_endpoint: Option<&str>,
) -> Option<String> {
    if let Some(auto) = psd_field(psd, &["autoModel", "auto_model", "cursorAutoModel"]) {
        return Some(auto);
    }
    let mut creds =
        openproxy_providers::live_models::LiveModelCredentials::from_connection(connection);
    if creds.provider.is_empty() {
        creds.provider = "cursor".to_string();
    }
    if let Some(machine_id) = machine_id {
        if let Some(obj) = creds.provider_specific_data.as_object_mut() {
            obj.entry("machineId".to_string())
                .or_insert_with(|| json!(machine_id));
        }
    }
    let options = openproxy_providers::live_models::LiveModelsOptions {
        force_refresh: false,
        base_url_override: agent_endpoint.map(str::to_string),
        timeout: Some(Duration::from_secs(10)),
    };
    let catalog = crate::live_model_resolver()
        .resolve(&creds, &options)
        .await
        .ok()?;
    let raw: Vec<Value> = catalog.models.iter().map(|m| m.raw.clone()).collect();
    let selection =
        openproxy_providers::cursor_models::resolve_auto_model_selection(&json!(raw)).ok()??;
    selection
        .model_id?
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// ChatOutcome -> OpenAI JSON / SSE
// ---------------------------------------------------------------------------

fn normalize_finish(reason: &str, has_tools: bool) -> String {
    match reason {
        "stop" | "length" | "tool_calls" | "content_filter" => reason.to_string(),
        "end_turn" | "stop_sequence" | "" => {
            if has_tools {
                "tool_calls".to_string()
            } else {
                "stop".to_string()
            }
        }
        "tool_use" => "tool_calls".to_string(),
        "max_tokens" => "length".to_string(),
        _ => {
            if has_tools {
                "tool_calls".to_string()
            } else {
                "stop".to_string()
            }
        }
    }
}

/// Normalize transport tool_calls to OpenAI shape
/// `{index,id,type:function,function:{name,arguments(string)}}`.
fn normalize_tool_calls(calls: &[Value]) -> Vec<Value> {
    calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let function = call.get("function").cloned().unwrap_or_else(|| json!({}));
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| call.get("name").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
            let arguments = match function.get("arguments").or_else(|| call.get("arguments")) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => match call.get("input").or_else(|| call.get("args")) {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".to_string(),
                },
            };
            json!({
                "index": call.get("index").and_then(Value::as_u64).unwrap_or(index as u64),
                "id": call.get("id").and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{index}")),
                "type": "function",
                "function": { "name": name, "arguments": arguments },
            })
        })
        .collect()
}

fn outcome_completion(target: &ResolvedChatTarget, outcome: &pc::ChatOutcome) -> Value {
    let tool_calls = normalize_tool_calls(&outcome.tool_calls);
    let mut message = json!({
        "role": "assistant",
        "content": outcome.content,
    });
    if !outcome.reasoning.is_empty() {
        message["reasoning_content"] = json!(outcome.reasoning);
    }
    if !tool_calls.is_empty() {
        message["tool_calls"] = json!(tool_calls);
    }
    let mut completion = json!({
        "id": format!("chatcmpl-{}-{}", target.provider, &openproxy_db::sqlite_store::new_uuid_v4()[..12]),
        "object": "chat.completion",
        "created": now_epoch_ms() / 1000,
        "model": target.model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": normalize_finish(&outcome.finish_reason, !tool_calls.is_empty()),
        }],
        "usage": {
            "prompt_tokens": outcome.prompt_tokens,
            "completion_tokens": outcome.completion_tokens,
            "total_tokens": outcome.prompt_tokens + outcome.completion_tokens,
        },
    });
    if let Some(session_id) = &outcome.session_id {
        completion["session_id"] = json!(session_id);
    }
    completion
}

/// SSE re-emission from the ordered buffered deltas.
fn outcome_sse(target: &ResolvedChatTarget, outcome: &pc::ChatOutcome) -> String {
    let completion = outcome_completion(target, outcome);
    let id = completion["id"].as_str().unwrap_or("chatcmpl-precise");
    let created = completion["created"].as_i64().unwrap_or(0);
    let chunk = |delta: Value, finish: Value, usage: Option<Value>| {
        let mut value = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": target.model,
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
        });
        if let Some(usage) = usage {
            value["usage"] = usage;
        }
        value
    };
    let mut out = String::new();
    let mut push = |value: &Value| {
        out.push_str(&format!(
            "data: {}\n\n",
            serde_json::to_string(value).unwrap_or_default()
        ));
    };
    push(&chunk(
        json!({ "role": "assistant", "content": "" }),
        Value::Null,
        None,
    ));
    let reasoning_deltas: Vec<String> =
        if outcome.reasoning_deltas.is_empty() && !outcome.reasoning.is_empty() {
            vec![outcome.reasoning.clone()]
        } else {
            outcome.reasoning_deltas.clone()
        };
    for delta in &reasoning_deltas {
        if !delta.is_empty() {
            push(&chunk(
                json!({ "reasoning_content": delta }),
                Value::Null,
                None,
            ));
        }
    }
    let deltas: Vec<String> = if outcome.deltas.is_empty() && !outcome.content.is_empty() {
        vec![outcome.content.clone()]
    } else {
        outcome.deltas.clone()
    };
    for delta in &deltas {
        if !delta.is_empty() {
            push(&chunk(json!({ "content": delta }), Value::Null, None));
        }
    }
    let tool_calls = normalize_tool_calls(&outcome.tool_calls);
    let has_tool_calls = !tool_calls.is_empty();
    if has_tool_calls {
        push(&chunk(
            json!({ "tool_calls": tool_calls }),
            Value::Null,
            None,
        ));
    }
    push(&chunk(
        json!({}),
        json!(normalize_finish(&outcome.finish_reason, has_tool_calls)),
        Some(completion["usage"].clone()),
    ));
    out.push_str("data: [DONE]\n\n");
    out
}

fn outcome_attempt(
    state: &AppState,
    target: &ResolvedChatTarget,
    outcome: pc::ChatOutcome,
    is_stream: bool,
) -> ChatAttempt {
    record_account_outcome(&state.store, target, 200, "");
    let completion = outcome_completion(target, &outcome);
    record_v1_usage(
        &state.store,
        target,
        &completion,
        StatusCode::OK,
        "/v1/chat/completions",
    );
    if is_stream {
        let mut resp = (StatusCode::OK, outcome_sse(target, &outcome)).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        ChatAttempt::Done(resp)
    } else {
        let mut resp = (StatusCode::OK, Json(completion)).into_response();
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        ChatAttempt::Done(resp)
    }
}

/// Transport error -> attempt. 501s are local precise blockers
/// (Turnstile, local-device host) and never lock/rotate the account;
/// everything else records the account outcome so 401/403/429
/// rotate like the generic dispatch.
fn transport_error_attempt(
    state: &AppState,
    target: &ResolvedChatTarget,
    error: TransportError,
) -> ChatAttempt {
    if error.status == 501 {
        return ChatAttempt::local_error(StatusCode::NOT_IMPLEMENTED, &error.message);
    }
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let should_fallback =
        record_account_outcome(&state.store, target, error.status, &error.message);
    ChatAttempt::from_response(
        v1_chat_error(status, &error.message),
        should_fallback,
        error.message,
    )
}

fn outcome_result_attempt(
    state: &AppState,
    target: &ResolvedChatTarget,
    result: Result<pc::ChatOutcome, TransportError>,
    is_stream: bool,
) -> ChatAttempt {
    match result {
        Ok(outcome) => outcome_attempt(state, target, outcome, is_stream),
        Err(error) => transport_error_attempt(state, target, error),
    }
}

// ---------------------------------------------------------------------------
// Perplexity session cache (oracle sessionCache: 1h TTL, 200 entries;
// keyed here per connection so accounts never share a thread)
// ---------------------------------------------------------------------------

fn perplexity_sessions() -> &'static Mutex<HashMap<String, (String, i64)>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, (String, i64)>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn perplexity_history(messages: &Value) -> (Vec<Value>, String) {
    // Mirror oracle parseOpenAIMessages history/current split via the
    // ported parser; fall back to raw messages on shape errors.
    if let Ok(parsed) =
        openproxy_providers::executors_perplexity_web::parse_open_ai_messages(messages.clone())
    {
        let history = parsed
            .get("history")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let current = parsed
            .get("currentMsg")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        return (history, current);
    }
    (Vec::new(), String::new())
}

fn perplexity_session_lookup(connection: &Value, history: &[Value]) -> Option<String> {
    if history.is_empty() {
        return None;
    }
    let key = openproxy_providers::executors_perplexity_web::session_key(json!(history))
        .ok()?
        .as_str()?
        .to_string();
    let scoped = format!("{}:{key}", conn_id(connection).unwrap_or_default());
    let mut cache = perplexity_sessions().lock().ok()?;
    let (uuid, ts) = cache.get(&scoped)?.clone();
    if now_epoch_ms() - ts > 3_600_000 {
        cache.remove(&scoped);
        return None;
    }
    Some(uuid)
}

fn perplexity_session_store(
    connection: &Value,
    history: &[Value],
    current: &str,
    answer: &str,
    backend_uuid: &str,
) {
    let mut full = history.to_vec();
    full.push(json!({ "role": "user", "content": current }));
    full.push(json!({ "role": "assistant", "content": answer }));
    let Ok(key) = openproxy_providers::executors_perplexity_web::session_key(json!(full)) else {
        return;
    };
    let Some(key) = key.as_str() else { return };
    let scoped = format!("{}:{key}", conn_id(connection).unwrap_or_default());
    if let Ok(mut cache) = perplexity_sessions().lock() {
        cache.insert(scoped, (backend_uuid.to_string(), now_epoch_ms()));
        while cache.len() > 200 {
            let oldest = cache
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    cache.remove(&key);
                }
                None => break,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Qoder PAT exchange + live model_config (oracle qoderModels.js)
// ---------------------------------------------------------------------------

/// PAT cache value: (job token, user id, expiry epoch ms).
type QoderPatCache = Mutex<HashMap<String, (String, String, i64)>>;
/// Model catalog cache value: (model key -> config, expiry epoch ms).
type QoderCatalogCache = Mutex<HashMap<String, (HashMap<String, Value>, i64)>>;

fn qoder_pat_cache() -> &'static QoderPatCache {
    static CACHE: OnceLock<QoderPatCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn qoder_catalog_cache() -> &'static QoderCatalogCache {
    static CACHE: OnceLock<QoderCatalogCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn qoder_region(provider: &str) -> &'static str {
    if provider == "qoder-cn" {
        "cn"
    } else {
        "intl"
    }
}

/// Resolve qoder credentials: PAT (`pt-…`) exchanges for a job
/// token and userId (cached per PAT+region until 5 min before expiry);
/// device/job tokens pass through. With a baseUrl override the
/// exchange/userinfo endpoints hang off the override root (mock
/// seam); production uses the region constants.
async fn qoder_resolve_credentials(
    target: &ResolvedChatTarget,
    connection: &Value,
    psd: &Value,
    base: Option<&str>,
) -> Result<pi::QoderCredentials, TransportError> {
    let region = qoder_region(&target.provider);
    let mut creds = pi::QoderCredentials {
        user_id: psd_field(psd, &["userId"]).unwrap_or_default(),
        access_token: access_token_of(connection),
        name: field(connection, "displayName").unwrap_or_default(),
        email: field(connection, "email").unwrap_or_default(),
        machine_id: psd_field(psd, &["machineId"]),
        region: (region == "cn").then(|| "cn".to_string()),
    };
    let raw = {
        let key = api_key_of(connection);
        if !key.is_empty() {
            key
        } else {
            creds.access_token.clone()
        }
    };
    if !raw.starts_with("pt-") {
        if creds.access_token.is_empty() {
            creds.access_token = raw;
        }
        return Ok(creds);
    }
    let cache_key = format!("{region}:{}", sha256_hex(&raw));
    if base.is_none() {
        if let Ok(cache) = qoder_pat_cache().lock() {
            if let Some((job, user_id, expires_at)) = cache.get(&cache_key) {
                if expires_at - now_epoch_ms() > 300_000 {
                    creds.access_token = job.clone();
                    if !user_id.is_empty() {
                        creds.user_id = user_id.clone();
                    }
                    return Ok(creds);
                }
            }
        }
    }
    let exchange_url = match base {
        Some(base) => format!("{base}/api/v1/jobToken/exchange"),
        None => openproxy_providers::qoder_constants::qoder_job_token_exchange_url(&json!(region)),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| TransportError::new(502, e.to_string()))?;
    let res = http
        .post(&exchange_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "qodercli/1.0.0")
        .json(&json!({ "personal_token": raw }))
        .send()
        .await
        .map_err(|e| TransportError::new(401, format!("qoder PAT exchange failed: {e}")))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if status != 200 {
        return Err(TransportError::new(
            401,
            format!(
                "qoder PAT exchange failed: {status} {}",
                &text[..text.len().min(200)]
            ),
        ));
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let job = data
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| TransportError::new(401, "qoder PAT exchange returned no job token"))?
        .to_string();
    let expires_at = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|n| *n > 0.0)
        .map(|n| now_epoch_ms() + n as i64)
        .unwrap_or_else(|| now_epoch_ms() + 24 * 3_600_000);
    // Userinfo for the COSY userId; failure falls back to stored.
    let userinfo_url = match base {
        Some(base) => format!("{base}/api/v1/userinfo"),
        None => openproxy_providers::qoder_constants::qoder_user_info_url(&json!(region)),
    };
    let mut user_id = String::new();
    if let Ok(res) = http
        .get(&userinfo_url)
        .header("Authorization", format!("Bearer {job}"))
        .header("Accept", "application/json")
        .header("User-Agent", "qodercli/1.0.0")
        .send()
        .await
    {
        if res.status().is_success() {
            let info: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or(Value::Null);
            user_id = ["id", "userId", "user_id"]
                .iter()
                .find_map(|key| info.get(*key).and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
        }
    }
    if base.is_none() {
        if let Ok(mut cache) = qoder_pat_cache().lock() {
            cache.insert(cache_key, (job.clone(), user_id.clone(), expires_at));
        }
    }
    creds.access_token = job;
    if !user_id.is_empty() {
        creds.user_id = user_id;
    }
    Ok(creds)
}

/// Live `model_config` for one model key (COSY-signed model list,
/// 1h cache per connection+region). `None` on any failure — the
/// transport then uses the static smodel/cmodel config or the
/// oracle hard error for unknown models.
async fn qoder_model_config(
    target: &ResolvedChatTarget,
    connection: &Value,
    creds: &pi::QoderCredentials,
    model: &str,
    base: Option<&str>,
) -> Option<Value> {
    let qoder_key = model.strip_prefix("qoder/").unwrap_or(model);
    let cache_key = format!(
        "{}:{}",
        target.provider,
        conn_id(connection).unwrap_or_else(|| creds.user_id.clone())
    );
    if base.is_none() {
        if let Ok(cache) = qoder_catalog_cache().lock() {
            if let Some((configs, expires_at)) = cache.get(&cache_key) {
                if *expires_at > now_epoch_ms() {
                    return configs.get(qoder_key).cloned();
                }
            }
        }
    }
    if creds.user_id.is_empty() || creds.access_token.is_empty() {
        return None;
    }
    let region = qoder_region(&target.provider);
    let url = match base {
        Some(base) => format!("{base}/algo/api/v2/model/list"),
        None => {
            let credentials = json!({ "accessToken": creds.access_token });
            let inference = openproxy_providers::qoder_constants::qoder_inference_base(
                &credentials,
                Some(&json!(region)),
            )
            .unwrap_or("https://api3.qoder.sh");
            format!("{inference}/algo/api/v2/model/list")
        }
    };
    let machine_id = match &creds.machine_id {
        Some(machine) if !machine.is_empty() => json!(machine),
        _ => openproxy_providers::qoder_cosy::derive_machine_id(json!(creds.user_id), None)
            .unwrap_or_else(|_| json!("")),
    };
    let cosy = openproxy_providers::qoder_cosy::build_cosy_headers(
        json!({ "$buffer": [] }),
        json!(url),
        json!({
            "userId": creds.user_id,
            "authToken": creds.access_token,
            "name": creds.name,
            "email": creds.email,
            "machineId": machine_id,
        }),
        None,
    )
    .ok()?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .ok()?;
    let mut request = http
        .get(&url)
        .header("Accept", "application/json")
        .header("Accept-Encoding", "identity");
    if let Some(headers) = cosy.as_object() {
        for (name, value) in headers {
            if let Some(value) = value.as_str() {
                request = request.header(name, value);
            }
        }
    }
    let res = request.send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let body: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES).await.ok()?;
    let chat = body.get("chat").and_then(Value::as_array)?;
    let mut configs = HashMap::new();
    for entry in chat {
        if let Some(key) = entry.get("key").and_then(Value::as_str) {
            let mut config = entry.clone();
            config["key"] = json!(key);
            configs.insert(key.to_string(), config);
        }
    }
    let found = configs.get(qoder_key).cloned();
    if base.is_none() {
        if let Ok(mut cache) = qoder_catalog_cache().lock() {
            cache.insert(cache_key, (configs, now_epoch_ms() + 3_600_000));
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Web-tools prompt contract (chatgpt-web / deepseek-web tool turns)
// ---------------------------------------------------------------------------

fn tool_nonce() -> String {
    openproxy_db::sqlite_store::new_uuid_v4()
        .replace('-', "")
        .chars()
        .take(8)
        .collect()
}

fn has_tools(body: &Value) -> bool {
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
}

/// Parse a `<tool>`-contract reply back into OpenAI tool_calls.
fn apply_tool_parse(
    mut outcome: pc::ChatOutcome,
    content: String,
    tool_calls: Vec<Value>,
    finish: Option<String>,
) -> pc::ChatOutcome {
    if !tool_calls.is_empty() {
        outcome.deltas = if content.is_empty() {
            Vec::new()
        } else {
            vec![content.clone()]
        };
        outcome.content = content;
        outcome.tool_calls = tool_calls;
        outcome.finish_reason = finish.unwrap_or_else(|| "tool_calls".to_string());
    }
    outcome
}

// ---------------------------------------------------------------------------
// Chat dispatch
// ---------------------------------------------------------------------------

/// Run a blocking DOM transport turn on a blocking thread,
/// mapping a join failure (panic/cancel) to the same 500
/// transport error both call sites produced inline.
async fn blocking_outcome<F>(task: F) -> Result<pc::ChatOutcome, TransportError>
where
    F: FnOnce() -> Result<pc::ChatOutcome, TransportError> + Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|e| TransportError::new(500, e.to_string()))
        .and_then(|r| r)
}

/// Precise-transport chat attempt, boxed behind a single
/// non-inlined boundary.
///
/// The inner state machine is large (~110 KB of `poll` code:
/// every precise provider arm in one match). As a plain
/// `async fn` awaited through `v1_chat_attempt`, LLVM cloned
/// that `poll` into each codegen unit that inlined a caller —
/// 7 copies totalling ~0.79 MB in the release binary
/// (measured, `docs/build-and-release.md`). Returning a
/// `Pin<Box<dyn Future>>` from an `#[inline(never)]` wrapper
/// leaves exactly one copy, reached through the vtable;
/// callers hold only the box. Behavior is unchanged: the
/// future is still driven (and dropped/cancelled) by the
/// caller exactly as before, at the cost of one heap
/// allocation per precise attempt.
#[inline(never)]
pub(crate) fn precise_chat_attempt<'a>(
    state: &'a AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> Pin<Box<dyn Future<Output = ChatAttempt> + Send + 'a>> {
    Box::pin(precise_chat_attempt_inner(state, target, body, is_stream))
}

async fn precise_chat_attempt_inner(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> ChatAttempt {
    let connection = conn(&target);
    let psd = psd_of(&connection);
    let base = base_override(&psd);
    let messages = body.get("messages").cloned().unwrap_or_else(|| json!([]));
    let model = target.model.clone();

    match target.provider.as_str() {
        "uc-web" => ChatAttempt::local_error(
            StatusCode::BAD_REQUEST,
            "uc-web is media-only (image/video generation); chat is not supported by the UC executor — use /v1/images/generations or /v1/videos/generations",
        ),
        "gemini-web" => {
            // DOM chat on a pooled browser lease.
            // Validate before acquiring a browser so bad requests
            // never launch Chromium and a browser-less host does
            // not mask the oracle 400/401 behind a 503.
            let cookie = gemini_cookie(&connection, &psd);
            if let Err(error) = dw::gemini_web_precheck(&cookie, Some(&model), &body) {
                return transport_error_attempt(state, &target, error);
            }
            let mut lease = match dom_lease("gemini-web", &connection).await {
                Ok(lease) => lease,
                Err(error) => return transport_error_attempt(state, &target, error),
            };
            let endpoint = lease.session().cdp_http_url.clone();
            let options = gemini_options(&psd);
            let body2 = body.clone();
            let model2 = model.clone();
            let result = blocking_outcome(move || {
                dw::gemini_web_chat(&endpoint, &cookie, Some(&model2), &body2, &options)
            })
            .await;
            if result.as_ref().is_err_and(|e| e.status == 502) {
                // Crashed page/browser: do not return it to the pool.
                lease.discard();
            }
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "muse-web" => {
            // DOM chat on a pooled browser lease;
            // `muse_web_chat` renews `/api/session` internally and
            // returns the rotated cookie to persist.
            let cookie = muse_cookie(&connection, &psd);
            if let Err(error) = dw::muse_web_precheck(&cookie, &body) {
                return transport_error_attempt(state, &target, error);
            }
            let mut lease = match dom_lease("muse-web", &connection).await {
                Ok(lease) => lease,
                Err(error) => return transport_error_attempt(state, &target, error),
            };
            let endpoint = lease.session().cdp_http_url.clone();
            let options = muse_options(&psd);
            let result = dw::muse_web_chat(
                &endpoint,
                &cookie,
                Some(&model),
                &body,
                base.as_deref(),
                &options,
            )
            .await;
            match result {
                Ok(r) => {
                    if r.cookie_header != cookie {
                        persist_api_key(state, &connection, &r.cookie_header);
                    }
                    outcome_result_attempt(state, &target, Ok(r.outcome), is_stream)
                }
                Err(error) => {
                    if error.status == 502 {
                        lease.discard();
                    }
                    transport_error_attempt(state, &target, error)
                }
            }
        }
        "chatgpt-web" => {
            let raw = psd_field(&psd, &["storageState"])
                .or_else(|| psd.get("storageState").map(|value| value.to_string()))
                .unwrap_or_else(|| api_key_of(&connection));
            let cookie = chatgpt_cookie(&raw);
            let token_result = if cookie.is_empty() && !access_token_of(&connection).is_empty() {
                Ok(access_token_of(&connection))
            } else {
                pw::chatgpt_fetch_access_token(&cookie, base.as_deref()).await
            };
            let access_token = match token_result {
                Ok(token) => token,
                Err(error) => return transport_error_attempt(state, &target, error),
            };
            // Tool turns: inject the <tool> prompt contract into the
            // messages, parse the reply back into tool_calls.
            let nonce = tool_nonce();
            let entropy = json!({ "nonce": nonce, "now": now_epoch_ms() });
            let effective_messages: Vec<Value> = if has_tools(&body) {
                match openproxy_providers::webtools_engine::prepare_tool_messages(
                    body.clone(),
                    messages.clone(),
                    Some(entropy.clone()),
                ) {
                    Ok(prepared) => prepared
                        .get("effectiveMessages")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_else(|| messages.as_array().cloned().unwrap_or_default()),
                    Err(_) => messages.as_array().cloned().unwrap_or_default(),
                }
            } else {
                messages.as_array().cloned().unwrap_or_default()
            };
            let options = pw::ChatGptOptions {
                base_url: base.clone(),
                poll_interval: Duration::from_millis(
                    psd.get("pollIntervalMs")
                        .and_then(Value::as_u64)
                        .unwrap_or(1_500),
                ),
                ..Default::default()
            };
            let result =
                pw::chatgpt_web_chat(&access_token, &cookie, &effective_messages, None, &options)
                    .await;
            // Oracle Turnstile fallback (`chatgpt-web.js`
            // `#executeHttp` returns null on TURNSTILE_REQUIRED,
            // then the browser clean-room turn runs): retry on a
            // pooled browser lease where the page's own module
            // solves the challenge in-page. No cookie session or
            // no browser keeps the precise 501 naming the
            // requirement — never a fabricated token.
            let result = match result {
                Err(error) if pw::is_chatgpt_turnstile_error(&error) && !cookie.is_empty() => {
                    match dom_lease("chatgpt-web", &connection).await {
                        Ok(mut lease) => {
                            let endpoint = lease.session().cdp_http_url.clone();
                            let browser_options = chatgpt_browser_options(&psd);
                            let cookie2 = cookie.clone();
                            let model2 = model.clone();
                            let body2 = body.clone();
                            let fallback = blocking_outcome(move || {
                                dw::chatgpt_web_chat_browser_request(
                                    &endpoint,
                                    &cookie2,
                                    &model2,
                                    &body2,
                                    &browser_options,
                                )
                            })
                            .await;
                            if fallback.as_ref().is_err_and(|e| e.status == 502) {
                                lease.discard();
                            }
                            fallback
                        }
                        Err(_) => Err(error),
                    }
                }
                other => other,
            };
            let result = result.map(|outcome| {
                if !has_tools(&body) {
                    return outcome;
                }
                match openproxy_providers::webtools_engine::build_tool_aware_result(
                    json!(outcome.content),
                    body.get("tools").cloned().unwrap_or(Value::Null),
                    json!("call"),
                    Some(entropy),
                ) {
                    Ok(parsed) => {
                        let calls = parsed
                            .get("toolCalls")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let content = parsed
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let finish = parsed
                            .get("finishReason")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        apply_tool_parse(outcome, content, calls, finish)
                    }
                    Err(_) => outcome,
                }
            });
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "deepseek-web" => {
            let user_token = credential_of(&connection);
            let history_window = psd
                .get("historyWindow")
                .and_then(Value::as_f64)
                .filter(|n| *n > 0.0)
                .unwrap_or(0.0);
            let nonce = tool_nonce();
            let entropy = openproxy_providers::webtools_engine::Entropy::new(
                Some(nonce),
                Some(now_epoch_ms() as f64),
            );
            let prompt_override = if has_tools(&body) {
                let tools = body.get("tools").cloned().unwrap_or(Value::Null);
                openproxy_providers::deepseekwebtools_rs::serialize_deep_seek_tool_prompt(
                    &tools,
                    Some(&entropy),
                )
                .ok()
                .and_then(|tool_prompt| {
                    openproxy_providers::deepseekwebtools_rs::build_tool_conversation_prompt(
                        &messages,
                        &json!(tool_prompt),
                    )
                    .ok()
                })
            } else {
                None
            };
            let result = pw::deepseek_web_chat(
                &user_token,
                &model,
                &messages,
                &body,
                prompt_override.as_deref(),
                history_window,
                base.as_deref(),
            )
            .await;
            let result = result.map(|outcome| {
                if !has_tools(&body) {
                    return outcome;
                }
                let tools = body.get("tools").cloned().unwrap_or(Value::Null);
                match openproxy_providers::deepseekwebtools_rs::parse_deep_seek_tool_calls(
                    &outcome.content,
                    Some("call"),
                    &tools,
                    Some(&entropy),
                    None,
                ) {
                    Ok(parsed) => {
                        let calls = parsed.tool_calls.as_array().cloned().unwrap_or_default();
                        let content = parsed.content.as_str().unwrap_or_default().to_string();
                        apply_tool_parse(outcome, content, calls, None)
                    }
                    Err(_) => outcome,
                }
            });
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "grok-web" => {
            let endpoint = endpoint_override(
                base.clone(),
                "/rest/app-chat/conversations/new",
                "conversations/new",
            );
            let result = pc::grok_web_chat(
                &credential_of(&connection),
                &model,
                &messages,
                endpoint.as_deref(),
            )
            .await;
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "perplexity-web" => {
            let endpoint =
                endpoint_override(base.clone(), "/rest/sse/perplexity_ask", "perplexity_ask");
            let access = access_token_of(&connection);
            let session = api_key_of(&connection);
            let (history, current) = perplexity_history(&messages);
            let follow_up = perplexity_session_lookup(&connection, &history);
            let thinking = body
                .get("thinking")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || body.get("reasoning_effort").is_some();
            let result = pc::perplexity_chat(
                (!access.is_empty()).then_some(access.as_str()),
                (!session.is_empty()).then_some(session.as_str()),
                &model,
                &messages,
                body.get("tools"),
                thinking,
                follow_up.as_deref(),
                endpoint.as_deref(),
            )
            .await;
            if let Ok(outcome) = &result {
                if let Some(backend_uuid) = &outcome.session_id {
                    perplexity_session_store(
                        &connection,
                        &history,
                        &current,
                        &outcome.content,
                        backend_uuid,
                    );
                }
            }
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "trae" => {
            let jwt = access_token_or_api_key(&connection);
            let result = pc::trae_chat(&jwt, &model, &messages, &psd, base.as_deref()).await;
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "windsurf" => {
            let endpoint = endpoint_override(
                base.clone(),
                "/exa.language_server_pb.LanguageServerService/GetChatMessage",
                "GetChatMessage",
            );
            let token = access_token_or_api_key(&connection);
            let result = pc::windsurf_chat(&token, &model, &messages, endpoint.as_deref()).await;
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "cursor" => {
            let access = access_token_or_api_key(&connection);
            let machine_id = psd_field(&psd, &["machineId"]).or_else(|| {
                let clean = access.split("::").nth(1).unwrap_or(&access).to_string();
                openproxy_providers::cursor_checksum::generate_hashed_64_hex(
                    &json!(clean),
                    Some(&json!("machineId")),
                )
                .ok()
                .filter(|id| !id.is_empty())
            });
            let ghost_mode = psd.get("ghostMode").and_then(Value::as_bool) != Some(false);
            // Agent-capable (all-text) requests go to the
            // AgentService bidi transport; image/tool-result
            // shapes keep the legacy Connect path (oracle
            // `CursorExecutor.execute`). `agentEndpoint` /
            // `agentBaseUrl` is the agent endpoint override seam
            // (mocks); `baseUrl` stays the legacy override.
            let agent_endpoint = psd_field(&psd, &["agentEndpoint", "agentBaseUrl"]);
            let auto_model = if model == "default" || model == "auto" {
                cursor_auto_model(
                    &connection,
                    &psd,
                    machine_id.as_deref(),
                    agent_endpoint.as_deref(),
                )
                .await
            } else {
                psd_field(&psd, &["autoModel", "auto_model", "cursorAutoModel"])
            };
            let agent_options = openproxy_providers::cursor_agent::CursorAgentOptions {
                endpoint_override: agent_endpoint,
                strict_proxy_intended: cursor_strict_proxy_intended(state, &psd),
                auto_model,
                ..Default::default()
            };
            let result = openproxy_providers::cursor_agent::cursor_chat_dispatch(
                &access,
                machine_id.as_deref(),
                ghost_mode,
                &model,
                &body,
                base.as_deref(),
                &agent_options,
            )
            .await;
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "qoder" | "qoder-cn" => {
            let creds = match qoder_resolve_credentials(&target, &connection, &psd, base.as_deref())
                .await
            {
                Ok(creds) => creds,
                Err(error) => return transport_error_attempt(state, &target, error),
            };
            let model_config = match psd.get("modelConfig").filter(|c| c.is_object()) {
                Some(config) => Some(config.clone()),
                None => {
                    qoder_model_config(&target, &connection, &creds, &model, base.as_deref()).await
                }
            };
            let replays = psd.get("queueReplays").and_then(Value::as_u64).unwrap_or(3) as u32;
            let delay = Duration::from_millis(
                psd.get("queueDelayMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(10_000),
            );
            let result = pi::qoder_chat(
                &creds,
                &model,
                &body,
                model_config.as_ref(),
                base.as_deref(),
                replays,
                delay,
            )
            .await;
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "devin-cli" => {
            let options = pi::DevinOptions {
                bin: psd_field(&psd, &["devinBin", "bin"]),
                args: psd
                    .get("devinArgs")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                cwd: psd_field(&psd, &["cwd"]),
                env: Vec::new(),
                mcp_servers: psd.get("mcpServers").cloned().unwrap_or_else(|| json!([])),
                timeout: Duration::from_secs(
                    psd.get("timeoutSecs")
                        .and_then(Value::as_u64)
                        .unwrap_or(600),
                ),
            };
            // Full body (not just messages) so `body.tools` /
            // cwd reach the client-tools MCP bridge.
            let body2 = body.clone();
            let joined = tokio::task::spawn_blocking(move || {
                pi::devin_acp_chat_with_body(&model, &body2, &options)
            })
            .await;
            let result = match joined {
                Ok(result) => result,
                Err(error) => Err(TransportError::new(
                    502,
                    format!("devin-cli task failed: {error}"),
                )),
            };
            outcome_result_attempt(state, &target, result, is_stream)
        }
        "zed" => zed_chat_attempt(state, &target, &connection, &psd, base, &body, is_stream).await,
        _ => ChatAttempt::local_error(
            StatusCode::NOT_IMPLEMENTED,
            &format!(
                "/v1 chat pipeline not wired for provider \"{}\" (no precise transport)",
                target.provider
            ),
        ),
    }
}

/// ChatGPT cookie from stored credential: storage-state JSON
/// (`{cookies:[{name,value}]}`), full Cookie header, or a bare
/// session-token value.
fn chatgpt_cookie(raw: &str) -> String {
    let raw = raw.trim();
    if raw.starts_with('{') {
        if let Ok(state) = serde_json::from_str::<Value>(raw) {
            if let Some(cookies) = state.get("cookies").and_then(Value::as_array) {
                let pairs: Vec<String> = cookies
                    .iter()
                    .filter_map(|cookie| {
                        let name = cookie.get("name").and_then(Value::as_str)?;
                        let value = cookie.get("value").and_then(Value::as_str)?;
                        Some(format!("{name}={value}"))
                    })
                    .collect();
                if !pairs.is_empty() {
                    return pairs.join("; ");
                }
            }
        }
        return String::new();
    }
    pw::normalize_cookie_header(raw, Some("__Secure-next-auth.session-token"))
}

/// Zed: provider-shaped request via the existing translators, raw
/// NDJSON events converted back to OpenAI chunks (oracle
/// `buildProviderRequest` / `convertProviderEvent`).
async fn zed_chat_attempt(
    state: &AppState,
    target: &ResolvedChatTarget,
    connection: &Value,
    psd: &Value,
    base: Option<String>,
    body: &Value,
    is_stream: bool,
) -> ChatAttempt {
    let creds = pc::ZedCredentials {
        user_id: psd_field(psd, &["userId"]).unwrap_or_default(),
        access_token: {
            let access = access_token_of(connection);
            if !access.is_empty() {
                access
            } else {
                api_key_of(connection)
            }
        },
        organization_id: psd_field(psd, &["organizationId"]),
        system_id: psd_field(psd, &["systemId"]),
    };
    let explicit = psd_field(psd, &["zedProvider", "provider"]);
    let wire = openproxy_providers::executors_zed::normalize_zed_provider(
        explicit.as_ref().map(|value| json!(value)).as_ref(),
        Some(&json!(target.model)),
    );
    let model_v = json!(target.model);
    let stream_v = json!(true);
    let empty = json!({});
    let provider_request = match wire {
        openproxy_providers::executors_zed::ZedProvider::Anthropic => {
            openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request(
                &model_v, body, &stream_v, &empty,
            )
        }
        openproxy_providers::executors_zed::ZedProvider::Google => {
            openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_request(
                &model_v,
                body,
                &stream_v,
                &empty,
                &empty,
            )
            .map(|mut request| {
                // Zed's Gemini backend uses Vertex safety vocabulary;
                // drop client safetySettings (oracle zed.js).
                if let Some(obj) = request.as_object_mut() {
                    obj.remove("safetySettings");
                }
                request
            })
        }
        openproxy_providers::executors_zed::ZedProvider::OpenAi => {
            openproxy_translate::responses::openai_responses_request::openai_to_open_ai_responses_request(
                &model_v, body, &stream_v, &empty, &empty,
            )
            .map(|mut request| {
                if let Some(obj) = request.as_object_mut() {
                    obj.insert("model".to_string(), json!(target.model));
                    obj.insert("stream".to_string(), json!(true));
                    obj.remove("_toolNameMap");
                }
                request
            })
        }
        openproxy_providers::executors_zed::ZedProvider::XAi => {
            let mut request = body.clone();
            if let Some(obj) = request.as_object_mut() {
                obj.insert("model".to_string(), json!(target.model));
                obj.insert("stream".to_string(), json!(true));
            }
            Ok(request)
        }
    };
    let provider_request = match provider_request {
        Ok(request) => request,
        Err(error) => {
            return ChatAttempt::local_error(
                StatusCode::BAD_GATEWAY,
                &format!("Zed provider request translation failed: {error}"),
            );
        }
    };
    let thread_id = body
        .get("thread_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| psd_field(psd, &["_clientSessionId", "clientSessionId"]));
    let prompt_id = body
        .get("prompt_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let events = match pc::zed_completions(
        &creds,
        &target.model,
        wire.as_str(),
        provider_request,
        thread_id.as_deref(),
        prompt_id.as_deref(),
        base.as_deref(),
    )
    .await
    {
        Ok(events) => events,
        Err(error) => return transport_error_attempt(state, target, error),
    };
    // Convert provider events to OpenAI chunks.
    let mut chunks: Vec<Value> = Vec::new();
    let mut convert_state = json!({});
    for event in &events {
        match wire {
            openproxy_providers::executors_zed::ZedProvider::Anthropic => {
                if let Ok(translated) =
                    openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response(
                        event,
                        &convert_state,
                        &crate::anthropic_now_entropy(),
                    )
                {
                    convert_state = translated.get("state").cloned().unwrap_or_else(|| json!({}));
                    match translated.get("response").cloned().unwrap_or(Value::Null) {
                        Value::Array(items) => chunks.extend(items),
                        Value::Null => {}
                        other => chunks.push(other),
                    }
                }
            }
            openproxy_providers::executors_zed::ZedProvider::Google => {
                chunks.extend(crate::convert_stream_event(
                    crate::TranslatedKind::Gemini,
                    event,
                    &mut convert_state,
                    &target.model,
                ));
            }
            openproxy_providers::executors_zed::ZedProvider::OpenAi => {
                chunks.extend(crate::convert_stream_event(
                    crate::TranslatedKind::Responses,
                    event,
                    &mut convert_state,
                    &target.model,
                ));
            }
            openproxy_providers::executors_zed::ZedProvider::XAi => {
                if event.get("choices").is_some() {
                    chunks.push(event.clone());
                } else if let Some(text) = event
                    .pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
                {
                    chunks.push(json!({
                        "id": "chatcmpl-zed",
                        "object": "chat.completion.chunk",
                        "created": now_epoch_ms() / 1000,
                        "model": target.model,
                        "choices": [{ "index": 0, "delta": { "content": text }, "finish_reason": null }],
                    }));
                }
            }
        }
    }
    record_account_outcome(&state.store, target, 200, "");
    let completion = aggregate_chat_chunks(&chunks, &target.model);
    record_v1_usage(
        &state.store,
        target,
        &completion,
        StatusCode::OK,
        "/v1/chat/completions",
    );
    if is_stream {
        let mut sse = String::new();
        for chunk in &chunks {
            sse.push_str(&format!(
                "data: {}\n\n",
                serde_json::to_string(chunk).unwrap_or_default()
            ));
        }
        if chunks.is_empty() {
            sse.push_str(&crate::synthesize_chat_sse(&completion, &target.model));
        } else {
            sse.push_str("data: [DONE]\n\n");
        }
        let mut resp = (StatusCode::OK, sse).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        ChatAttempt::Done(resp)
    } else {
        let mut resp = (StatusCode::OK, Json(completion)).into_response();
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        ChatAttempt::Done(resp)
    }
}

// ---------------------------------------------------------------------------
// Speech (google-tts / edge-tts / local-device)
// ---------------------------------------------------------------------------

pub(crate) async fn precise_speech_attempt(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
) -> Option<ChatAttempt> {
    if !matches!(
        target.native_format.as_str(),
        "speech-google-tts" | "speech-edge-tts" | "speech-local-device"
    ) {
        return None;
    }
    let connection = conn(&target);
    let psd = psd_of(&connection);
    let base = base_override(&psd);
    let text = body
        .get("input")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let voice = body
        .get("voice")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| psd_field(&psd, &["voiceId"]));
    let result: Result<(String, &'static str), TransportError> = match target.provider.as_str() {
        "google-tts" => {
            // Oracle synthesize(text, model): model is the language.
            let lang = if target.model.len() <= 12
                && target
                    .model
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || c == '-')
            {
                Some(target.model.clone())
            } else {
                voice.clone()
            };
            pm::google_tts_synthesize(&text, lang.as_deref(), base.as_deref()).await
        }
        "edge-tts" => {
            let voice_id = voice.or_else(|| {
                target
                    .model
                    .contains("Neural")
                    .then(|| target.model.clone())
            });
            pm::edge_tts_synthesize(&text, voice_id.as_deref(), base.as_deref()).await
        }
        _ => {
            // local-device: sync host synthesizer.
            let voice_id = voice;
            match tokio::task::spawn_blocking(move || {
                pm::local_device_synthesize(&text, voice_id.as_deref())
            })
            .await
            {
                Ok(result) => result,
                Err(error) => Err(TransportError::new(
                    502,
                    format!("local-device task failed: {error}"),
                )),
            }
        }
    };
    Some(match result {
        Ok((base64_audio, format)) => match crate::b64_decode(&base64_audio) {
            Some(bytes) if !bytes.is_empty() => {
                let content_type = match format {
                    "wav" => "audio/wav",
                    _ => "audio/mpeg",
                };
                media_audio_success(state, &target, bytes, content_type)
            }
            _ => {
                let message = format!("{} TTS returned no audio", target.provider);
                let should_fallback = record_account_outcome(&state.store, &target, 502, &message);
                ChatAttempt::from_response(
                    v1_chat_error(StatusCode::BAD_GATEWAY, &message),
                    should_fallback,
                    message,
                )
            }
        },
        Err(error) => transport_error_attempt(state, &target, error),
    })
}

// ---------------------------------------------------------------------------
// Images (comfyui / grok-web / uc-web / veoaifree-web /
// chatgpt-web / gemini-web / muse-web)
// ---------------------------------------------------------------------------

fn artifacts_to_items(artifacts: Vec<pm::MediaArtifact>) -> Vec<Value> {
    artifacts
        .into_iter()
        .map(|artifact| match artifact {
            pm::MediaArtifact::Url(url) => json!({ "url": url }),
            pm::MediaArtifact::Base64 { b64, .. } => json!({ "b64_json": b64 }),
        })
        .collect()
}

fn input_image(body: &Value) -> Option<String> {
    body.get("image")
        .and_then(Value::as_str)
        .or_else(|| body.get("image_url").and_then(Value::as_str))
        .or_else(|| {
            body.get("images")
                .and_then(Value::as_array)
                .and_then(|items| items.first())
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

/// Shared precise media generation (image or video artifacts).
/// Returns artifacts; UC rotated cookie is persisted here.
/// Boxed non-inlined boundary (round 39 binary trim, same pattern
/// as `precise_chat_attempt`): the plain `async fn` poll was
/// cloned into 5 codegen units (278,062 B total in the retained
/// release rlib). Behavior is unchanged apart from one
/// allocation per call, on a path that already does upstream
/// media generation.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn precise_media_generate<'a>(
    state: &'a AppState,
    provider: &'a str,
    connection: &'a Value,
    model: &'a str,
    kind: &'a str,
    prompt: &'a str,
    size: Option<&'a str>,
    duration: Option<f64>,
    resolution: Option<&'a str>,
    n: u32,
    image: Option<&'a str>,
) -> Pin<Box<dyn Future<Output = Result<Vec<pm::MediaArtifact>, TransportError>> + Send + 'a>> {
    Box::pin(precise_media_generate_inner(
        state, provider, connection, model, kind, prompt, size, duration, resolution, n, image,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn precise_media_generate_inner(
    state: &AppState,
    provider: &str,
    connection: &Value,
    model: &str,
    kind: &str,
    prompt: &str,
    size: Option<&str>,
    duration: Option<f64>,
    resolution: Option<&str>,
    n: u32,
    image: Option<&str>,
) -> Result<Vec<pm::MediaArtifact>, TransportError> {
    let psd = psd_of(connection);
    let base = base_override(&psd);
    match provider {
        "comfyui" => {
            let options = pm::ComfyUiOptions {
                base_url: base.clone(),
                checkpoint: psd_field(&psd, &["checkpoint"]),
                workflow: psd.get("workflow").filter(|w| w.is_object()).cloned(),
                poll_interval: Duration::from_millis(
                    psd.get("pollIntervalMs")
                        .and_then(Value::as_u64)
                        .unwrap_or(1_000),
                ),
                ..Default::default()
            };
            let images = pm::comfyui_generate(prompt, Some(model), size, n, &options).await?;
            Ok(images
                .into_iter()
                .map(|(b64, mime)| pm::MediaArtifact::Base64 { b64, mime })
                .collect())
        }
        "grok-web" => {
            let endpoint = endpoint_override(
                base.clone(),
                "/rest/app-chat/conversations/new",
                "conversations/new",
            );
            let asset_base = psd_field(&psd, &["assetBaseUrl"]).or_else(|| base.clone());
            pc::grok_web_media(
                &credential_of(connection),
                kind,
                prompt,
                size,
                duration,
                n,
                endpoint.as_deref(),
                asset_base.as_deref(),
            )
            .await
        }
        "uc-web" => {
            let options = pc::UcOptions {
                clerk_base: psd_field(&psd, &["clerkBaseUrl"]).or_else(|| base.clone()),
                api_base: psd_field(&psd, &["apiBaseUrl"]).or_else(|| base.clone()),
                signed_url_base: psd_field(&psd, &["signedUrlBaseUrl"]),
                poll_interval: Duration::from_millis(
                    psd.get("pollIntervalMs")
                        .and_then(Value::as_u64)
                        .unwrap_or(5_000),
                ),
                ..Default::default()
            };
            let (artifacts, rotated) = pc::uc_web_media(
                &credential_of(connection),
                kind,
                prompt,
                Some(model),
                size,
                duration,
                resolution,
                image,
                &options,
            )
            .await?;
            if let Some(cookie) = rotated {
                persist_api_key(state, connection, &cookie);
            }
            Ok(artifacts)
        }
        "veoaifree-web" => {
            let options = pm::VeoOptions {
                base_url: base.clone(),
                poll_interval: Duration::from_millis(
                    psd.get("pollIntervalMs")
                        .and_then(Value::as_u64)
                        .unwrap_or(20_000),
                ),
                max_polls: psd.get("maxPolls").and_then(Value::as_u64).unwrap_or(30) as u32,
            };
            pm::veo_free_generate(prompt, kind, size, &options).await
        }
        "chatgpt-web" => {
            // Plain-HTTP picture_v2; credential/token resolution
            // exactly as the chat arm (storageState/cookie +
            // access-token fetch). A sentinel Turnstile demand
            // (precise 501) retries via the browser fallback
            // ; no cookie/browser
            // keeps the precise 501.
            let raw = psd_field(&psd, &["storageState"])
                .or_else(|| psd.get("storageState").map(|value| value.to_string()))
                .unwrap_or_else(|| api_key_of(connection));
            let cookie = chatgpt_cookie(&raw);
            let access_token = if cookie.is_empty() && !access_token_of(connection).is_empty() {
                access_token_of(connection)
            } else {
                pw::chatgpt_fetch_access_token(&cookie, base.as_deref()).await?
            };
            let poll = Duration::from_millis(
                psd.get("pollIntervalMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(5_000),
            );
            let options = dw::ChatGptImageOptions {
                base_url: base.clone(),
                poll_initial: poll,
                poll_interval: poll,
                ..Default::default()
            };
            let media = match dw::chatgpt_web_image(
                &access_token,
                &cookie,
                prompt,
                size,
                n,
                &options,
            )
            .await
            {
                Err(error) if pw::is_chatgpt_turnstile_error(&error) && !cookie.is_empty() => {
                    match dom_lease("chatgpt-web", connection).await {
                        Ok(mut lease) => {
                            let endpoint = lease.session().cdp_http_url.clone();
                            let browser_options = chatgpt_browser_options(&psd);
                            let fallback = dw::chatgpt_web_image_browser(
                                &endpoint,
                                &cookie,
                                prompt,
                                size,
                                n,
                                &browser_options,
                                &options,
                            )
                            .await;
                            if fallback.as_ref().is_err_and(|e| e.status == 502) {
                                lease.discard();
                            }
                            fallback?
                        }
                        Err(_) => return Err(error),
                    }
                }
                other => other?,
            };
            Ok(dom_media_artifacts(media))
        }
        "gemini-web" => {
            let cookie = gemini_cookie(connection, &psd);
            let mut lease = dom_lease("gemini-web", connection).await?;
            let endpoint = lease.session().cdp_http_url.clone();
            let options = gemini_options(&psd);
            let prompt = prompt.to_string();
            let size = size.map(str::to_string);
            let result = tokio::task::spawn_blocking(move || {
                dw::gemini_web_image(&endpoint, &cookie, &prompt, size.as_deref(), n, &options)
            })
            .await
            .map_err(|e| TransportError::new(500, e.to_string()))
            .and_then(|r| r);
            if result.as_ref().is_err_and(|e| e.status == 502) {
                lease.discard();
            }
            Ok(dom_media_artifacts(result?))
        }
        "muse-web" => {
            // Image and video share this arm (`kind` selects);
            // session renewal + rotated-cookie persistence are
            // inside `muse_web_media` / here respectively.
            let cookie = muse_cookie(connection, &psd);
            let mut lease = dom_lease("muse-web", connection).await?;
            let endpoint = lease.session().cdp_http_url.clone();
            let options = muse_options(&psd);
            let input_images: Vec<String> = image.map(|i| vec![i.to_string()]).unwrap_or_default();
            let result = dw::muse_web_media(
                &endpoint,
                &cookie,
                kind,
                prompt,
                size,
                duration,
                n,
                &input_images,
                base.as_deref(),
                &options,
            )
            .await;
            match result {
                Ok(r) => {
                    if r.cookie_header != cookie {
                        persist_api_key(state, connection, &r.cookie_header);
                    }
                    Ok(dom_media_artifacts(r.media))
                }
                Err(error) => {
                    if error.status == 502 {
                        lease.discard();
                    }
                    Err(error)
                }
            }
        }
        _ => Err(TransportError::new(
            501,
            format!("{provider} has no precise media transport"),
        )),
    }
}

pub(crate) async fn precise_images_attempt(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
) -> Option<ChatAttempt> {
    if !matches!(
        target.native_format.as_str(),
        "image-comfyui"
            | "image-grok-web"
            | "image-uc-web"
            | "image-veoaifree-web"
            | "image-chatgpt-web"
            | "image-gemini-web"
            | "image-muse-web"
    ) {
        return None;
    }
    let connection = conn(&target);
    let prompt = body
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let size = body.get("size").and_then(Value::as_str).map(str::to_string);
    let n = body.get("n").and_then(Value::as_u64).unwrap_or(1) as u32;
    let image = input_image(&body);
    let result = precise_media_generate(
        state,
        &target.provider,
        &connection,
        &target.model,
        "image",
        &prompt,
        size.as_deref(),
        None,
        body.get("resolution").and_then(Value::as_str),
        n,
        image.as_deref(),
    )
    .await;
    Some(match result {
        Ok(artifacts) => media_json_success(
            state,
            &target,
            image_data_response(artifacts_to_items(artifacts)),
        ),
        Err(error) => transport_error_attempt(state, &target, error),
    })
}

// ---------------------------------------------------------------------------
// Executor video (grok-web / uc-web / veoaifree-web / muse-web)
// ---------------------------------------------------------------------------

/// Synchronous executor video create with account rotation on
/// 401/403/429 only (oracle videoCore credential fallback).
pub(crate) async fn executor_video_create(
    state: &AppState,
    provider: String,
    action: String,
    forward_body: Vec<u8>,
    preferred: Option<String>,
) -> Response {
    if action == "extensions" {
        return v1_video_error(
            StatusCode::BAD_REQUEST,
            &format!(
                "[{provider}] executor video supports 'generations' and 'edits' only (got 'extensions')"
            ),
        );
    }
    let parsed: Value = match serde_json::from_slice(&forward_body) {
        Ok(value) => value,
        Err(_) => {
            return v1_video_error(
                StatusCode::BAD_REQUEST,
                &format!("[{provider}] invalid video request body"),
            );
        }
    };
    let Some(prompt) = parsed
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
    else {
        return v1_video_error(
            StatusCode::BAD_REQUEST,
            &format!("[{provider}] video request requires a prompt"),
        );
    };
    let model = parsed
        .get("model")
        .and_then(Value::as_str)
        .map(|m| {
            m.strip_prefix(&format!("{provider}/"))
                .unwrap_or(m)
                .to_string()
        })
        .unwrap_or_default();
    let size = parsed
        .get("size")
        .and_then(Value::as_str)
        .map(str::to_string);
    let duration = parsed
        .get("seconds")
        .and_then(Value::as_f64)
        .or_else(|| parsed.get("duration").and_then(Value::as_f64));
    let resolution = parsed
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::to_string);
    let image = input_image(&parsed);

    let mut tried: Vec<String> = Vec::new();
    let mut last_error: Option<Response> = None;
    loop {
        let connection = if tried.is_empty() {
            match crate::resolve_video_connection(
                &state.store,
                &provider,
                (!model.is_empty()).then_some(model.as_str()),
                preferred.as_deref(),
            ) {
                Ok(connection) => connection,
                Err((status, message)) => {
                    // veoaifree-web needs no credentials (authType none).
                    if provider == "veoaifree-web" {
                        json!({
                            "id": "noauth",
                            "provider": provider,
                            "authType": "none",
                            "name": "Public",
                            "isActive": true,
                            "providerSpecificData": {},
                        })
                    } else {
                        return last_error.unwrap_or_else(|| v1_video_error(status, &message));
                    }
                }
            }
        } else {
            match select_active_connection_excluding(
                &state.store,
                &provider,
                (!model.is_empty()).then_some(model.as_str()),
                &tried,
            ) {
                Ok(connection) => connection,
                Err(error) => {
                    return last_error.unwrap_or_else(|| {
                        let (st, msg) = error.into_tuple();
                        v1_video_error(st, &msg)
                    });
                }
            }
        };
        let connection_id = conn_id(&connection);
        if let Some(id) = &connection_id {
            tried.push(id.clone());
        }
        let result = precise_media_generate(
            state,
            &provider,
            &connection,
            &model,
            "video",
            &prompt,
            size.as_deref(),
            duration,
            resolution.as_deref(),
            1,
            image.as_deref(),
        )
        .await;
        match result {
            Ok(artifacts) => {
                record_account_outcome_for(
                    &state.store,
                    &provider,
                    (!model.is_empty()).then_some(model.as_str()),
                    Some(&connection),
                    200,
                    "",
                );
                let Some(artifact) = artifacts.into_iter().next() else {
                    return v1_video_error(
                        StatusCode::BAD_GATEWAY,
                        &format!("[{provider}] video generation returned no artifact"),
                    );
                };
                let url = match artifact {
                    pm::MediaArtifact::Url(url) => url,
                    pm::MediaArtifact::Base64 { b64, mime } => {
                        format!("data:{mime};base64,{b64}")
                    }
                };
                let payload = json!({
                    "id": format!("video-{provider}-{}", now_epoch_ms()),
                    "object": "video.generation",
                    "created": now_epoch_ms() / 1000,
                    "model": if model.is_empty() { provider.clone() } else { model.clone() },
                    "status": "completed",
                    "video": { "url": url },
                });
                return v1_video_response(
                    serde_json::to_vec(&payload).unwrap_or_default().into(),
                    StatusCode::OK,
                    Some("application/json"),
                    connection_id.as_deref(),
                    "POST, OPTIONS",
                );
            }
            Err(error) => {
                let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
                let response = v1_video_error(status, &format!("[{provider}] {}", error.message));
                if matches!(error.status, 401 | 403 | 429) && connection_id.is_some() {
                    record_account_outcome_for(
                        &state.store,
                        &provider,
                        (!model.is_empty()).then_some(model.as_str()),
                        Some(&connection),
                        error.status,
                        &error.message,
                    );
                    last_error = Some(response);
                    continue;
                }
                return response;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Translator send: raw target-format execution
// ---------------------------------------------------------------------------

/// Oracle `/api/translator/send` executes the already-target-format
/// body through the provider executor and streams the raw
/// target-format SSE. For plain-HTTP wire formats (openai /
/// anthropic / openai-responses / ollama / gemini / vertex) that is
/// a raw POST to the resolved endpoint with the resolved auth/hook
/// headers — done here, buffered (status known before commit, so
/// the caller can envelope errors). Bespoke formats (precise,
/// deployment, mimo-free, kiro/bedrock/commandcode/cloudcode
/// envelopes) return `None`: the caller falls back to the central
/// chat pipeline with `stream:true`, which yields OpenAI-shaped SSE
/// instead of target-format SSE (documented divergence).
pub(crate) async fn translator_target_send(
    state: &AppState,
    provider: &str,
    model: &str,
    body: &Value,
) -> Option<Response> {
    let mut target = resolve_chat_target(&state.store, &format!("{provider}/{model}")).ok()?;
    if target.deployment
        || !matches!(
            target.native_format.as_str(),
            "openai" | "anthropic" | "openai-responses" | "ollama" | "gemini" | "vertex"
        )
    {
        return None;
    }
    if crate::prepare_target_credentials(state, &mut target)
        .await
        .is_err()
    {
        return None;
    }
    // Oracle: stream = body.stream !== false.
    let stream = body.get("stream").and_then(Value::as_bool) != Some(false);
    let mut upstream_body = body.clone();
    if let Some(obj) = upstream_body.as_object_mut() {
        obj.insert("model".to_string(), json!(model));
        if target.native_format == "gemini" || target.native_format == "vertex" {
            obj.remove("stream");
        } else {
            obj.insert("stream".to_string(), json!(stream));
        }
    }
    let url = if stream && matches!(target.native_format.as_str(), "gemini" | "vertex") {
        crate::stream_variant_url(&target.url, crate::TranslatedKind::Gemini)
    } else {
        target.url.clone()
    };
    let client = crate::shared_http_client(300).ok()?;
    let send = |target: &ResolvedChatTarget| {
        let request = client.post(&url).json(&upstream_body);
        crate::apply_headers(request, &target.send_headers(stream))
    };
    let mut upstream = match send(&target).send().await {
        Ok(response) => response,
        Err(error) => {
            return Some(v1_chat_error(
                StatusCode::BAD_GATEWAY,
                &format!("Translator upstream request failed: {error}"),
            ));
        }
    };
    if crate::v1_target_auth_expired(upstream.status().as_u16()) {
        if let Ok(true) = crate::refresh_v1_target_connection(state, &mut target).await {
            if let Ok(retry) = send(&target).send().await {
                if retry.status().is_success() {
                    upstream = retry;
                }
            }
        }
    }
    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = read_body_capped(upstream, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    record_account_outcome(&state.store, &target, status_code, &text);
    let mut resp = Response::new(axum::body::Body::from(bytes));
    *resp.status_mut() = status;
    let content_type = content_type.unwrap_or_else(|| {
        if stream {
            "text/event-stream".to_string()
        } else {
            "application/json".to_string()
        }
    });
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        resp.headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    Some(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_token_or_api_key_prefers_access_token() {
        // Both present: accessToken wins (trae/windsurf/cursor
        // inline blocks this helper replaces), unlike
        // `credential_of` where apiKey wins.
        let both = json!({ "apiKey": "key", "accessToken": "tok" });
        assert_eq!(access_token_or_api_key(&both), "tok");
        assert_eq!(credential_of(&both), "key");
    }

    #[test]
    fn access_token_or_api_key_falls_back_and_trims() {
        assert_eq!(
            access_token_or_api_key(&json!({ "apiKey": " key " })),
            "key"
        );
        // Blank/whitespace accessToken counts as absent.
        assert_eq!(
            access_token_or_api_key(&json!({ "apiKey": "key", "accessToken": "  " })),
            "key"
        );
        assert_eq!(
            access_token_or_api_key(&json!({ "accessToken": " tok " })),
            "tok"
        );
        assert_eq!(access_token_or_api_key(&json!({})), "");
        assert_eq!(
            access_token_or_api_key(&json!({ "apiKey": 7, "accessToken": null })),
            ""
        );
    }

    #[tokio::test]
    async fn blocking_outcome_passes_through_ok_and_err() {
        let ok = blocking_outcome(|| {
            Ok(pc::ChatOutcome {
                content: "hi".to_string(),
                ..Default::default()
            })
        })
        .await
        .expect("ok outcome");
        assert_eq!(ok.content, "hi");

        let err = blocking_outcome(|| Err(TransportError::new(502, "upstream down")))
            .await
            .expect_err("err outcome");
        assert_eq!(err.status, 502);
        assert_eq!(err.message, "upstream down");
    }

    #[tokio::test]
    async fn blocking_outcome_maps_join_failure_to_500() {
        let err = blocking_outcome(|| panic!("boom"))
            .await
            .expect_err("panic becomes transport error");
        assert_eq!(err.status, 500);
        assert!(!err.message.is_empty());
    }
}
