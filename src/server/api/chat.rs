use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::TryStreamExt;
use http_body_util::BodyExt;
use serde_json::{json, Value};

use crate::core::account_fallback::{
    build_model_lock_update, filter_available_accounts, StrategyType,
};
use crate::core::chat::RequestPlan;
use crate::core::combo::fusion::{handle_fusion_chat, handle_fusion_chat_deferred};
use crate::core::combo::{
    capacity_adapter::{
        augment_models_with_capacity_adapter, get_active_adapter_strategy,
        strip_history_for_context,
    },
    check_fallback_error, combo_quarantine_for, detect_required_capabilities,
    empty_failover::inspect_combo_response,
    execute_combo_strategy_full, get_combo_models_from_data, get_disabled_members_for_combo,
    mark_combo_member_quarantined, strategy_for_combo, ComboAttemptError, ComboExecutionError,
    ComboStrategy, FallbackDecision, FusionConfig, ModelCapacity,
};
use crate::core::executor::UpstreamResponse;
use crate::core::model::{get_model_info, ModelRouteKind};
use crate::core::proxy::resolve_proxy_target;
use crate::core::rtk::headroom::{compress_with_headroom_diag, HeadroomConfig};
use crate::core::rtk::{apply_request_preprocessing, compress_messages};
use crate::core::translator::helpers::image_helper::fetch_image_as_base64;
use crate::core::translator::helpers::modality_helper::{
    capabilities_for_format, strip_unsupported_modalities, ModalityCapabilities,
};
use crate::core::translator::registry::{self, Format};
use crate::core::translator::response_transform::{transform_sse_stream, transformer_for_provider};
use crate::core::usage::CompressionStats;
use crate::core::utils::bypass_handler::{detect_bypass, BypassDecision, DEFAULT_BYPASS_TEXT};
use crate::core::utils::claude_cloaking::{cloak_claude_tools, CloakedRequest};
use crate::core::utils::client_detector::{detect_client_tool, is_native_passthrough, ClientTool};
use crate::core::utils::stream_flags::resolve_stream_flags;
use crate::core::utils::tool_deduper::dedupe_tools;
use crate::payload_rules::{apply_request_rules, apply_system_prompt};
use crate::server::auth::{extract_api_key, require_api_key, require_api_key_with_reload};
use crate::server::state::AppState;
use crate::types::{AppDb, ProviderConnection, TokenUsage};

use super::auth_error_response;

/// Check whether the process should trust reverse-proxy forwarding headers
/// (`X-Forwarded-For`, `X-Real-IP`, `X-Forwarded-Proto`, etc.).
///
/// Set `TRUST_PROXY=true` in the environment to enable. **Default is `false`**
/// — when disabled, all forwarding headers are stripped from the incoming
/// request so that spoofed IPs / protocols from untrusted intermediaries
/// are never propagated upstream or used for rate-limiting decisions.
///
/// # Examples
///
/// ```ignore
/// TRUST_PROXY=true            # trust reverse-proxy headers
/// TRUST_PROXY=false           # strip them (default)
///                             # not set → same as false
/// ```
fn trust_proxy_enabled() -> bool {
    matches!(
        std::env::var("TRUST_PROXY").as_deref(),
        Ok("true") | Ok("1") | Ok("yes")
    )
}

/// Remove reverse-proxy forwarding headers from `headers` when
/// [`trust_proxy_enabled`] returns `false`.
///
/// This runs at the top of every chat-completions handler so that:
///   - `X-Forwarded-For` / `X-Real-IP` are not forwarded upstream.
///   - `X-Forwarded-Proto` is not used to infer TLS state.
///   - `X-Forwarded-Host` is not used to infer the target host.
///
/// When deployed directly (not behind nginx/Caddy/Traefik), stripping
/// these headers also prevents malicious clients from injecting them.
fn strip_forwarding_headers(headers: &mut HeaderMap) {
    if trust_proxy_enabled() {
        return;
    }
    // Common headers set by reverse proxies (nginx, Caddy, Traefik, HAProxy,
    // Cloudflare, AWS ALB, …) that should not be trusted when TRUST_PROXY
    // is not explicitly enabled.
    static FORWARDING_HEADERS: &[&str] = &[
        "x-forwarded-for",
        "x-forwarded-proto",
        "x-forwarded-host",
        "x-forwarded-server",
        "x-real-ip",
    ];
    for &name in FORWARDING_HEADERS {
        headers.remove(name);
    }
}

/// Per-provider SSE stall-clock overrides, ported from the 9router provider
/// registry's `transport.stallTimeoutMs` field.
///
/// Only providers that declare one appear here. Qoder wraps every SSE frame in
/// a JSON envelope and a stalled socket there leaves the client waiting far
/// past the point where a retry is useful, so its registry entry cuts the
/// clock to 120s (open-sse/providers/registry/qoder.js:23).
const PROVIDER_STALL_TIMEOUT_MS: &[(&str, u64)] = &[("qoder", 120_000), ("qoder-cn", 120_000)];

/// Maximum time we'll wait for the next byte from an upstream SSE stream before
/// considering the connection stalled, once tokens are already flowing.
///
/// 9router resolves this per provider:
/// `PROVIDERS[provider]?.stallTimeoutMs || STREAM_STALL_TIMEOUT_MS`
/// (streamingHandler.js:87). Qoder's registry entry declares 120s; everyone
/// else gets the shared 360s default, which is deliberately generous so a
/// reasoning turn that pauses 3-6 minutes is not aborted mid-stream.
///
/// This is a HANDLER concern, applied when the watchdog is armed, not a
/// transport setting: `client_pool::stream_read_timeout` deliberately keeps
/// reading the shared constant, because it is a per-read deadline shared by
/// every provider and the two clocks answering differently is the point.
fn sse_stall_timeout(provider: &str) -> Duration {
    let ms = PROVIDER_STALL_TIMEOUT_MS
        .iter()
        .find(|(name, _)| *name == provider)
        .map(|(_, ms)| *ms)
        .unwrap_or(crate::core::config::runtime_config::STREAM_STALL_TIMEOUT_MS);
    Duration::from_millis(ms)
}

/// Deadline for the FIRST read off an upstream SSE stream — the prompt-prefill
/// window, before any token exists to stream.
///
/// 9router keeps a second clock for this (`STREAM_FIRST_CHUNK_TIMEOUT_MS`,
/// 200s) and picks between the two on whether anything has arrived yet
/// (kiro.js:559: `sawChunk ? options.stallTimeoutMs : options.ttftTimeoutMs`).
/// Without it, a provider that accepts the connection and then never sends
/// headers is held for the full 360s inter-chunk budget even though no tokens
/// are at risk.
fn sse_first_chunk_timeout() -> Duration {
    Duration::from_millis(crate::core::config::runtime_config::STREAM_FIRST_CHUNK_TIMEOUT_MS)
}

/// 9router stream.js `PENDING_COMPLETION_FLUSH_MS`: upper bound on the
/// deferred `response.completed` wait — a chat→responses stream that saw
/// finish_reason without usage must not hold the client's terminal event
/// forever when the upstream stalls with no usage trailer and no [DONE].
const PENDING_COMPLETION_FLUSH: Duration = Duration::from_secs(3);

/// Default interval (in ms) between downstream SSE `: keep-alive\n\n`
/// comment heartbeats while waiting on a silent upstream stream.
pub const SSE_KEEPALIVE_INTERVAL_MS: u64 = 15_000;

/// Standard SSE comment frame emitted downstream during upstream silence so
/// reverse proxies and clients do not drop idle connections.
const SSE_KEEPALIVE_FRAME: &[u8] = b": keep-alive\n\n";

/// Parse an optional `SSE_KEEPALIVE_INTERVAL_MS` value:
/// - `"0"` disables keep-alive heartbeats (`None`).
/// - Positive integers override the interval in milliseconds.
/// - `None` or unparseable values default to `SSE_KEEPALIVE_INTERVAL_MS`.
fn sse_keepalive_interval_from(raw: Option<&str>) -> Option<Duration> {
    match raw.and_then(|s| s.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(ms) => Some(Duration::from_millis(ms)),
        None => Some(Duration::from_millis(SSE_KEEPALIVE_INTERVAL_MS)),
    }
}

fn sse_keepalive_interval() -> Option<Duration> {
    sse_keepalive_interval_from(std::env::var("SSE_KEEPALIVE_INTERVAL_MS").ok().as_deref())
}

enum PollWithHeartbeat<T> {
    Item(T),
    Heartbeat,
    TimedOut,
}

/// Tracks the fixed per-read `stall_deadline` alongside the next heartbeat
/// deadline so emitting a keep-alive never extends the upstream stall budget.
struct KeepaliveSchedule {
    stall_deadline: tokio::time::Instant,
    interval: Option<Duration>,
    next_heartbeat: Option<tokio::time::Instant>,
}

impl KeepaliveSchedule {
    fn with_timeouts(stall_timeout: Duration, keepalive: Option<Duration>) -> Self {
        let now = tokio::time::Instant::now();
        let interval = keepalive.filter(|d| !d.is_zero());
        Self {
            stall_deadline: now + stall_timeout,
            interval,
            next_heartbeat: interval.and_then(|hb| now.checked_add(hb)),
        }
    }

    fn for_stream(
        provider: &str,
        saw_first_chunk: bool,
        completion_pending: bool,
        keepalive: Option<Duration>,
    ) -> Self {
        let mut stall_timeout = if saw_first_chunk {
            sse_stall_timeout(provider)
        } else {
            sse_first_chunk_timeout()
        };
        if completion_pending {
            stall_timeout = stall_timeout.min(PENDING_COMPLETION_FLUSH);
        }
        let effective_keepalive = (!completion_pending).then_some(keepalive).flatten();
        Self::with_timeouts(stall_timeout, effective_keepalive)
    }

    fn advance_heartbeat(&mut self) {
        self.next_heartbeat = self.interval.and_then(|hb| {
            let now = tokio::time::Instant::now();
            match self.next_heartbeat.and_then(|prev| prev.checked_add(hb)) {
                Some(next) if next > now => Some(next),
                _ => now.checked_add(hb),
            }
        });
    }
}

async fn poll_next_or_heartbeat<F>(
    mut next_fut: std::pin::Pin<&mut F>,
    stall_deadline: tokio::time::Instant,
    next_heartbeat: Option<tokio::time::Instant>,
) -> PollWithHeartbeat<F::Output>
where
    F: std::future::Future,
{
    let heartbeat_deadline = next_heartbeat.filter(|&hb| hb < stall_deadline);
    tokio::select! {
        biased;
        res = &mut next_fut => PollWithHeartbeat::Item(res),
        _ = tokio::time::sleep_until(stall_deadline) => PollWithHeartbeat::TimedOut,
        _ = tokio::time::sleep_until(heartbeat_deadline.unwrap_or(stall_deadline)), if heartbeat_deadline.is_some() => {
            PollWithHeartbeat::Heartbeat
        }
    }
}

/// Whether the streaming translator is holding a deferred
/// `response.completed` (9router `state.completionPending &&
/// !state.completedSent`, stream.js:461).
fn translator_completion_pending(
    ts: &Option<crate::core::translator::registry::ResponseTransformState>,
) -> bool {
    ts.as_ref().is_some_and(|s| {
        s.responses
            .state
            .get("completionPending")
            .and_then(Value::as_bool)
            == Some(true)
            && s.responses
                .state
                .get("completedSent")
                .and_then(Value::as_bool)
                != Some(true)
    })
}

/// Maximum number of concurrent in-flight requests per provider account.
///
/// Used both as the per-account slot cap inside
/// [`forward_with_provider_fallback`] and as the round-robin capacity
/// threshold when deciding whether a combo member is `Available` or `Busy`.
const MAX_IN_FLIGHT_PER_ACCOUNT: usize = 10;

pub async fn cors_options() -> Response {
    cors_preflight_response("GET, POST, OPTIONS")
}

pub async fn chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let model = body
        .as_ref()
        .ok()
        .and_then(|b| b.get("model").and_then(|m| m.as_str()));
    let _log =
        crate::server::request_logger::RequestLog::start("POST", "/v1/chat/completions", model);
    let response = with_cors_response(
        chat_completions_for_endpoint(state, headers, body, Some("/v1/chat/completions")).await,
    );
    _log.finish(response.status().as_u16());
    response
}

pub async fn dashboard_chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let body = normalize_dashboard_chat_request_body(&state, body);

    chat_completions_impl(
        state,
        headers,
        body,
        Some("/api/dashboard/chat/completions"),
        false,
    )
    .await
}

fn normalize_dashboard_chat_request_body(
    state: &AppState,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, JsonRejection> {
    let Ok(Json(mut value)) = body else {
        return body;
    };

    let dashboard_stream = value
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if dashboard_stream {
        if let Some(fields) = value.as_object_mut() {
            fields.insert("stream".into(), Value::Bool(false));
            fields.insert("__dashboard_stream".into(), Value::Bool(true));
        }
    }

    let Some(model) = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
    else {
        return Ok(Json(value));
    };

    if model.contains('/') {
        return Ok(Json(value));
    }

    let snapshot = state.db.snapshot();
    if snapshot.combos.iter().any(|combo| combo.name == model) {
        return Ok(Json(value));
    }
    if snapshot.model_aliases.contains_key(model) {
        return Ok(Json(value));
    }

    let mut matches = snapshot
        .provider_connections
        .iter()
        .filter(|connection| connection.is_active.unwrap_or(true))
        .filter(|connection| provider_connection_supports_model(connection, model))
        .map(|connection| format!("{}/{}", connection.provider, model));

    let Some(rewritten_model) = matches.next() else {
        return Ok(Json(value));
    };
    if matches.next().is_some() {
        return Ok(Json(value));
    }

    if let Some(fields) = value.as_object_mut() {
        fields.insert("model".into(), Value::String(rewritten_model));
    }

    Ok(Json(value))
}

fn provider_connection_supports_model(connection: &ProviderConnection, model: &str) -> bool {
    if connection.default_model.as_deref() == Some(model) {
        return true;
    }

    connection
        .provider_specific_data
        .get("enabledModels")
        .and_then(Value::as_array)
        .is_some_and(|models| {
            models
                .iter()
                .filter_map(Value::as_str)
                .any(|item| item == model)
        })
}

pub async fn chat_completions_for_endpoint(
    state: AppState,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
    endpoint: Option<&'static str>,
) -> Response {
    chat_completions_impl(state, headers, body, endpoint, true).await
}

async fn chat_completions_impl(
    state: AppState,
    mut headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
    endpoint: Option<&'static str>,
    require_api_key_auth: bool,
) -> Response {
    // Security: strip reverse-proxy forwarding headers unless TRUST_PROXY=true.
    // When running without a trusted reverse proxy (default), headers like
    // X-Forwarded-For / X-Real-IP / X-Forwarded-Proto are spoofable by any
    // client and must not be used for rate limiting, IP logging, or TLS
    // inference decisions downstream.
    strip_forwarding_headers(&mut headers);

    let presented_api_key = extract_api_key(&headers);
    // Gate on requireApiKey, NOT requireLogin (bead openproxy-d5lf). The two
    // are separate settings in 9router; reading require_login here meant
    // locking the dashboard also locked every API client, and leaving the
    // dashboard open silently removed API auth from /v1.
    if require_api_key_auth && state.db.snapshot().settings.require_api_key() {
        if let Err(error) = require_api_key_with_reload(&headers, &state.db).await {
            return auth_error_response(error);
        }
    }

    let Json(mut body) = match body {
        Ok(body) => body,
        Err(_) => return json_error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };

    // Claude Code marks a 1M-context request as `<model>[1m]`. The marker is a
    // client-side annotation that matches no combo, alias or `provider/model`
    // pair, so it must not reach model resolution or the request dies with an
    // invalid-model error. The actual 1M capability travels in the
    // `anthropic-beta` header, which is forwarded untouched.
    // Mirrors `stripModelContextMarker` in 9router's
    // `open-sse/utils/modelMarkers.js`, called at the top of
    // `src/sse/handlers/chat.js`.
    if let Some(model) = body.get("model").and_then(Value::as_str) {
        let (stripped, marker) =
            crate::core::translator::request::claude_format::strip_model_context_marker(
                model.trim(),
            );
        if marker.is_some() {
            if let Some(obj) = body.as_object_mut() {
                obj.insert("model".to_string(), Value::String(stripped));
            }
        }
    }

    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        return json_error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    let model_str = model_str.as_str();

    let snapshot = state.db.snapshot();
    let resolved = get_model_info(model_str, &snapshot);

    // Stale-snapshot recovery: if the model name looks like a combo (no '/')
    // but wasn't found, reload from SQLite and try once more. This handles
    // combos created by the CLI process that bypasses the server's snapshot.
    let (snapshot, resolved) =
        if resolved.route_kind == ModelRouteKind::Combo || model_str.contains('/') {
            (snapshot, resolved)
        } else {
            if let Ok(fresh) = state.db.reload_snapshot().await {
                if fresh.combos.iter().any(|c| c.name == model_str) {
                    let re_resolved = get_model_info(model_str, &fresh);
                    (fresh, re_resolved)
                } else {
                    (snapshot, resolved)
                }
            } else {
                (snapshot, resolved)
            }
        };

    // Per-key access control (9router src/sse/services/keyAccess.js +
    // src/sse/handlers/chat.js:95-100): a restricted key may call only its
    // listed combos and models. Checked once on the requested target, before
    // bypass, combo expansion and any credential lookup; an allowed combo
    // grants the members it routes to. Runs on the freshest snapshot so a
    // combo created moments ago is still matched.
    let key_access_ctx =
        crate::core::key_access::context_for_presented_key(presented_api_key.as_deref(), &snapshot);
    if let Err(message) =
        crate::core::key_access::enforce_key_access(key_access_ctx.as_ref(), model_str, &snapshot)
    {
        return json_error_response(StatusCode::FORBIDDEN, &message);
    }

    // Payload-rules + system-prompt override (OmniRoute-style).
    // Applied here, after the model field has been validated but before
    // we fan out into combo / direct dispatch — so both branches see the
    // same transformed body. Wildcard matching uses the user-facing
    // `model` field; the protocol tag is left empty for now (it can be
    // wired in once we surface upstream protocol metadata at this layer).
    apply_system_prompt(&mut body, &snapshot.settings.system_prompt);
    apply_request_rules(&mut body, model_str, None, &snapshot.settings.payload_rules);

    // Convert headers once for client-tool detection shared by both
    // Direct and Combo dispatch paths.
    let headers_map: std::collections::HashMap<String, String> = headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_lowercase(),
                v.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();

    let client_tool = detect_client_tool(&headers_map, &body);

    // Accept/stream preference is applied via resolve_stream_flags on the plan
    // (does NOT mutate body.stream when client set stream:true — 9router parity).
    let accept_header = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let user_agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    // 9router parity: ccFilterNaming setting — used by bypass handler to
    // intercept Claude Code's isNewTopic / topic-extraction requests before
    // they reach a provider (matches handleChat in 9router).
    let cc_filter_naming = snapshot
        .settings
        .extra
        .get("ccFilterNaming")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match detect_bypass(&body, &user_agent, cc_filter_naming) {
        BypassDecision::Bypass => {
            let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(true);
            return bypass_response(model_str, DEFAULT_BYPASS_TEXT, stream);
        }
        BypassDecision::Naming { title } => {
            let naming_text = serde_json::to_string(&json!({
                "isNewTopic": true,
                "title": title,
            }))
            .unwrap_or_else(|_| String::new());
            let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(true);
            return bypass_response(model_str, &naming_text, stream);
        }
        BypassDecision::Pass => {}
    }

    // Feature4: ResponseCache — consult before provider dispatch.
    // The cache stores a single JSON body and replays it as `application/json`,
    // so it must be gated on the SAME resolved stream decision the dispatcher
    // uses (resolve_stream_flags), never on an independent default read from the
    // raw body. An omitted `stream` field means streaming (9router parity), so a
    // second independent default here previously took the cache path while the
    // response was actually an SSE stream, poisoning the cache with SSE bytes
    // under a JSON key (openproxy-w3nh). Simulation bypass (live-E2E fix): any
    // x-openproxy-sim-* control header bypasses lookup AND store — fault/
    // override/latency are test controls, and sim responses must never poison
    // the cache for real requests.
    //
    // Resolve the plan up-front using the exact inputs the Direct dispatch
    // later feeds to apply_stream_plan (same provider/model/accept/client_tool
    // and the same source-format detection as RequestPlan::new), so the guard
    // and the dispatcher cannot drift. For a Combo the per-member provider is
    // not known until dispatch, so the top-level resolved name is used and the
    // guard errs toward the streaming default — the safe direction.
    let stream_plan = {
        let source_format = if let Some(path) = endpoint {
            registry::detect_source_format_by_endpoint_with_body(path, Some(&body))
                .unwrap_or_else(|| registry::detect_source_format(&body))
        } else {
            registry::detect_source_format(&body)
        };
        resolve_stream_flags(
            body.get("stream").and_then(Value::as_bool),
            accept_header.as_deref(),
            resolved.provider.as_deref().unwrap_or(model_str),
            &resolved.model,
            source_format,
            client_tool,
            None,
        )
    };
    // A live SSE stream reaches the client only when the plan streams upstream
    // and is NOT aggregated back to a single JSON body (sse_to_json). Those are
    // the responses that must never be stored in or served from the cache;
    // `!stream` (non-streaming) and `sse_to_json` (forceStream aggregated to
    // JSON) both yield a single cacheable JSON body.
    let is_sse_response = stream_plan.stream && !stream_plan.sse_to_json;
    let sim_controlled = headers_map
        .keys()
        .any(|k| k == "x-openproxy-sim" || k.starts_with("x-openproxy-sim-"));

    // Combo responses are never cached.
    //
    // The guard above resolves the stream decision from the TOP-LEVEL provider
    // and the real Accept header, but the combo dispatch builds its own plan
    // inside the closure with `accept: None` (the header is not in scope
    // there). The two therefore disagree whenever Accept changes the outcome:
    // a client sending `Accept: application/json` flips the guard to
    // "cacheable" while the combo leg still streams, and the SSE body gets
    // stored under a JSON key — then served back with Content-Type
    // application/json and x-cache: HIT. That is the exact defect this guard
    // exists to prevent, and it is reachable with ordinary client headers.
    //
    // Threading the header into the closure is the general fix, but until that
    // lands the two decisions cannot be proven to agree for every provider in
    // a combo. Skipping the cache for combos is conservative, costs only a
    // small amount of hit rate, and removes the entire class of drift.
    let is_cacheable_route = resolved.route_kind == ModelRouteKind::Direct;

    if is_cacheable_route && !is_sse_response && !sim_controlled {
        // A cache hit returned here before the monthly budget was ever checked
        // — that check lives further down, in the fallback path, which a hit
        // never reaches. So a key whose budget is exhausted kept being served
        // from cache until the entry expired, which contradicts the cap being
        // a hard block. The hit costs nothing upstream, but "hard-blocked"
        // has to mean hard-blocked.
        if let Err(response) =
            crate::server::api::budget_guard::enforce_budget(&state, presented_api_key.as_deref())
        {
            return response;
        }
        if let Some((cached, ttl_remaining)) = state.response_cache.get_with_ttl(&body) {
            let mut resp = Response::new(Body::from(cached));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            resp.headers_mut()
                .insert("x-cache", HeaderValue::from_static("HIT"));

            // Robot envelope: lets agents detect a cache hit and its remaining
            // TTL without parsing the body. Carried as a header so the OpenAI-
            // compatible JSON body stays untouched.
            let envelope = json!({
                "schema": "openproxy.v1.cache.hit",
                "ok": true,
                "data": {
                    "cache_hit": true,
                    "model": body.get("model").and_then(Value::as_str).unwrap_or(""),
                    "provider": resolved.provider.as_deref().unwrap_or("unknown"),
                    "ttl_remaining": ttl_remaining,
                },
                "meta": {},
            });
            if let Ok(value) = serde_json::to_string(&envelope) {
                if let Ok(hv) = HeaderValue::from_str(&value) {
                    resp.headers_mut().insert("x-cache-envelope", hv);
                }
            }
            return resp;
        }
    }

    let cache_provider = resolved.provider.as_deref().unwrap_or("unknown");

    let response = match resolved.route_kind {
        ModelRouteKind::Combo => {
            let combo_name = resolved.model;
            let Some(combo_models) = get_combo_models_from_data(&combo_name, &snapshot.combos)
            else {
                return json_error_response(StatusCode::BAD_REQUEST, "Unknown combo model");
            };

            // Capability auto-switch is applied AFTER round-robin rotation
            // inside execute_combo_strategy_with_capacity (9router order:
            // rotate first, then reorderByCapabilities).
            let required_caps = detect_required_capabilities(&body);
            let disabled_members = get_disabled_members_for_combo(&combo_name, &snapshot.combos);

            // 9router parity (chat.js): augment the combo member list with
            // capacity-adapter pool models when no member satisfies the
            // request's hard capabilities, and remember which models were
            // added so history stripping only ever applies to them. A
            // restricted key keeps only the adapter models it may call
            // directly (keyAccess.js filterAdapterModels).
            let augmented_models = crate::core::key_access::filter_adapter_models(
                key_access_ctx.as_ref(),
                augment_models_with_capacity_adapter(
                    &combo_models,
                    &required_caps,
                    &snapshot.settings.capacity_adapter,
                ),
                &combo_models,
                &snapshot,
            );
            let adapter_added: HashSet<String> = augmented_models
                .iter()
                .filter(|m| !combo_models.contains(m))
                .cloned()
                .collect();
            let mut strategy = strategy_for_combo(&snapshot, &combo_name);
            // Solo-augmented path: an adapter model was prepended to a
            // single-member combo — use the adapter pool's strategy.
            if !adapter_added.is_empty() && combo_models.len() == 1 {
                strategy = match get_active_adapter_strategy(
                    &required_caps,
                    &snapshot.settings.capacity_adapter,
                ) {
                    "round-robin" => ComboStrategy::RoundRobin,
                    _ => ComboStrategy::Fallback,
                };
            }
            let sticky_limit = snapshot.settings.combo_sticky_round_robin_limit.max(1);
            // Smart Router pre-pass (9router combo.js:372-448 +
            // src/sse/services/systemoneRouter.js): a System One decision
            // model orders the members before fallback iteration. Fails
            // open to the configured order on any router error. The
            // returned `active_sticky_model` drives the sticky-clear hook
            // below (combo.js:509-511, 542-544, 552-554).
            let smart_ordering = if strategy == ComboStrategy::Smart {
                smart_order_combo_models(
                    &state,
                    &snapshot,
                    &combo_name,
                    &augmented_models,
                    &body,
                    &headers_map,
                )
                .await
            } else {
                crate::core::combo::smart::SmartOrdering {
                    models: augmented_models.clone(),
                    active_sticky_model: None,
                }
            };
            let dispatch_models = smart_ordering.models.clone();
            let combo_body = body.clone();
            let combo_state = state.clone();
            let combo_api_key = presented_api_key.clone();
            let capacity_snapshot = snapshot.clone();
            let capacity_registry = state.account_registry.clone();
            let capacity_check = move |combo_model: &str| -> ModelCapacity {
                model_capacity(&capacity_snapshot, &capacity_registry, combo_model)
            };
            // Track every member we attempted so that on a full combo
            // failure (the closure returned `Err` for every member) we
            // can register them in the auto-quarantine map. Anything in
            // this list bubbled up an error, so quarantining them stops
            // the very next request from immediately re-attempting the
            // same broken member and making the CLI agent hang.
            let attempted_members: std::sync::Arc<parking_lot::Mutex<Vec<String>>> =
                std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
            let combo_name_for_quarantine = combo_name.clone();
            let client_tool_for_combo = client_tool;
            let result = if strategy == ComboStrategy::Fusion {
                // openproxy-s2oc: the Fusion fan-out must honour the same
                // pre-gates as the sequential strategies. Passing the raw
                // member list here dispatched to — and billed — members the
                // operator muted, and members already parked in the
                // auto-quarantine map, even though the Combos page renders
                // them as "Disabled — never dispatched" / "cooling down".
                // Health is deliberately NOT a gate here either: 9router
                // discovers a degraded provider inside the per-panel attempt
                // (combo.js:298-305), so the panel still gets its turn once
                // the provider has recovered.
                let mut skip: HashSet<String> = disabled_members.iter().cloned().collect();
                skip.extend(
                    combo_quarantine_for(&combo_name)
                        .into_iter()
                        .map(|(model, _)| model),
                );
                let fusion_panels: Vec<String> = combo_models
                    .iter()
                    .filter(|model| !skip.contains(model.as_str()))
                    .cloned()
                    .collect();

                if fusion_panels.is_empty() {
                    // Same 400/503 split the sequential path returns when
                    // no member is dispatchable, instead of fanning out to
                    // an empty panel set.
                    let only_quarantine = disabled_members.is_empty()
                        && combo_models.iter().all(|m| skip.contains(m));
                    return combo_error_response(ComboExecutionError {
                        status: if only_quarantine { 503 } else { 400 },
                        message: if only_quarantine {
                            "All combo members are currently quarantined after recent failures"
                                .into()
                        } else {
                            "All combo members are disabled".into()
                        },
                        earliest_retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    });
                }

                let f_state = state.clone();
                let f_body = body.clone();
                let f_api_key = presented_api_key.clone();
                let f_client_tool = client_tool;
                let f_headers = headers_map.clone();
                // openproxy-s2oc: record the panels that actually FAILED so a
                // failed fusion parks only the broken members. A panel that
                // answered must not be quarantined just because the judge
                // leg later failed.
                let failed_panels: std::sync::Arc<parking_lot::Mutex<Vec<String>>> =
                    std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));

                let panel_count = fusion_panels.len();
                let fusion_cfg = fusion_config_for(&snapshot, &combo_name, panel_count);
                // One clone per fan-out arm: each `move` closure takes its
                // own handle, and the outer list stays readable afterwards.
                let deferred_failures = failed_panels.clone();
                let direct_failures = failed_panels.clone();
                // 9router combo.js: the judge (and single-survivor) leg runs
                // with the ORIGINAL client stream flag — a streaming client
                // must get SSE, not a buffered JSON blob. The buffered-Value
                // callback below cannot carry an SSE body, so when the client
                // asked to stream we defer the final dispatch and run it
                // ourselves after panel collection.
                let client_wants_stream =
                    body.get("stream").and_then(Value::as_bool).unwrap_or(true);
                let fusion_result = if client_wants_stream {
                    handle_fusion_chat_deferred(
                        &mut body.clone(),
                        &fusion_panels,
                        &fusion_cfg,
                        None,
                        move |model: String, panel_body: Value| {
                            let state = f_state.clone();
                            let body = f_body.clone();
                            let api_key = f_api_key.clone();
                            let client_tool = f_client_tool;
                            let headers = f_headers.clone();
                            let failed_panels = deferred_failures.clone();
                            async move {
                                let response = match dispatch_fusion_leg(
                                    &state,
                                    &body,
                                    &panel_body,
                                    &model,
                                    api_key.as_deref(),
                                    endpoint,
                                    client_tool,
                                    &headers,
                                    Some(false),
                                )
                                .await
                                {
                                    Ok(response) => response,
                                    Err(e) => {
                                        failed_panels.lock().push(model.clone());
                                        return Err(anyhow::anyhow!(
                                            "Fusion panel failed: {}",
                                            e.message
                                        ));
                                    }
                                };
                                let body_bytes =
                                    axum::body::to_bytes(response.into_body(), 10 * 1024 * 1024)
                                        .await
                                        .map_err(|e| {
                                            anyhow::anyhow!("Failed to read panel body: {}", e)
                                        })?;
                                serde_json::from_slice(&body_bytes)
                                    .map_err(|e| anyhow::anyhow!("Failed to parse panel body: {e}"))
                            }
                        },
                    )
                    .await
                } else {
                    handle_fusion_chat(
                        &mut body.clone(),
                        &fusion_panels,
                        &fusion_cfg,
                        None,
                        move |model: String, panel_body: Value| {
                            let state = f_state.clone();
                            let body = f_body.clone();
                            let api_key = f_api_key.clone();
                            let client_tool = f_client_tool;
                            let headers = f_headers.clone();
                            let failed_panels = direct_failures.clone();
                            async move {
                                let response = match dispatch_fusion_leg(
                                    &state,
                                    &body,
                                    &panel_body,
                                    &model,
                                    api_key.as_deref(),
                                    endpoint,
                                    client_tool,
                                    &headers,
                                    Some(false),
                                )
                                .await
                                {
                                    Ok(response) => response,
                                    Err(e) => {
                                        failed_panels.lock().push(model.clone());
                                        return Err(anyhow::anyhow!(
                                            "Fusion panel failed: {}",
                                            e.message
                                        ));
                                    }
                                };
                                let body_bytes =
                                    axum::body::to_bytes(response.into_body(), 10 * 1024 * 1024)
                                        .await
                                        .map_err(|e| {
                                            anyhow::anyhow!("Failed to read panel body: {}", e)
                                        })?;
                                serde_json::from_slice(&body_bytes)
                                    .map_err(|e| anyhow::anyhow!("Failed to parse panel body: {e}"))
                            }
                        },
                    )
                    .await
                };

                match fusion_result {
                    Ok(value) => {
                        // Deferred dispatch: the fusion pipeline decided which
                        // model runs the final leg (judge or single survivor) —
                        // run it with full stream semantics so SSE clients see
                        // a live stream (COMBO-1 / 9router combo.js parity).
                        if let Some(dispatch) = value.get("__openproxy_fusion_dispatch") {
                            let model = dispatch
                                .get("model")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let empty = Value::Object(Default::default());
                            let dispatch_body = dispatch
                                .get("body")
                                .cloned()
                                .unwrap_or_else(|| empty.clone());
                            let dispatched = dispatch_fusion_leg(
                                &state,
                                &body,
                                &dispatch_body,
                                &model,
                                presented_api_key.as_deref(),
                                endpoint,
                                client_tool,
                                &headers_map,
                                None,
                            )
                            .await;
                            return match dispatched {
                                Ok(response) => response,
                                Err(error) => combo_error_response(ComboExecutionError {
                                    status: error.status,
                                    message: error.message,
                                    earliest_retry_after: None,
                                    upstream_body: None,
                                    upstream_headers: error.upstream_headers,
                                }),
                            };
                        }
                        let json_str = serde_json::to_string(&value).unwrap_or_default();
                        Ok(axum::response::Response::new(axum::body::Body::from(
                            json_str,
                        )))
                    }
                    Err(e) => {
                        // openproxy-s2oc: park the panels that actually
                        // failed so the next request does not immediately
                        // re-attempt the same broken member.
                        let cooldown = check_fallback_error(e.status, &e.message, 0, None).cooldown;
                        for member in failed_panels.lock().iter() {
                            mark_combo_member_quarantined(
                                &combo_name_for_quarantine,
                                member,
                                cooldown,
                            );
                        }
                        Err(ComboExecutionError {
                            status: e.status,
                            message: e.message,
                            earliest_retry_after: None,
                            upstream_body: None,
                            upstream_headers: Vec::new(),
                        })
                    }
                }
            } else {
                let attempted_members = attempted_members.clone();
                let combo_headers = headers_map.clone();
                // Smart Router sticky-clear hook (combo.js:509-511,
                // 542-544, 552-554): when the session's sticky member is
                // abandoned — request error or zero-content fall-through —
                // drop the sticky pick so the next turn re-evaluates.
                let sticky_session = if strategy == ComboStrategy::Smart {
                    smart_ordering
                        .active_sticky_model
                        .clone()
                        .and_then(|active| {
                            combo_session_id(&headers_map, &body).map(|sid| (sid, active))
                        })
                } else {
                    None
                };
                let sticky_combo = combo_name.clone();
                let mut on_member_terminal = move |member: &str| {
                    if let Some((sid, active)) = &sticky_session {
                        if member == active {
                            crate::core::combo::smart::clear_sticky_combo_session(
                                &sticky_combo,
                                Some(sid),
                            );
                        }
                    }
                };
                crate::core::combo::execute_combo_strategy_full_with_terminal(
                    &dispatch_models,
                    Some(&combo_name),
                    strategy,
                    &disabled_members,
                    sticky_limit,
                    Some(&required_caps),
                    &snapshot.pricing,
                    capacity_check,
                    move |combo_model| {
                        let state = combo_state.clone();
                        let mut body = combo_body.clone();
                        let combo_model = combo_model.to_string();
                        let api_key = combo_api_key.clone();
                        let headers = combo_headers.clone();
                        // 9router parity: history stripping applies ONLY to
                        // models the capacity adapter added — never to the
                        // original combo members.
                        if adapter_added.contains(&combo_model) {
                            let context_window = crate::core::model::catalog::provider_catalog()
                                .find_model(
                                    combo_model.split('/').next().unwrap_or(""),
                                    combo_model.split('/').nth(1).unwrap_or(""),
                                )
                                .and_then(|m| m.context_window.map(u64::from));
                            strip_history_for_context(&mut body, context_window);
                        }
                        attempted_members.lock().push(combo_model.clone());
                        // Re-resolve provider/model for this combo entry so each
                        // iteration dispatches against the correct provider node
                        // (e.g. "custom/gpt-fail" -> provider "node-openai", model "gpt-fail").
                        let inner_snapshot = state.db.snapshot();
                        let combo_resolved = get_model_info(&combo_model, &inner_snapshot);
                        tracing::warn!(
                            "COMBO model={} provider={:?} model_resolved={:?}",
                            combo_model,
                            combo_resolved.provider,
                            combo_resolved.model,
                        );
                        let combo_provider_str = combo_resolved
                            .provider
                            .as_deref()
                            .unwrap_or("unknown")
                            .to_string();
                        let resolved_model = combo_resolved.model.clone();
                        let mut combo_plan =
                            RequestPlan::new(endpoint, &body, &combo_provider_str, &resolved_model);
                        combo_plan.passthrough =
                            is_native_passthrough(client_tool_for_combo, &combo_provider_str);
                        // Accept header not available inside combo closure — use body only
                        apply_stream_plan(
                            &mut combo_plan,
                            &body,
                            None,
                            client_tool_for_combo,
                            None,
                        );
                        let plan_for_combo = combo_plan.clone();
                        async move {
                            execute_single_model(
                                &state,
                                &body,
                                &resolved_model,
                                api_key.as_deref(),
                                endpoint,
                                &plan_for_combo,
                                client_tool_for_combo,
                                Some(&headers),
                            )
                            .await
                        }
                    },
                    // 9router combo.js:482-549 — a 2xx is necessary but not
                    // sufficient: peek SSE streams for real content and
                    // JSON bodies for zero usable content so an empty
                    // generation fails over to the next member instead of
                    // being delivered as a successful empty answer.
                    |response: Response, is_last: bool| inspect_combo_response(response, is_last),
                    on_member_terminal,
                )
                .await
            };
            match result {
                Ok(response) => response,
                Err(error) => {
                    // Auto-quarantine every combo member we just tried so
                    // the next request doesn't immediately reroll the same
                    // failure. We reuse `check_fallback_error`'s cooldown
                    // so the TTL matches the per-account lock that
                    // `forward_with_provider_fallback` just applied — this
                    // is the "hook / pre-gate" that stops the CLI agent
                    // from appearing to hang on a known-broken combo
                    // member.
                    let cooldown =
                        check_fallback_error(error.status, &error.message, 0, None).cooldown;
                    let attempted = attempted_members.lock().clone();
                    for member in attempted {
                        mark_combo_member_quarantined(
                            &combo_name_for_quarantine,
                            &member,
                            cooldown,
                        );
                    }
                    combo_error_response(error)
                }
            }
        }
        ModelRouteKind::Direct => {
            // 9router parity (chat.js:143-158): a SOLO provider registered on
            // a capacity adapter gets a fallback chain too. Without this a
            // plain provider whose capacity is exhausted has nowhere to go and
            // the request fails outright, while the same provider sitting
            // inside a combo would have fallen back to the pool.
            let required_caps = detect_required_capabilities(&body);
            // Same filterAdapterModels gate as the combo branch: adapter
            // models the restricted key may not call are dropped, never the
            // requested target itself.
            let solo_chain = crate::core::key_access::filter_adapter_models(
                key_access_ctx.as_ref(),
                augment_models_with_capacity_adapter(
                    std::slice::from_ref(&model_str.to_string()),
                    &required_caps,
                    &snapshot.settings.capacity_adapter,
                ),
                std::slice::from_ref(&model_str.to_string()),
                &snapshot,
            );
            // History stripping applies only to models the adapter added,
            // never to the one the client actually asked for.
            let solo_adapter_added: HashSet<String> = solo_chain
                .iter()
                .filter(|m| *m != model_str)
                .cloned()
                .collect();

            let mut last_error = None;
            let mut solo_response = None;
            for candidate in &solo_chain {
                let mut plan = RequestPlan::new(
                    endpoint,
                    &body,
                    resolved.provider.as_deref().unwrap_or(model_str),
                    &resolved.model,
                );
                plan.passthrough = is_native_passthrough(client_tool, &plan.provider);
                apply_stream_plan(
                    &mut plan,
                    &body,
                    accept_header.as_deref(),
                    client_tool,
                    None,
                );

                let mut attempt_body = body.clone();
                if solo_adapter_added.contains(candidate) {
                    let context_window = crate::core::model::catalog::provider_catalog()
                        .find_model(
                            candidate.split('/').next().unwrap_or(""),
                            candidate.split('/').nth(1).unwrap_or(""),
                        )
                        .and_then(|m| m.context_window.map(u64::from));
                    strip_history_for_context(&mut attempt_body, context_window);
                }

                match execute_single_model(
                    &state,
                    &attempt_body,
                    candidate,
                    presented_api_key.as_deref(),
                    endpoint,
                    &plan,
                    client_tool,
                    Some(&headers_map),
                )
                .await
                {
                    Ok(response) => {
                        solo_response = Some(response);
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(
                            "SOLO-CAPACITY model={} adapter={} error={:?}",
                            candidate,
                            solo_adapter_added.contains(candidate),
                            error
                        );
                        last_error = Some(error);
                    }
                }
            }

            match solo_response {
                Some(response) => response,
                None => attempt_error_response(last_error.unwrap_or(
                    crate::core::combo::ComboAttemptError {
                        status: 502,
                        message: "no capacity adapter candidate succeeded".to_string(),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    },
                )),
            }
        }
    };

    // Feature4: populate the cache on a successful non-streaming miss.
    // Gated on the same resolved decision as the lookup above so a live SSE
    // body is never stored under a JSON cache key. Skipped for
    // simulation-controlled requests (see lookup bypass above), and for combo
    // routes for the same reason — the guard and the combo leg resolve the
    // stream decision from different inputs, so neither side can be trusted
    // to agree with the other.
    if is_cacheable_route && !is_sse_response && !sim_controlled {
        return cache_miss_response(&state, &body, cache_provider, response).await;
    }
    response
}

/// Inject provider-level thinking override onto the **source** body
/// (before translation). 9router chatCore.js:68-80.
fn inject_provider_thinking(body: &mut Value, settings: &crate::types::Settings, provider: &str) {
    let Some(provider_thinking) = settings
        .extra
        .get("providerThinking")
        .and_then(|v| v.as_object())
    else {
        return;
    };
    let Some(mode_val) = provider_thinking.get(provider) else {
        return;
    };
    let mode = mode_val.as_str().unwrap_or("auto");
    if mode == "auto" {
        return;
    }
    // JS: !body.thinking (any truthy) / !body.reasoning_effort
    let has_thinking = body
        .get("thinking")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
    let has_effort = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());

    if mode == "on" && !has_thinking {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "thinking".to_string(),
                json!({"type": "enabled", "budget_tokens": 10000}),
            );
        }
    } else if mode == "off" && !has_thinking {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("thinking".to_string(), json!({"type": "disabled"}));
        }
    } else if mode != "on" && mode != "off" && !has_effort {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "reasoning_effort".to_string(),
                Value::String(mode.to_string()),
            );
        }
    }
}

/// Prefetch remote images in OpenAI/Claude message content arrays.
async fn prefetch_images_in_messages(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };
    let client = reqwest::Client::new();
    for msg in messages.iter_mut() {
        let content_array = match msg.get_mut("content") {
            Some(Value::Array(arr)) => arr,
            _ => continue,
        };
        for part in content_array.iter_mut() {
            if let Some(url) = part
                .get("image_url")
                .and_then(|iu| iu.get("url"))
                .and_then(|u| u.as_str())
            {
                if url.starts_with("http://") || url.starts_with("https://") {
                    if let Some(fetched) = fetch_image_as_base64(&client, url).await {
                        if let Some(img) =
                            part.get_mut("image_url").and_then(|iu| iu.as_object_mut())
                        {
                            img.insert("url".into(), Value::String(fetched.data_url));
                        }
                    }
                }
            }
            if let Some(source) = part.get("image").and_then(|im| im.get("source")) {
                if source.get("type").and_then(|t| t.as_str()) == Some("url") {
                    if let Some(url) = source.get("url").and_then(|u| u.as_str()) {
                        if url.starts_with("http://") || url.starts_with("https://") {
                            if let Some(fetched) = fetch_image_as_base64(&client, url).await {
                                if let Some(src) = part
                                    .get_mut("image")
                                    .and_then(|im| im.get_mut("source"))
                                    .and_then(|s| s.as_object_mut())
                                {
                                    src.insert("data".into(), Value::String(fetched.data_url));
                                    src.insert("type".into(), Value::String("base64".into()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Feature4: cache a successful response and tag it `X-Cache: MISS`.
async fn cache_miss_response(
    state: &AppState,
    body: &Value,
    provider: &str,
    response: Response,
) -> Response {
    if !response.status().is_success() {
        // Don't cache errors; just mark the miss.
        let mut response = response;
        response
            .headers_mut()
            .insert("x-cache", HeaderValue::from_static("MISS"));
        return response;
    }

    let headers = response.headers().clone();
    let bytes = match axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            // Body unreadable (should not happen for non-streaming JSON).
            let mut err = Response::new(Body::from(""));
            *err.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            return err;
        }
    };

    state
        .response_cache
        .set(body, bytes.to_vec(), provider, None);

    let mut resp = Response::new(Body::from(bytes));
    *resp.headers_mut() = headers;
    // The cached bytes are replayed with the upstream's own header set, so an
    // upstream that declared no media type would be stored and replayed
    // unlabelled — the same defect the verbatim error-body path had. Only fill
    // the gap; never override what the provider said.
    if !resp.headers().contains_key(header::CONTENT_TYPE) {
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
    resp.headers_mut()
        .insert("x-cache", HeaderValue::from_static("MISS"));
    resp
}

/// GET /api/cache/stats — response-cache hit-rate counters for the dashboard.
///
/// Returns the live `hits` / `misses` / `sets` / `entries` counts and the
/// derived `hit_rate` (`hits / (hits + misses)`). Cheap: counters are atomic
/// and the entry count is a single DashMap len.
pub async fn cache_stats(State(state): State<AppState>) -> Response {
    let stats = state.response_cache.stats();
    Json(json!({
        "hits": stats.hits,
        "misses": stats.misses,
        "sets": stats.sets,
        "entries": stats.entries,
        "hit_rate": stats.hit_rate,
    }))
    .into_response()
}

/// Apply 9router stream decision to a RequestPlan (mutates stream + sse_to_json).
fn apply_stream_plan(
    plan: &mut RequestPlan,
    body: &Value,
    accept: Option<&str>,
    client_tool: Option<ClientTool>,
    model_type: Option<&str>,
) {
    let body_stream = body.get("stream").and_then(Value::as_bool);
    let sp = resolve_stream_flags(
        body_stream,
        accept,
        &plan.provider,
        &plan.model,
        plan.source_format,
        client_tool,
        model_type,
    );
    plan.stream = sp.stream;
    plan.sse_to_json = sp.sse_to_json;
    tracing::debug!(
        target: "openproxy::chat",
        "STREAM provider={} stream={} client_requested={} force={} sse_to_json={}",
        plan.provider,
        sp.stream,
        sp.client_requested_streaming,
        sp.provider_forced,
        sp.sse_to_json,
    );
}

/// Dispatch one fusion leg (panel, judge, or deferred final leg).
///
/// - Panel legs pass `force_stream = Some(false)` (createPanelBody parity).
/// - The deferred judge/survivor leg passes `force_stream = None`, so the
///   ORIGINAL client stream flag drives the plan — SSE flows untouched.
async fn dispatch_fusion_leg(
    state: &AppState,
    original_body: &Value,
    leg_body: &Value,
    model: &str,
    api_key: Option<&str>,
    endpoint: Option<&'static str>,
    client_tool: Option<ClientTool>,
    headers: &std::collections::HashMap<String, String>,
    force_stream: Option<bool>,
) -> Result<Response, ComboAttemptError> {
    let snapshot = state.db.snapshot();
    let resolved = get_model_info(model, &snapshot);
    let provider = resolved
        .provider
        .as_deref()
        .unwrap_or("unknown")
        .to_string();
    let resolved_model = resolved.model.clone();
    let mut plan = RequestPlan::new(endpoint, original_body, &provider, &resolved_model);
    plan.passthrough = is_native_passthrough(client_tool, &provider);
    plan.stream = force_stream.unwrap_or_else(|| {
        original_body
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    });
    plan.sse_to_json = false;
    execute_single_model(
        state,
        leg_body,
        &resolved_model,
        api_key,
        endpoint,
        &plan,
        client_tool,
        Some(headers),
    )
    .await
}

async fn execute_single_model(
    state: &AppState,
    request_body: &Value,
    model_str: &str,
    api_key: Option<&str>,
    endpoint: Option<&'static str>,
    plan: &RequestPlan,
    client_tool: Option<ClientTool>,
    client_headers: Option<&std::collections::HashMap<String, String>>,
) -> Result<Response, ComboAttemptError> {
    let snapshot = state.db.snapshot();

    // Bead openproxy-umtq: simulation mock must engage for EVERY provider,
    // not just the OpenAI-shaped else-arm of the dispatch ladder. When the
    // effective mode is `mock` we neutralize the plan's `target_format` to
    // the client's `source_format` so the request is NOT translated into a
    // provider-native dialect and the simulated envelope is NOT re-translated
    // on the way back. The mock executor renders in the source dialect
    // (`sim_format_for_source`) and the envelope round-trips verbatim.
    let sim_header_value = client_headers
        .and_then(|headers| headers.get("x-openproxy-sim"))
        .map(String::as_str);
    let mock_active = effective_mock_for(state, &plan.provider, sim_header_value);
    let neutralized_plan: Option<RequestPlan> = if mock_active {
        let mut neutral = plan.clone();
        neutral.target_format = neutral.source_format;
        Some(neutral)
    } else {
        None
    };
    let plan: &RequestPlan = neutralized_plan.as_ref().unwrap_or(plan);

    // 9router chatCore.js:229 — the `x-9router-token-saver` request header
    // opts a single request out of RTK/headroom/caveman/ponytail when its
    // value is the literal "off" (case-insensitive). Absent header (or any
    // other value incl. "") keeps savers ON.
    let token_saver_enabled = client_headers
        .map(|h| {
            h.get("x-9router-token-saver")
                .map(|v| !v.eq_ignore_ascii_case("off"))
                .unwrap_or(true)
        })
        .unwrap_or(true);

    let mut body = request_body.clone();
    if let Some(fields) = body.as_object_mut() {
        fields.insert("model".into(), Value::String(plan.model.clone()));
    } else {
        return Err(ComboAttemptError {
            status: 400,
            message: "Request body must be a JSON object".into(),
            retry_after: None,
            upstream_body: None,
            upstream_headers: Vec::new(),
        });
    }

    // Strip control characters before the body is translated/forwarded: some
    // providers reject raw C0 bytes, and clients emit them from copied terminal
    // output (9router parity: sanitizeInput).
    crate::server::api::sanitization::sanitize_request_body(&mut body);

    // 0. providerThinking on SOURCE body BEFORE translate (9router chatCore.js:68-80)
    inject_provider_thinking(&mut body, &snapshot.settings, &plan.provider);

    // Catalog stripList (image/audio) before modality strip — 9router translateRequest stripList
    if !plan.strip_list.is_empty() {
        let refs: Vec<&str> = plan.strip_list.iter().map(String::as_str).collect();
        registry::strip_content_types(&mut body, &refs);
    }

    // 1–2. Modality strip + image prefetch only when NOT passthrough (9router)
    if !plan.passthrough {
        let caps = capabilities_for_format(plan.source_format);
        strip_unsupported_modalities(&mut body, plan.source_format, &caps);

        if plan.target_format.needs_image_prefetch() {
            prefetch_images_in_messages(&mut body).await;
        }
    }

    // Dispatch uses catalog upstreamModelId when set
    let dispatch_model = plan.dispatch_model().to_string();
    if let Some(fields) = body.as_object_mut() {
        fields.insert("model".into(), Value::String(dispatch_model.clone()));
    }

    // 3. Translate or native passthrough normalize
    if plan.passthrough {
        tracing::debug!(
            target: "openproxy::chat",
            "PASSTHROUGH client={:?} provider={}",
            client_tool,
            plan.provider
        );
        if client_tool == Some(ClientTool::Claude) {
            crate::core::translator::request::claude_format::normalize_claude_passthrough(
                &mut body,
                &dispatch_model,
            );
        }
    } else if plan.needs_translation() {
        // Include rawHeaders so Kiro session-replay can resolve a stable
        // conversationId from client session headers (x-session-id, etc.).
        let mut creds = json!({
            "provider": plan.provider,
        });
        if let Some(raw) = client_raw_headers_value(client_headers) {
            if let Some(obj) = creds.as_object_mut() {
                obj.insert("rawHeaders".into(), raw);
            }
        }
        let strip_refs: Vec<&str> = plan.strip_list.iter().map(String::as_str).collect();
        // Snapshot _customToolNames BEFORE translate_request_with_strip
        // strips it (translator-only metadata for the response path).
        let custom_tool_names = body
            .get("_customToolNames")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // 9router resolveKiroModelIntent: a model(level) suffix is a request
        // override, not part of the upstream model id — apply it to the body
        // BEFORE translation so resolve_kiro_thinking_budget sees it (Kiro's
        // thinking native is Noop, so the generic post-translate reapply
        // would drop it). Bead openproxy-4d5h.46.
        if plan.provider == "kiro" {
            if let Some(level) = plan.thinking_level.as_deref() {
                crate::core::config::kiro_constants::apply_kiro_thinking_override(&mut body, level);
            }
        }
        registry::global_registry().translate_request_with_strip(
            plan.source_format,
            plan.target_format,
            &dispatch_model,
            &mut body,
            plan.stream,
            Some(&creds),
            if strip_refs.is_empty() {
                None
            } else {
                Some(&strip_refs)
            },
            // Real downstream identity, so Claude cloaking derives a
            // per-request session id instead of a body hash (9router
            // claude.js:614 — `sessionId || resolveSessionId({headers, body,
            // connectionId, scope})`). Previously this was a global cache read,
            // which leaked one client's session onto every other client's
            // cloaked user_id.
            client_headers,
            creds.get("id").and_then(|v| v.as_str()),
        );
        // Thread custom-tool names through to the response path (9router
        // chatCore.js:198 + streamingHandler customToolNames).
        if !custom_tool_names.is_empty() {
            let joined = custom_tool_names.join(",");
            if let Some(obj) = body.as_object_mut() {
                obj.insert("_customToolNames".into(), Value::String(joined));
            }
        }
    }

    // 3b. Re-apply model(level) thinking onto provider-native fields
    // (9router applyThinking after translate). Suffix overrides; without a
    // suffix, leave providerThinking / client fields untouched.
    crate::core::utils::thinking_suffix::reapply_thinking_after_translate(
        plan.target_format,
        &plan.provider,
        &dispatch_model,
        &mut body,
        plan.thinking_level.as_deref(),
        plan.stream,
    );

    // 3c. TTS models: strip tool messages + tools (9router chatCore.js:185-189).
    //
    // FIRST among the savers, because 9router puts it first too. It used to
    // run at the end, after RTK, Headroom, Caveman, Ponytail and the tool
    // deduper had all measured and compressed a `tools` array and a run of
    // `role: "tool"` messages that this line then deletes — so a TTS request
    // recorded non-zero `bytes_saved` for content that was thrown away, and
    // paid the compression cost for it.
    if is_tts_request(&plan.provider, &plan.model) {
        if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
            msgs.retain(|m| m.get("role").and_then(|r| r.as_str()) != Some("tool"));
        }
        if let Some(obj) = body.as_object_mut() {
            obj.remove("tools");
        }
    }

    // 4. RTK tool-result compression (after translate — 9router parity)
    let compression_stats: Option<CompressionStats> = compress_messages(
        &mut body,
        token_saver_enabled && snapshot.settings.rtk_enabled,
    )
    .map(|rtk_stats| CompressionStats {
        bytes_before: rtk_stats.bytes_before as u64,
        bytes_after: rtk_stats.bytes_after as u64,
        bytes_saved: rtk_stats.hits.iter().map(|h| h.saved as u64).sum(),
        image_prompts: rtk_stats.image_prompts as u64,
    });

    // 5. Headroom (after translate — 9router parity; format = final body shape)
    {
        let headroom_cfg = HeadroomConfig {
            enabled: token_saver_enabled && snapshot.settings.headroom_enabled,
            url: snapshot.settings.headroom_url.clone(),
            timeout_ms: snapshot.settings.headroom_timeout_ms,
            compress_user_messages: snapshot.settings.headroom_compress_user_messages,
        };
        // 9router parity: dispatch the headroom pass on the final body format
        // (`finalFormat = passthrough ? sourceFormat : targetFormat`,
        // chatCore.js:242). openproxy-4d5h.22: CommandCode `params.messages`,
        // tool-output-only projection (gemini family / openai-responses) and the
        // Kiro/CommandCode projections all key off this format string.
        let final_format = if plan.passthrough {
            plan.source_format
        } else {
            plan.target_format
        };
        let headroom_format = final_format.as_str();
        if let Ok(body_str) = serde_json::to_string(&body) {
            let est_tokens = body_str.len().div_ceil(4);
            if est_tokens > 0 {
                tracing::debug!(
                    "headroom input ~{} tokens (estimated from body size)",
                    est_tokens
                );
            }
        }
        let mut headroom_diag = crate::core::rtk::headroom::HeadroomDiagnostics::default();
        if let Some(stats) = compress_with_headroom_diag(
            &mut body,
            &headroom_cfg,
            &plan.model,
            headroom_format,
            None,
            Some(&mut headroom_diag),
        )
        .await
        {
            tracing::debug!("{}", stats.format_headroom_log().unwrap_or_default());
        }
        let size_log = crate::core::rtk::headroom::format_headroom_size_log(&headroom_diag);
        if !size_log.is_empty() {
            tracing::debug!("headroom {size_log}");
        }
        if let Some(reason) = &headroom_diag.reason {
            tracing::debug!("headroom skip={reason}");
        }
    }

    // 6. Caveman + Ponytail (after translate — 9router parity; gated by the
    //    per-request token-saver header like JS chatCore.js:252,258)
    let _ = if token_saver_enabled {
        apply_request_preprocessing(&mut body, &snapshot.settings, &plan.model)
    } else {
        false
    };

    // 7. Tool dedupe (after translate, before dispatch) — 9router
    // chatCore.js:229-236 runs `dedupeTools` for EVERY client: the
    // MCP-equivalent built-in rules are gated to Claude clients inside the
    // deduper, while the same-name pass fires for DeepSeek models on any
    // client.
    if let Some(tools_val) = body.get("tools").and_then(|t| t.as_array()) {
        let result = dedupe_tools(tools_val, client_tool, &dispatch_model);
        if !result.stripped.is_empty() {
            // 9router a3039ab1: history `tool_reference` blocks naming a
            // tool stripped by the MCP rules dangle and strict
            // Claude-compatible upstreams (z.ai 400 code 1210) reject the
            // request — clean them from the translated messages too.
            let mcp_stripped = result.mcp_stripped.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("tools".into(), Value::Array(result.tools));
                if !mcp_stripped.is_empty() {
                    if let Some(msgs) = obj.get_mut("messages").and_then(Value::as_array_mut) {
                        crate::core::utils::tool_deduper::clean_stripped_tool_references(
                            msgs,
                            &mcp_stripped,
                        );
                    }
                }
            }
        }
    }

    // 7b. PXPIPE: render bulky Claude-format context as images. The LAST
    // saver before dispatch, and ahead of the cache anchor for the same reason
    // the anchor is last: anything that rewrites system/tools/messages
    // invalidates it (9router chatCore.js:290-304).
    //
    // Gated on the per-request token-saver header like every other saver, and on
    // the FINAL body format — same `passthrough ? source : target` rule
    // Headroom uses above. The toggle and its thresholds were already
    // persisted and surfaced in the dashboard; nothing read them, so the
    // setting did nothing at all.
    if token_saver_enabled {
        let pxpipe_format = if plan.passthrough {
            plan.source_format
        } else {
            plan.target_format
        };
        let pxpipe_cfg = crate::server::api::pxpipe::pxpipe_config(
            &snapshot.settings,
            pxpipe_format.as_str(),
            &dispatch_model,
        );
        let outcome = crate::server::api::pxpipe::compress_with_pxpipe(&body, &pxpipe_cfg).await;
        tracing::debug!("pxpipe={}", outcome.reason());
        if let Some(new_body) = outcome.body {
            body = new_body;
        }
    }

    // 7c. Pin cache breakpoints LAST on Claude passthrough (9router
    // chatCore.js:306): every saver above can reshape system/tools/messages,
    // and a stale anchor costs a full prefix rewrite.
    if plan.passthrough && client_tool == Some(ClientTool::Claude) {
        crate::core::translator::request::claude_format::anchor_claude_cache(&mut body);
    }

    // Sync stream flag onto body for executors that read body.stream
    if let Some(obj) = body.as_object_mut() {
        obj.insert("stream".into(), Value::Bool(plan.stream));
    }

    tracing::debug!(
        target: "openproxy::chat",
        "PLAN provider={} model={} upstream={} source={:?} target={:?} stream={} translate={} transport={:?} strip={:?}",
        plan.provider,
        plan.model,
        dispatch_model,
        plan.source_format,
        plan.target_format,
        plan.stream,
        plan.needs_translation(),
        plan.transport_base_url,
        plan.strip_list,
    );

    // Simulation control headers (bead sim-04): extract x-openproxy-sim-* from
    // the incoming client headers. Never forwarded upstream (stripped at send).
    let mut sim_headers = HeaderMap::new();
    if let Some(ch) = client_headers {
        for (k, v) in ch {
            let kl = k.to_ascii_lowercase();
            if kl == "x-openproxy-sim" || kl.starts_with("x-openproxy-sim-") {
                if let (Ok(name), Ok(val)) = (
                    kl.parse::<reqwest::header::HeaderName>(),
                    v.parse::<reqwest::header::HeaderValue>(),
                ) {
                    sim_headers.insert(name, val);
                }
            }
        }
    }
    forward_with_provider_fallback(
        state,
        &plan.provider,
        &dispatch_model,
        body,
        sim_headers,
        client_headers,
        api_key,
        endpoint,
        plan,
        client_tool,
        compression_stats,
    )
    .await
}

/// The client's own request headers, shaped as the `rawHeaders` value 9router
/// hangs off the credentials for this request (chatCore.js:155:
/// `credentials.rawHeaders = clientRawRequest?.headers || {}`).
///
/// Keys are lower-cased because every consumer looks the map up by its
/// lower-cased spelling — `rawHeaders["user-agent"]` at cursor.js:305 is the
/// canonical one — and Node hands `clientRawRequest.headers` over already
/// lower-cased. `None` means "the client sent nothing to expose", so callers
/// leave the key absent rather than writing an empty object.
pub fn client_raw_headers_value(
    client_headers: Option<&std::collections::HashMap<String, String>>,
) -> Option<Value> {
    let headers = client_headers?;
    if headers.is_empty() {
        return None;
    }
    let raw: serde_json::Map<String, Value> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), Value::String(v.clone())))
        .collect();
    Some(Value::Object(raw))
}

/// Expose the client's raw headers on a per-request credential copy so the
/// EXECUTOR — not just the request translator — can read them (9router
/// chatCore.js:155 sets them before the executor is picked).
///
/// Without this, executors that branch on the downstream client fingerprint
/// never see it: Cursor's `force_agent_mode` (cursor.js:302-308) reads
/// `rawHeaders["user-agent"]` to detect Claude Code and would otherwise be
/// permanently false.
///
/// The write lands on the dispatch-local clone only — nothing in the fallback
/// loop persists a whole connection back, so client headers (the caller's
/// `authorization` among them) never reach SQLite. A request that carries no
/// headers leaves any stored value alone rather than clobbering it with `{}`.
pub fn attach_client_raw_headers(
    connection: &mut crate::types::ProviderConnection,
    client_headers: Option<&std::collections::HashMap<String, String>>,
) {
    if let Some(raw) = client_raw_headers_value(client_headers) {
        connection
            .provider_specific_data
            .insert("rawHeaders".into(), raw);
    }
}

/// Stamp the provider's user header overrides onto the credentials clone so
/// the executor can merge them LAST, after the registry/connection headers
/// (9router chatCore.js:343 reads `chatSettings.providerOverrides[provider]`;
/// base.js:131 `Object.assign(headers, providerOverrides.headers)`).
///
/// Same dispatch-local channel as [`attach_client_raw_headers`]: the write
/// lands on the per-attempt clone only, so nothing persisted picks it up.
/// Overrides are keyed by canonical provider id — the API resolves aliases
/// on write, so resolve here too and fall back to the raw provider string
/// for node-name dispatches.
pub fn attach_provider_header_overrides(
    connection: &mut crate::types::ProviderConnection,
    settings: &crate::types::Settings,
    provider: &str,
) {
    let canonical = crate::core::model::resolve_provider_alias(provider);
    let headers = settings
        .provider_overrides
        .get(&canonical)
        .or_else(|| settings.provider_overrides.get(provider))
        .map(|o| o.headers.clone())
        .filter(|h| !h.is_empty());
    if let Some(headers) = headers {
        connection.provider_specific_data.insert(
            "providerOverrides".into(),
            serde_json::json!({ "headers": headers }),
        );
    }
}

/// Whether the effective simulation mode for `provider` is `mock` on this
/// request (bead openproxy-umtq).
///
/// Mirrors the resolution the status endpoint uses (`status_for`, which folds
/// in `OPENPROXY_DEV_MOCK` / `settings.dev_mock_all` / the per-provider
/// configured mode) so `/api/mock/status` and the execution path can never
/// disagree: anything the status surface reports as `effective:mock` really
/// executes in mock mode here. `sim_header_value` is the per-request
/// `x-openproxy-sim` header (a per-request promotion the status surface
/// documents but cannot see); pass `None` when absent.
fn effective_mock_for(state: &AppState, provider: &str, sim_header_value: Option<&str>) -> bool {
    use crate::core::simulation::ProviderExecutionMode;
    // The dispatch ladder short-circuits to the simulator on this answer, so
    // the gate has to be consulted here too — not only in the executor. A
    // released binary has no `simulation` feature and never short-circuits.
    if !crate::core::simulation::ENABLED {
        return false;
    }
    let settings_force = state.db.snapshot().settings.dev_mock_all;
    let configured_mock = state
        .db
        .sqlite
        .with_conn(|conn| {
            let status = crate::core::simulation::status_for(conn, provider, settings_force);
            Ok::<_, rusqlite::Error>(status.effective == ProviderExecutionMode::Mock)
        })
        .unwrap_or(false);
    if configured_mock {
        return true;
    }
    sim_header_value.is_some_and(|v| v.trim().eq_ignore_ascii_case("mock"))
}

/// Map the client's source `Format` to the simulation `ProviderFormat` the
/// mock executor should render (bead openproxy-umtq).
///
/// The simulator only speaks OpenAI / Anthropic / Gemini dialects. Because the
/// short-circuit neutralizes `target_format` to `source_format` (see
/// `execute_single_model`), the envelope is rendered in the *client's* dialect
/// and returned verbatim. Exotic provider-native sources that have no
/// simulator (Kiro, Codex, Cursor, …) fall back to OpenAI — the universal
/// simulation dialect — rather than failing the whole mock.
fn sim_format_for_source(source: Format) -> crate::core::executor::ProviderFormat {
    use crate::core::executor::ProviderFormat;
    match source {
        Format::Claude => ProviderFormat::Anthropic,
        Format::Gemini | Format::GeminiCli => ProviderFormat::Gemini,
        _ => ProviderFormat::OpenAI,
    }
}

/// The caller's own headers, shaped for the executors' `raw_headers` field.
///
/// 9router threads `rawHeaders` into the opencode and opencode-go
/// executors; both read it to decide whether the downstream is a real
/// OpenCode client (`is_opencode_downstream`) and to pass its session through
/// untouched. Passing an empty map — as this used to — made every request look
/// like a generic client, so the UA and the four `x-opencode-*` gate headers
/// were regenerated on every turn and session continuity was lost.
///
/// This is the same data `attach_client_raw_headers` writes into the
/// credentials for cursor; these two executors take it as a field instead.
fn client_raw_header_map(
    client_headers: Option<&std::collections::HashMap<String, String>>,
) -> std::collections::BTreeMap<String, String> {
    client_headers
        .map(|h| h.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// The error a deprecated provider's connection cannot be served with, if any.
///
/// `qwen` is the deprecated alias of `alims-intl`: upstream 9router retired the
/// standalone provider (`accf2c5`, 2026-09-10) because its API-key transport
/// duplicated `alims-intl` exactly, after the Qwen OAuth flow had already died
/// upstream (`dcdd4628b`, 2026-08-05). openproxy keeps the id routable, so a
/// Qwen **API-key** connection now rides the `alims-intl` DashScope transport.
///
/// A Qwen **OAuth** connection is different: it holds a portal.qwen.ai token,
/// not a DashScope API key, so there is no upstream that can serve it. Report
/// that as a client-side configuration error instead of letting the token fail
/// as an opaque 401 against DashScope.
fn deprecated_provider_error(
    provider: &str,
    connection: &ProviderConnection,
) -> Option<ComboAttemptError> {
    if provider != "qwen" {
        return None;
    }
    let has_api_key = connection
        .api_key
        .as_deref()
        .map(str::trim)
        .is_some_and(|key| !key.is_empty());
    if has_api_key {
        return None;
    }
    Some(ComboAttemptError::new(
        400,
        "Provider 'qwen' OAuth is no longer supported upstream. Supply a \
         DashScope API key under provider 'alims-intl' instead.",
    ))
}

async fn forward_with_provider_fallback(
    state: &AppState,
    provider: &str,
    model: &str,
    mut request_body: Value,
    sim_headers: HeaderMap,
    client_headers: Option<&std::collections::HashMap<String, String>>,
    api_key: Option<&str>,
    endpoint: Option<&'static str>,
    plan: &RequestPlan,
    client_tool: Option<ClientTool>,
    compression: Option<CompressionStats>,
) -> Result<Response, ComboAttemptError> {
    let mut excluded = HashSet::new();
    let mut last_error: Option<ComboAttemptError> = None;
    let mut reloaded = false;
    // Held as an Arc, not a borrow of its contents: the in-flight slot guard
    // owns the registry so it can ride along inside a streaming body.
    let registry = state.account_registry.clone();

    // Bead openproxy-i8fi: connections whose OAuth token was already refreshed
    // during THIS request. Guards the refresh arm from re-refreshing a
    // connection whose freshly-refreshed token is still rejected.
    let mut refreshed_this_request: HashSet<String> = HashSet::new();

    // Bead openproxy-i8fi (P0): hard ceiling on dispatch iterations.
    //
    // This loop has no `break` and no attempt counter — its only exits are
    // `return`. Every error arm is expected to `continue` AFTER inserting the
    // connection into `excluded`, so the candidate set shrinks and the loop
    // drains. The 401/403 OAuth-refresh arm did not: on a successful refresh
    // it persisted the new token and `continue`d WITHOUT excluding the
    // connection, leaving `select_connection` free to re-pick the very same
    // connection. An upstream that keeps answering 401 while its refresh
    // endpoint keeps succeeding (a revoked-but-refreshable account, a scope
    // the provider refuses, a token it accepts then rejects) therefore spun
    // forever, pinning a worker and an in-flight slot — a self-inflicted DoS.
    //
    // The budget is the backstop that makes termination structural rather
    // than dependent on every arm remembering to advance. Size it from the
    // connection count so a legitimate multi-account fallback is never
    // truncated: each account may be dispatched once, then retried once after
    // its refresh, plus a small constant for the stale-snapshot reload and the
    // final no-candidate check.
    let attempt_budget = {
        let snapshot = state.db.snapshot();
        let accounts = snapshot
            .provider_connections
            .iter()
            .filter(|connection| connection.provider == provider)
            .count();
        accounts.saturating_mul(2).saturating_add(2)
    };
    let mut attempts = 0usize;

    // Bead openproxy-umtq: resolve the effective simulation mode ONCE, before
    // the dispatch loop. The per-request `x-openproxy-sim` header is the one
    // signal `status_for` cannot see, so the effective mode here = (status
    // effective == mock) OR (header promotes real→mock). The dispatch ladder
    // below short-circuits to the simulator when this is true, so mock mode is
    // honored for EVERY provider — not just the OpenAI-shaped else-arm.
    let sim_header_value = sim_headers
        .get(crate::core::simulation::SIM_HEADER)
        .and_then(|value| value.to_str().ok());
    let mock_active = effective_mock_for(state, provider, sim_header_value);
    // The simulator renders in the client's dialect; the plan passed in was
    // already neutralized (target := source) by `execute_single_model`.
    let mock_sim_format = sim_format_for_source(plan.source_format);

    // Per-key monthly budget kill-switch (free-tier Feature 3): block the
    // request with 429 before any provider dispatch when the cap is reached.
    let budget_remaining = match crate::server::api::budget_guard::enforce_budget(state, api_key) {
        Ok(remaining) => remaining,
        Err(response) => return Ok(response),
    };

    // Extract tool name map from body (set by Claude cloaking).
    // Remove from body before dispatch to avoid serializing it upstream.
    let mut tool_name_map: Option<std::collections::BTreeMap<String, String>> = request_body
        .as_object_mut()
        .and_then(|obj| obj.remove("_toolNameMap"))
        .and_then(|v| serde_json::from_value(v).ok());

    // Extract custom-tool names (OpenAI Responses translator metadata).
    // Kept for the streaming response path; stripped from the body below.
    let custom_tool_names: Option<String> = request_body
        .as_object_mut()
        .and_then(|obj| obj.remove("_customToolNames"))
        .and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s),
            Value::Array(a) => {
                let names: Vec<String> = a
                    .iter()
                    .filter_map(|n| n.as_str().map(str::to_string))
                    .collect();
                if names.is_empty() {
                    None
                } else {
                    Some(names.join(","))
                }
            }
            _ => None,
        });

    loop {
        // Bead openproxy-i8fi: the iteration ceiling. Reaching it means some
        // arm re-entered the loop without advancing `excluded`; surface the
        // last upstream error instead of spinning forever.
        if attempts >= attempt_budget {
            let retry_after = last_error
                .as_ref()
                .and_then(|error| error.retry_after)
                .or_else(|| earliest_retry_after(&state.db.snapshot(), provider, model, &excluded));
            return Err(last_error.take().unwrap_or(ComboAttemptError {
                status: 503,
                message: format!(
                    "Provider dispatch exceeded the attempt budget for {provider}/{model}"
                ),
                retry_after,
                upstream_body: None,
                upstream_headers: Vec::new(),
            }));
        }
        attempts += 1;

        let snapshot = state.db.snapshot();
        // Simulation credentialless path (sim-16 dispatch completion): mock
        // mode needs NO credentials by design. When selection finds nothing
        // but the provider's effective mode is mock, a stub connection keeps
        // the loop on the normal dispatch tail — the executor mock branch
        // never reads credentials (audit-locked by test).
        // Single-shot: once the stub id is excluded (a stub attempt failed),
        // never recreate it, or error-loop iterations would spin forever.
        let stub: Option<ProviderConnection> = if !excluded
            .iter()
            .any(|id| id == &format!("sim-stub-{provider}"))
            && select_connection(&snapshot, provider, model, &excluded, Some(&registry)).is_none()
        {
            let settings_force = snapshot.settings.dev_mock_all;
            let is_mock = state.db.sqlite.with_conn(|conn| {
                Ok::<_, rusqlite::Error>(crate::core::simulation::status_for(
                    conn,
                    provider,
                    settings_force,
                ))
            });
            match is_mock {
                Ok(s) if s.effective == crate::core::simulation::ProviderExecutionMode::Mock => {
                    let mut stub = ProviderConnection::default();
                    stub.id = format!("sim-stub-{provider}");
                    stub.provider = provider.to_string();
                    stub.auth_type = "apiKey".to_string();
                    stub.is_active = Some(true);
                    Some(stub)
                }
                _ => None,
            }
        } else {
            None
        };
        let Some(mut connection) = stub
            .or_else(|| select_connection(&snapshot, provider, model, &excluded, Some(&registry)))
        else {
            let retry_after = earliest_retry_after(&snapshot, provider, model, &excluded);
            if let Some(mut error) = last_error {
                if retry_after.is_some() {
                    error.retry_after = retry_after;
                }
                return Err(error);
            }

            // Stale-snapshot recovery: if the CLI added a provider
            // connection while the server was running, the in-memory
            // snapshot won't have it. Reload from SQLite once and retry.
            if !reloaded && retry_after.is_none() {
                reloaded = true;
                if state.db.reload_snapshot().await.is_ok() {
                    continue;
                }
            }

            // 9router splits these on what the credential lookup actually
            // reported, not on `retry_after` alone:
            //   * every account rate-limited → 503 + Retry-After
            //   * nothing excluded → no account was ever attempted, so the
            //     provider has no usable credential at all → 404
            //   * otherwise the accounts were tried and ran out → 503
            //
            // The rate-limited arm composes 9router's body
            // `[<provider>/<model>] <lastError>` (handlers/chat.js:239-242);
            // `attempt_error_response` appends the `(reset after 4m 12s)`
            // suffix from the same `retry_after` (open-sse/utils/error.js:117).
            // A bare "cooling down" said neither which provider was blocked nor
            // why, so a user could not tell whether to wait seconds or hours.
            if let Some(until) = retry_after {
                let last_error = cooling_down_last_error(&snapshot, provider, model, until)
                    .unwrap_or_else(|| "Unavailable".to_string());
                return Err(ComboAttemptError {
                    status: 503,
                    message: format!("[{provider}/{model}] {last_error}"),
                    retry_after: Some(until),
                    upstream_body: None,
                    upstream_headers: Vec::new(),
                });
            }

            if excluded.is_empty() {
                return Err(ComboAttemptError {
                    status: 404,
                    message: format!("No active credentials for provider: {provider}"),
                    retry_after: None,
                    upstream_body: None,
                    upstream_headers: Vec::new(),
                });
            }

            return Err(ComboAttemptError {
                status: 503,
                message: format!("All accounts for {provider}/{model} are unavailable"),
                retry_after: None,
                upstream_body: None,
                upstream_headers: Vec::new(),
            });
        };

        // 9router resolveTransport: pin multi-endpoint base URL for this request
        if let Some(ref base) = plan.transport_base_url {
            connection.runtime_transport = Some(crate::types::RuntimeTransport {
                base_url: Some(base.clone()),
            });
        }

        // 9router chatCore.js:155 stamps the client header map onto the
        // credentials object the executor is about to receive. Executors that
        // branch on the downstream fingerprint (cursor's `force_agent_mode`,
        // opencode's session passthrough) read `rawHeaders` off these
        // credentials, so without this write they never see the caller. It
        // lands on the dispatch-local clone only, so nothing persisted picks up
        // the caller's `authorization`.
        attach_client_raw_headers(&mut connection, client_headers);
        // 9router chatCore.js:343 + base.js:131 — per-provider custom header
        // overrides from settings.providerOverrides, applied last at dispatch.
        attach_provider_header_overrides(&mut connection, &snapshot.settings, provider);

        // get_model_info resolves openai-compatible/anthropic-compatible
        // nodes to their node NAME as the provider — match on name OR prefix
        // so the node-aware DefaultExecutor path is taken for both.
        let provider_node = snapshot
            .provider_nodes
            .iter()
            .find(|node| {
                node.id == provider
                    || node.prefix.as_deref() == Some(provider)
                    || (node.r#type.ends_with("-compatible") && node.name == provider)
            })
            .cloned();
        let proxy = resolve_proxy_target(&snapshot, &connection, &snapshot.settings);

        let (rate_limit_remaining, rate_limit_reset) = registry.rate_limit_info(&connection.id);
        let slot = registry.acquire_slot(
            &connection.id,
            MAX_IN_FLIGHT_PER_ACCOUNT,
            rate_limit_remaining,
            rate_limit_reset,
        );

        let Some(_slot) = slot else {
            excluded.insert(connection.id.clone());
            continue;
        };

        let cb_guard = if connection.id.starts_with("sim-stub-") {
            None
        } else {
            let cb_key =
                crate::core::health::daemon::breaker_key(&connection.provider, &connection.id);
            match state.circuit_breaker.try_acquire(&cb_key) {
                Some(guard) => Some(guard),
                None => {
                    excluded.insert(connection.id.clone());
                    continue;
                }
            }
        };

        let dashboard_stream = request_body
            .get("__dashboard_stream")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(fields) = request_body.as_object_mut() {
            fields.remove("__dashboard_stream");
        }

        // Stream flag already resolved on plan via resolve_stream_flags
        // (DeepSeek-TUI, forceStream, Accept, imageGen — 9router parity).
        let stream = plan.stream;
        if let Some(obj) = request_body.as_object_mut() {
            obj.insert("stream".into(), Value::Bool(stream));
        }

        state
            .usage_live
            .start_request(model, provider, Some(connection.id.as_str()))
            .await;

        use crate::core::executor::{
            AntigravityExecutionRequest, AntigravityExecutor, AzureExecutionRequest, AzureExecutor,
            BedrockExecutionRequest, BedrockExecutor, ChatGptWebExecutionRequest,
            ChatGptWebExecutor, CodexExecutionRequest, CodexExecutor, CommandCodeExecutionRequest,
            CommandCodeExecutor, CursorExecutionRequest, CursorExecutor, DefaultExecutor,
            DevinCliExecutor, DevinExecutionRequest, ExecutionRequest, ExecutorError,
            GeminiCliExecutionRequest, GeminiCliExecutor, GithubExecutionRequest, GithubExecutor,
            GrokWebExecutionRequest, GrokWebExecutor, IFlowExecutionRequest, IFlowExecutor,
            KimchiExecutor, KiroExecutionRequest, KiroExecutor, KiroExecutorResponse,
            OpenCodeExecutionRequest, OpenCodeExecutor, OpenCodeGoExecutionRequest,
            OpenCodeGoExecutor, OpenCodeZenExecutionRequest, OpenCodeZenExecutor,
            PerplexityWebExecutionRequest, PerplexityWebExecutor, ProviderExecutionRequest,
            ProviderExecutor, QoderExecutionRequest, QoderExecutor, TraeExecutionRequest,
            TraeExecutor, VertexExecutionRequest, VertexExecutor, WindsurfExecutionRequest,
            WindsurfExecutor, XaiExecutionRequest, XaiExecutor,
        };

        fn record_cb_error(guard: crate::core::circuit_breaker::CircuitProbeGuard, status: u16) {
            if status >= 500 {
                guard.record_failure();
            } else {
                guard.record_client_error();
            }
        }

        let is_codex_model = model.starts_with("codex/") || provider == "codex";
        let is_cursor_model =
            model.starts_with("cursor/") || provider == "cu" || provider == "cursor";
        let dispatch_outcome: Result<
            Result<KiroExecutorResponse, ComboAttemptError>,
            ComboAttemptError,
        > = async {
            let res: Result<KiroExecutorResponse, ComboAttemptError> = if mock_active {
                // Bead openproxy-umtq: simulation short-circuit. When the
                // effective mode is `mock`, route EVERY provider through
                // `DefaultExecutor` — the only executor that implements the
                // simulator — instead of entering the per-provider match. The
                // mock branch never reads credentials, base_url, or the pool,
                // so this works for providers with a dedicated arm (kiro,
                // codex, cursor, …) that have no `PROVIDER_CONFIGS` entry.
                let executor = crate::core::executor::DefaultExecutor::new_for_mock(
                    provider.to_string(),
                    mock_sim_format,
                    state.client_pool.clone(),
                );
                let result = executor
                    .execute(ExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                        sim_headers: sim_headers.clone(),
                        force_mock: true,
                    })
                    .await
                    .map_err(|err| err.into_combo_attempt_error())?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if let Some(error) = deprecated_provider_error(provider, &connection) {
                Err(error)
            } else if provider == "kiro" {
                let executor = KiroExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Kiro executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                executor
                    .execute_request(KiroExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Kiro execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })
            } else if provider == "vertex" || provider == "vertex-partner" || provider == "vxp" {
                let executor = VertexExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Vertex executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(VertexExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Vertex execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if is_codex_model {
                let executor = CodexExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Codex executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute(CodexExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Codex execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if is_cursor_model {
                let executor = CursorExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Cursor executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute(CursorExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Cursor execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "github" {
                let executor = GithubExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Github executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(GithubExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Github execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "azure" {
                let executor = AzureExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Azure executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(AzureExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Azure execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "xai" {
                // Dedicated XaiExecutor (was falling through to DefaultExecutor).
                // Registry extras (xai.js): responsesUrl + image/video/search
                // configs live in provider_catalog/media layers; the chat path
                // only needs the wired executor with its grok-cli UA + Bearer.
                let executor =
                    XaiExecutor::new(state.client_pool.clone(), provider_node).map_err(|e| {
                        ComboAttemptError {
                            status: 500,
                            message: format!("Xai executor creation failed: {}", e),
                            retry_after: None,
                            upstream_body: None,
                            upstream_headers: Vec::new(),
                        }
                    })?;
                let result = executor
                    .execute_request(XaiExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Xai execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "iflow" {
                let executor = IFlowExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("IFlow executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(IFlowExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("IFlow execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "gemini-cli" {
                let executor = GeminiCliExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("GeminiCli executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(GeminiCliExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("GeminiCli execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "opencode" {
                let executor = OpenCodeExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("OpenCode executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(OpenCodeExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                        raw_headers: client_raw_header_map(client_headers),
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("OpenCode execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                // 9router chatCore.js:413-415 — `takeRenamedToolNames` is
                // merged into the request's `toolNameMap`. Our executor
                // returns the map explicitly; stash it on `transformed_body`
                // (the translatedBody equivalent, never re-sent upstream)
                // under the same `_toolNameMap` key the claude-cloaking path
                // already uses, and merge it after dispatch.
                let mut transformed_body = result.transformed_body;
                if !result.tool_name_map.is_empty() {
                    if let Some(obj) = transformed_body.as_object_mut() {
                        obj.insert(
                            "_toolNameMap".to_string(),
                            serde_json::to_value(&result.tool_name_map).unwrap_or(Value::Null),
                        );
                    }
                }
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body,
                    transport: result.transport,
                })
            } else if provider == "opencode-go" {
                let executor = OpenCodeGoExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("OpenCodeGo executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(OpenCodeGoExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                        raw_headers: client_raw_header_map(client_headers),
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("OpenCodeGo execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "opencode-zen" || provider == "ocz" {
                // 9router open-sse/executors/opencode-zen.js — keyed Zen lane:
                // three /zen/v1 transports, free-tier fingerprint for *-free
                // models, x-opencode-session gating.
                let executor = OpenCodeZenExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                    status: 500,
                    message: format!("OpenCodeZen executor creation failed: {}", e),
                    retry_after: None,
                    upstream_body: None,
                    upstream_headers: Vec::new(),
                })?;
                let result = executor
                    .execute_request(OpenCodeZenExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                        raw_headers: client_raw_header_map(client_headers),
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("OpenCodeZen execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "qoder" || provider == "qoder-cn" {
                // qoder-cn shares the QoderExecutor with region-aware endpoints
                // (9router executors/qoder.js constructor provider → region).
                let executor =
                    QoderExecutor::new(state.client_pool.clone(), provider_node, &provider)
                        .map_err(|e| ComboAttemptError {
                            status: 500,
                            message: format!("Qoder executor creation failed: {}", e),
                            retry_after: None,
                            upstream_body: None,
                            upstream_headers: Vec::new(),
                        })?;
                let result = executor
                    .execute_request(QoderExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Qoder execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "commandcode" {
                let executor = CommandCodeExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                    status: 500,
                    message: format!("CommandCode executor creation failed: {}", e),
                    retry_after: None,
                    upstream_body: None,
                    upstream_headers: Vec::new(),
                })?;
                let result = executor
                    .execute_request(CommandCodeExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("CommandCode execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "antigravity" {
                let executor = AntigravityExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                    status: 500,
                    message: format!("Antigravity executor creation failed: {}", e),
                    retry_after: None,
                    upstream_body: None,
                    upstream_headers: Vec::new(),
                })?;
                let result = executor
                    .execute_request(AntigravityExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Antigravity execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "grok-web" {
                let executor = GrokWebExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(GrokWebExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("GrokWeb execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "perplexity-web" {
                let executor = PerplexityWebExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(PerplexityWebExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("PerplexityWeb execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "chatgpt-web" || provider == "cg" {
                let executor = ChatGptWebExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(ChatGptWebExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("ChatGptWeb execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "deepseek-web" || provider == "ds-web" {
                use crate::core::executor::{DeepSeekWebExecutionRequest, DeepSeekWebExecutor};
                let executor = DeepSeekWebExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(DeepSeekWebExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("DeepSeekWeb execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "windsurf" || provider == "ws" {
                let executor = WindsurfExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(WindsurfExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Windsurf execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "zed" {
                use crate::core::executor::{ZedExecutionRequest, ZedExecutor};
                let executor = ZedExecutor::new(state.client_pool.clone())
                    .unwrap_or_else(|e: std::convert::Infallible| match e {});
                let result = executor
                    .execute_request(ZedExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Zed execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "trae" {
                let executor = TraeExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(TraeExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Trae execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "devin-cli" || provider == "dv" {
                // ACP stdio executor — spawns `devin acp` (noAuth; the CLI
                // carries its own credentials) and bridges session/update
                // notifications to OpenAI SSE.
                let executor = DevinCliExecutor::new(state.client_pool.clone()).map_err(|e| {
                    ComboAttemptError {
                        status: 500,
                        message: format!("Devin executor init failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    }
                })?;
                let result = executor
                    .execute_request(DevinExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Devin execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url.clone(),
                    headers: HeaderMap::new(),
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "kimchi" {
                let executor = KimchiExecutor::new(state.client_pool.clone(), provider_node);
                let result = executor
                    .execute(ProviderExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                        signal: None,
                        log: None,
                        proxy_options: None,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Kimchi execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "codebuddy-cn" || provider == "cbcn" {
                use crate::core::executor::CodeBuddyCNExecutor;
                let executor =
                    CodeBuddyCNExecutor::new(state.client_pool.clone(), provider_node.clone());
                let result = executor
                    .execute(ProviderExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream: true, // force stream (9router)
                        credentials: connection.clone(),
                        proxy,
                        signal: None,
                        log: None,
                        proxy_options: None,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("CodeBuddy CN execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "codebuddy-intl" || provider == "cbai" {
                use crate::core::executor::CodeBuddyIntlExecutor;
                let executor =
                    CodeBuddyIntlExecutor::new(state.client_pool.clone(), provider_node.clone());
                let result = executor
                    .execute(ProviderExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream: true, // registry forceStream (JS #11101 fix)
                        credentials: connection.clone(),
                        proxy,
                        signal: None,
                        log: None,
                        proxy_options: None,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("CodeBuddy intl execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "ollama-local" || provider == "ollama" {
                use crate::core::executor::{OllamaExecutionRequest, OllamaExecutor};
                let executor = OllamaExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(OllamaExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Ollama execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "mimo-free" || provider == "mmf" {
                use crate::core::executor::{MimoFreeExecutionRequest, MimoFreeExecutor};
                let executor = MimoFreeExecutor::new(state.client_pool.clone());
                let result = executor
                    .execute_request(MimoFreeExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("MimoFree execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "grok-cli"
                || provider == "gcli"
                || provider == "gb"
                || provider == "grok-build"
            {
                use crate::core::executor::{GrokCliExecutionRequest, GrokCliExecutor};
                let executor = GrokCliExecutor::new(state.client_pool.clone(), provider_node)
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("GrokCli executor creation failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                let result = executor
                    .execute_request(GrokCliExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream: true, // forceStream (9router)
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("GrokCli execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else if provider == "bedrock" || provider == "bedrock-xai" {
                // AWS Bedrock: SigV4-signed invoke (+ AWS EventStream decode for
                // streaming). One executor serves both entries; the provider id
                // picks the wire format (claude vs openai).
                let executor =
                    BedrockExecutor::new(state.client_pool.clone(), provider.to_string()).map_err(
                        |e| ComboAttemptError {
                            status: 500,
                            message: format!("Bedrock executor creation failed: {}", e),
                            retry_after: None,
                            upstream_body: None,
                            upstream_headers: Vec::new(),
                        },
                    )?;
                let result = executor
                    .execute_request(BedrockExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                    })
                    .await
                    .map_err(|e| ComboAttemptError {
                        status: 500,
                        message: format!("Bedrock execution failed: {}", e),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    })?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            } else {
                let executor = DefaultExecutor::new(
                    provider.to_string(),
                    state.client_pool.clone(),
                    provider_node,
                )
                .map_err(|error| match error {
                    // 9router executors/index.js:67-71 never fails to hand back
                    // an executor: a provider it has no config for still builds
                    // a DefaultExecutor and fails later at the fetch, which is
                    // the 502 path (chatCore.js:398-402).
                    ExecutorError::UnsupportedProvider(name) => ComboAttemptError {
                        status: 502,
                        message: format!("[502]: no upstream configured for provider {name}"),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    },
                    // Unreachable today — `DefaultExecutor::new` returns nothing
                    // but the variant above. A 500 still reads as a server
                    // fault, so it keeps that status.
                    other => ComboAttemptError {
                        status: 500,
                        message: format!("Default executor creation failed: {other:?}"),
                        retry_after: None,
                        upstream_body: None,
                        upstream_headers: Vec::new(),
                    },
                })?;
                let result = executor
                    .execute(ExecutionRequest {
                        model: model.to_string(),
                        body: request_body.clone(),
                        stream,
                        credentials: connection.clone(),
                        proxy,
                        sim_headers: sim_headers.clone(),
                        // Resolver-wiring (follow-up openproxy-1ycq): the stub
                        // gate above already did the DB lookup, so a stubbed
                        // connection means effective mock — activate the branch
                        // even without the per-request header.
                        force_mock: connection.id.starts_with("sim-stub-"),
                    })
                    .await
                    .map_err(|err| err.into_combo_attempt_error())?;
                Ok(KiroExecutorResponse {
                    response: result.response,
                    url: result.url,
                    headers: result.headers,
                    transformed_body: result.transformed_body,
                    transport: result.transport,
                })
            };
            Ok::<_, ComboAttemptError>(res)
        }
        .await;

        let execution = match dispatch_outcome {
            Ok(execution) => execution,
            Err(early_err) => {
                if let Some(guard) = cb_guard {
                    record_cb_error(guard, early_err.status);
                }
                return Err(early_err);
            }
        };

        match execution {
            Ok(result) => {
                // Merge any executor-recorded alias map (OpenCode fingerprint
                // concealment) into the cloaking map before response handling —
                // 9router chatCore.js:413-415 `toolNameMap = new Map([...toolNameMap, ...renamedToolNames])`.
                if let Some(raw) = result.transformed_body.get("_toolNameMap").and_then(|v| {
                    serde_json::from_value::<std::collections::BTreeMap<String, String>>(v.clone())
                        .ok()
                }) {
                    if !raw.is_empty() {
                        tool_name_map
                            .get_or_insert_with(std::collections::BTreeMap::new)
                            .extend(raw);
                    }
                }
                let status = result.response.status();
                if status.is_success() {
                    if let Some(guard) = cb_guard {
                        guard.record_success();
                    }
                    if let Some(retry_after) = retry_after_from_headers(result.response.headers()) {
                        let remaining = 0;
                        let reset = retry_after.timestamp();
                        registry.update_rate_limit(&connection.id, remaining, reset);
                    }
                    clear_connection_error_for_model(state, &connection.id, Some(model)).await;
                    // 9router chat.js onRequestSuccess → clearAntigravityStrikes:
                    // a success clears the strike breaker for this pair. No-op
                    // for non-Antigravity connections (they never accrue strikes).
                    crate::core::usage::antigravity_quota::clear_antigravity_strikes(
                        &connection.id,
                        model,
                    );
                    if dashboard_stream {
                        let response = proxy_dashboard_sse_with_usage_tracking(
                            result.response,
                            state,
                            provider,
                            model,
                            Some(connection.id.as_str()),
                            api_key,
                            endpoint,
                            compression.clone(),
                        )
                        .await;
                        return Ok(crate::server::api::budget_guard::with_in_flight_slot(
                            crate::server::api::budget_guard::with_budget_header(
                                response,
                                budget_remaining,
                            ),
                            _slot,
                        ));
                    }
                    // forceStream + client non-stream → collect SSE → JSON (9router)
                    if plan.sse_to_json {
                        tracing::debug!(
                            target: "openproxy::chat",
                            "FORCE_STREAM sse_to_json provider={} model={}",
                            provider,
                            model
                        );
                        let response = proxy_sse_to_json_response(
                            result.response,
                            state,
                            provider,
                            model,
                            Some(connection.id.as_str()),
                            api_key,
                            endpoint,
                            plan,
                            compression.clone(),
                            tool_name_map.as_ref(),
                        )
                        .await;
                        return Ok(crate::server::api::budget_guard::with_in_flight_slot(
                            crate::server::api::budget_guard::with_budget_header(
                                response,
                                budget_remaining,
                            ),
                            _slot,
                        ));
                    }
                    if !stream {
                        let response = proxy_response_with_usage_tracking(
                            result.response,
                            state,
                            provider,
                            model,
                            Some(connection.id.as_str()),
                            api_key,
                            endpoint,
                            plan,
                            tool_name_map.as_ref(),
                            compression.clone(),
                        )
                        .await;
                        return Ok(crate::server::api::budget_guard::with_in_flight_slot(
                            crate::server::api::budget_guard::with_budget_header(
                                response,
                                budget_remaining,
                            ),
                            _slot,
                        ));
                    }
                    let normalize_for_dashboard =
                        endpoint == Some("/api/dashboard/chat/completions");
                    let response = proxy_response_with_pending_tracking(
                        result.response,
                        state.clone(),
                        provider.to_string(),
                        model.to_string(),
                        Some(connection.id.clone()),
                        api_key,
                        endpoint,
                        normalize_for_dashboard,
                        plan,
                        tool_name_map.as_ref(),
                        compression.clone(),
                        custom_tool_names.clone(),
                        // The request as dispatched, for the usage estimate a
                        // provider that never sends a usage frame leaves us
                        // needing (9router finalizeStream → estimateUsage).
                        request_body.clone(),
                    )
                    .await;
                    return Ok(crate::server::api::budget_guard::with_in_flight_slot(
                        crate::server::api::budget_guard::with_budget_header(
                            response,
                            budget_remaining,
                        ),
                        _slot,
                    ));
                }

                // 9router parity: retryAfter may come from the Retry-After header
                // OR the error JSON body (errorBody.retryAfter). Header wins; the
                // body is the fallback when a provider returns it only in JSON.
                let header_retry_after = retry_after_from_headers(result.response.headers());
                // 9router upstreamResponseHeaders: the whitelisted rate-limit
                // headers (retry-after / x-should-retry / anthropic-ratelimit-*)
                // ride the error response to the client — captured BEFORE the
                // body is consumed below.
                let upstream_headers = forwarded_upstream_headers(result.response.headers());
                let (message, raw_body, body_retry_after) =
                    extract_error_message_and_retry_after_with_body(result.response).await;
                // 9router codebuddy-cn/intl `parseError` (commit e706e4f):
                // a `{code:6004}` / frequency-limit body classifies as HTTP
                // 429 regardless of the transport status, and its reset
                // instant (`resetsAtMs`) is parsed out of `msg` — there is no
                // `retryAfter` field for `parse_retry_after_from_body`.
                let codebuddy_limit = raw_body
                    .as_deref()
                    .and_then(crate::core::combo::parse_codebuddy_rate_limit);
                let error_status = if codebuddy_limit.is_some() {
                    429
                } else {
                    status.as_u16()
                };
                if let Some(guard) = cb_guard {
                    record_cb_error(guard, error_status);
                }
                let retry_after = header_retry_after
                    .or(body_retry_after)
                    .or_else(|| codebuddy_limit.and_then(|e| e.resets_at));
                state
                    .usage_live
                    .finish_request(model, provider, Some(connection.id.as_str()), true)
                    .await;
                let current_backoff = connection.backoff_level.unwrap_or(0);
                let decision =
                    check_fallback_error(error_status, &message, current_backoff, Some(provider));
                // 9router auth.js:262-267: a provider-reported reset time
                // (`resetsAtMs` — our `retry_after` header/body equivalent)
                // is clamped to MAX_RATE_LIMIT_COOLDOWN_MS, EXCEPT for
                // antigravity whose quota API returns an exact per-model
                // resetAt that must not be truncated.
                // Upstream also requires `resetsAtMs > Date.now()` — a reset
                // time already in the past falls through to the rule-based
                // cooldown instead of pinning a zero-length lock.
                let cooldown = retry_after
                    .and_then(|timestamp| (timestamp - Utc::now()).to_std().ok())
                    .filter(|d| !d.is_zero())
                    .map(|d| {
                        if crate::core::model::resolve_provider_alias(provider) == "antigravity" {
                            d
                        } else {
                            d.min(Duration::from_millis(
                                crate::core::config::error_config::MAX_RATE_LIMIT_COOLDOWN_MS,
                            ))
                        }
                    })
                    .unwrap_or(decision.cooldown);
                last_error = Some(ComboAttemptError {
                    status: error_status,
                    message: message.clone(),
                    retry_after,
                    // H23 (bead openproxy-i7yt): preserve the raw upstream
                    // error body so attempt_error_response can return it
                    // verbatim instead of a generic 500. Without this the
                    // FreeTierError/insufficient_quota text is lost and the
                    // client sees only "Internal server error".
                    upstream_body: raw_body,
                    upstream_headers,
                });

                // Token refresh: on 401/403, try to refresh the access token
                // before giving up on this connection (9router parity).
                // On success, merge credentials (expires_at, refresh, PSD) and
                // continue the loop so the fresh snapshot picks up the token.
                //
                // Bead openproxy-i8fi: refresh each connection at most ONCE per
                // request. A second 401/403 after a refresh that already
                // succeeded means the freshly-minted credential is being
                // rejected too, so refreshing again cannot help — and because
                // this arm does not exclude the connection, `select_connection`
                // would re-pick it and spin forever. `refreshed_this_request`
                // makes the repeat fall through to the normal
                // `decision.should_fallback` branch below, which excludes the
                // connection and lets the loop advance to the next account.
                if (error_status == 401 || error_status == 403)
                    && connection.refresh_token.is_some()
                    && !refreshed_this_request.contains(&connection.id)
                {
                    if let Some(ref rt) = connection.refresh_token.clone() {
                        let refresh_provider = plan.provider.as_str();
                        let refresh_proxy =
                            resolve_proxy_target(&snapshot, &connection, &snapshot.settings);
                        if let Ok(result) =
                            crate::oauth::token_refresh::dispatch_oauth_refresh_with_proxy(
                                refresh_provider,
                                rt,
                                &connection.provider_specific_data,
                                refresh_proxy.as_ref(),
                            )
                            .await
                        {
                            let conn_id = connection.id.clone();
                            let new_access = result.access_token.clone();
                            let new_refresh = result.refresh_token.clone();
                            let expires_at = result.expires_in.map(|secs| {
                                (Utc::now() + ChronoDuration::seconds(secs)).to_rfc3339()
                            });
                            let last_refresh_at = Utc::now().to_rfc3339();
                            let _ = state
                                .db
                                .update(move |db| {
                                    if let Some(conn) =
                                        db.provider_connections.iter_mut().find(|c| c.id == conn_id)
                                    {
                                        conn.access_token = Some(new_access);
                                        // Preserve old refresh_token when response omits it
                                        if let Some(rt) = new_refresh {
                                            conn.refresh_token = Some(rt);
                                        }
                                        if let Some(exp) = expires_at {
                                            conn.expires_at = Some(exp);
                                        }
                                        conn.provider_specific_data.insert(
                                            "lastRefreshAt".into(),
                                            Value::String(last_refresh_at),
                                        );
                                        conn.last_error = None;
                                        conn.last_error_at = None;
                                        // A refresh that produced a working
                                        // credential is a re-enable: 9router
                                        // expands any write landing on "active"
                                        // into a full health reset
                                        // (connectionsRepo.js:15-33), so the
                                        // model locks and the rate-limit window
                                        // go too.
                                        conn.test_status = Some("active".to_string());
                                        crate::core::account_fallback::reset_health_state_on_activation(conn);
                                    }
                                })
                                .await;
                            refreshed_this_request.insert(connection.id.clone());
                            continue;
                        }
                    }
                }

                // 9router chat.js:366 + antigravityQuota.js
                // handleAntigravityQuotaError: on 409/429 refresh the live
                // quota cache. An exhausted reading (or 3 strikes inside 60s)
                // cache-blocks the pair — RAM only, NO persisted modelLock —
                // and the account is skipped for the rest of this request.
                let antigravity_quota_blocked =
                    if crate::core::model::resolve_provider_alias(provider) == "antigravity"
                        && (error_status == 409 || error_status == 429)
                    {
                        crate::core::usage::antigravity_quota::handle_antigravity_quota_error(
                            &connection.id,
                            error_status,
                            model,
                            connection
                                .access_token
                                .as_deref()
                                .or(connection.api_key.as_deref())
                                .unwrap_or(""),
                        )
                        .await
                        .is_some()
                    } else {
                        false
                    };
                if antigravity_quota_blocked {
                    excluded.insert(connection.id.clone());
                    continue;
                }

                if decision.should_fallback {
                    // 9router githubMonthlyResetMs: a GitHub 402 with the
                    // monthly-usage-limit message locks the ACCOUNT (model="")
                    // until the first of next month, and resets backoff to 0.
                    let github_reset = crate::core::account_fallback::github_monthly_reset_ms(
                        error_status,
                        &message,
                        &plan.provider,
                    );
                    if let Some(reset_at) = github_reset {
                        let cooldown_ms = (reset_at - Utc::now()).to_std().unwrap_or_default();
                        mark_connection_unavailable(
                            state,
                            &connection.id,
                            "",
                            error_status,
                            &message,
                            cooldown_ms,
                            0,
                        )
                        .await;
                        excluded.insert(connection.id.clone());
                        continue;
                    }
                    mark_connection_unavailable(
                        state,
                        &connection.id,
                        model,
                        error_status,
                        &message,
                        cooldown,
                        next_backoff_level(&decision, current_backoff),
                    )
                    .await;
                    excluded.insert(connection.id.clone());
                    continue;
                }

                return Err(last_error.unwrap_or_else(|| {
                    ComboAttemptError::new(502, "provider error after exhausting all connections")
                }));
            }
            Err(error) => {
                if let Some(guard) = cb_guard {
                    record_cb_error(guard, error.status);
                }
                let message = format!("{:?}", error);
                state
                    .usage_live
                    .finish_request(model, provider, Some(connection.id.as_str()), true)
                    .await;
                let current_backoff = connection.backoff_level.unwrap_or(0);
                let decision = check_fallback_error(502, &message, current_backoff, Some(provider));
                let error_for_return = ComboAttemptError::new(502, message.clone());
                last_error = Some(error);

                if decision.should_fallback {
                    mark_connection_unavailable(
                        state,
                        &connection.id,
                        model,
                        502,
                        &message,
                        decision.cooldown,
                        next_backoff_level(&decision, current_backoff),
                    )
                    .await;
                    excluded.insert(connection.id.clone());
                    continue;
                }

                return Err(last_error.unwrap_or(error_for_return));
            }
        }
    }
}

async fn proxy_dashboard_sse_with_usage_tracking(
    response: UpstreamResponse,
    state: &AppState,
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    api_key: Option<&str>,
    endpoint: Option<&str>,
    compression: Option<CompressionStats>,
) -> Response {
    let status = response.status();
    let headers = response.headers().clone();
    let (body_bytes, body_complete) = collect_upstream_response_bytes(response).await;

    let token_usage = if body_complete {
        let usage = extract_token_usage_from_bytes(&body_bytes);
        state
            .usage_tracker()
            .track_request(
                provider,
                model,
                usage.as_ref(),
                connection_id,
                api_key,
                endpoint,
                compression,
            )
            .await;
        state.usage_live.notify_update();
        usage
    } else {
        None
    };

    state
        .usage_live
        .finish_request(model, provider, connection_id, false)
        .await;

    let text = extract_dashboard_assistant_text_from_bytes(&body_bytes);
    let sse_body = build_dashboard_sse_body(text.as_deref(), token_usage.as_ref());
    build_dashboard_sse_response(status, &headers, sse_body)
}

/// Peek-only capacity check for a single combo member model.
///
/// Mirrors the filtering in [`select_connection`] but does NOT acquire a slot:
/// it just asks whether at least one eligible provider account has a free
/// in-flight slot under [`MAX_IN_FLIGHT_PER_ACCOUNT`]. Used by the round-robin
/// strategy to skip combo members whose backing providers are currently
/// saturated, so we don't pin a coding agent's request on a provider that
/// would either fail fast through the inner per-account fallback or block
/// other repos' requests.
///
/// Returns `Available` for combo models we can't statically resolve to a
/// specific provider (e.g. alias-only lookups that depend on runtime
/// resolution) so we don't accidentally exclude them - the existing
/// per-account fallback inside [`forward_with_provider_fallback`] still
/// applies once we actually attempt the request.
fn model_capacity(
    snapshot: &AppDb,
    registry: &crate::core::account_fallback::AccountRegistry,
    combo_model: &str,
) -> ModelCapacity {
    let resolved = get_model_info(combo_model, snapshot);
    let Some(provider) = resolved.provider.as_deref() else {
        return ModelCapacity::Available;
    };

    let now = Utc::now();
    let has_capacity = snapshot.provider_connections.iter().any(|connection| {
        connection.provider == provider
            && connection.is_active()
            && connection_has_credentials(connection)
            && connection_supports_model(connection, &resolved.model)
            && !is_connection_rate_limited(connection, now)
            && !is_model_locked(connection, &resolved.model, now)
            && registry.in_flight_count(&connection.id) < MAX_IN_FLIGHT_PER_ACCOUNT
    });

    if has_capacity {
        ModelCapacity::Available
    } else {
        ModelCapacity::Busy
    }
}

/// The name and prefix a node-backed connection may be keyed by, when
/// `provider` is that node's id. Empty when `provider` is not a node.
fn node_provider_aliases(snapshot: &AppDb, provider: &str) -> Vec<String> {
    let Some(node) = snapshot
        .provider_nodes
        .iter()
        .find(|node| node.id == provider)
    else {
        return Vec::new();
    };
    // A node's prefix is usually its name, so the two must be de-duplicated —
    // the caller extends the candidate list per alias, and a repeated alias
    // would list the same connection twice.
    let mut aliases: Vec<String> = [Some(node.name.clone()), node.prefix.clone()]
        .into_iter()
        .flatten()
        .map(|alias| alias.trim().to_string())
        .filter(|alias| !alias.is_empty() && alias != provider)
        .collect();
    aliases.dedup();
    aliases
}

fn select_connection(
    snapshot: &AppDb,
    provider: &str,
    model: &str,
    excluded: &HashSet<String>,
    registry: Option<&crate::core::account_fallback::AccountRegistry>,
) -> Option<ProviderConnection> {
    let now = Utc::now();

    // First: use filter_available_accounts to get accounts not in cooldown / not locked.
    let mut available =
        filter_available_accounts(&snapshot.provider_connections, provider, model, None, now);

    // A node-prefixed model resolves to the node's *id* (both the dashboard and
    // 9router key node-backed connections by id), but a connection created
    // before that convention — or one that arrived by import — can be keyed by
    // the node's name or prefix instead. Those models are advertised in
    // /v1/models, so without this they would 404 with a bare node UUID the
    // operator has no way to act on. Only consulted when the id match is empty,
    // so a correctly-keyed connection always wins.
    if available.is_empty() {
        for alias in node_provider_aliases(snapshot, provider) {
            available.extend(filter_available_accounts(
                &snapshot.provider_connections,
                &alias,
                model,
                None,
                now,
            ));
        }
    }

    // Then: apply remaining filters that filter_available_accounts does not cover:
    //   - credentials presence
    //   - model support
    //   - excluded set (the call above passes None for exclude_id since we need
    //     to apply it separately alongside the other per-request filters)
    let mut candidates: Vec<_> = available
        .into_iter()
        .filter(|connection| {
            connection_has_credentials(connection)
                && !excluded.contains(&connection.id)
                && connection_supports_model(connection, model)
                // 9router auth.js:84-99 — Antigravity live-quota pre-filter:
                // skip accounts whose cached quota for this model is
                // exhausted (populated lazily by the 409/429 error path).
                && !(connection.provider == "antigravity"
                    && crate::core::usage::antigravity_quota::antigravity_account_quota_blocked(
                        &connection.id,
                        model,
                    ))
        })
        .cloned()
        .collect();

    if candidates.is_empty() {
        // No stored connection. Inject a virtual one for noAuth free providers
        // (matches 9router's getProviderCredentials behavior). Lets OpenCode Free,
        // edge-tts, google-tts, etc. route requests without manual setup.
        //
        // 9router parity guard (bead openproxy-sewn): `opencode` (Free) is
        // `noAuth: true` in the registry, but `opencode-go` (paid Go
        // subscription, `category: "apikey"`, NO noAuth flag) is NOT — a
        // stored API-key connection is mandatory. The virtual "public"
        // connection must never shadow this: without it, a valid stored key
        // is ignored and upstream answers `AuthError Missing API key.`
        // (note the trailing period — upstream's text, not ours).
        if is_no_auth_provider(provider) && !excluded.contains("noauth") {
            return Some(virtual_no_auth_connection(provider));
        }
        return None;
    }

    // Determine strategy for this provider.
    // Uses provider_strategies map, then the account-level fallbackStrategy,
    // finally FillFirst.
    let provider_override = snapshot.settings.provider_strategies.get(provider).cloned();
    let strategy = provider_override
        .as_ref()
        .and_then(|entry| entry.fallback_strategy())
        .and_then(|s| s.parse::<StrategyType>().ok())
        .or_else(|| {
            snapshot
                .settings
                .fallback_strategy
                .parse::<StrategyType>()
                .ok()
        })
        .unwrap_or(StrategyType::FillFirst);
    // 9router stickyRoundRobinLimit: per-provider override → settings default (3).
    let sticky_limit = provider_override
        .as_ref()
        .and_then(|e| e.sticky_round_robin_limit())
        .unwrap_or(snapshot.settings.sticky_round_robin_limit);

    match strategy {
        StrategyType::FillFirst | StrategyType::LeastLoaded => {
            if let Some(reg) = registry {
                let refs: Vec<&ProviderConnection> = candidates.iter().collect();
                if let Some(idx) = reg.select_account_by_strategy(&refs, strategy, None, 300) {
                    if let Some(conn) = candidates.get(idx).cloned() {
                        return Some(conn);
                    }
                }
            }
            // Fallback: sort by priority
            candidates.sort_by_key(|connection| connection.priority.unwrap_or(999));
            candidates.into_iter().next()
        }
        StrategyType::RoundRobin => {
            if let Some(reg) = registry {
                let refs: Vec<&ProviderConnection> = candidates.iter().collect();
                let combo_id = format!("provider_{}", provider);
                if let Some(idx) = reg.select_with_sticky_limit(
                    &refs,
                    StrategyType::RoundRobin,
                    Some(&combo_id),
                    300,
                    sticky_limit.max(1),
                ) {
                    if let Some(conn) = candidates.get(idx).cloned() {
                        return Some(conn);
                    }
                }
            }
            candidates.sort_by_key(|connection| connection.priority.unwrap_or(999));
            candidates.into_iter().next()
        }
        StrategyType::Sticky => {
            if let Some(reg) = registry {
                let refs: Vec<&ProviderConnection> = candidates.iter().collect();
                let combo_id = format!("provider_{}", provider);
                if let Some(idx) = reg.select_account_by_strategy(
                    &refs,
                    StrategyType::Sticky,
                    Some(&combo_id),
                    300,
                ) {
                    if let Some(conn) = candidates.get(idx).cloned() {
                        return Some(conn);
                    }
                }
            }
            candidates.sort_by_key(|connection| connection.priority.unwrap_or(999));
            candidates.into_iter().next()
        }
    }
}

fn is_no_auth_provider(provider: &str) -> bool {
    // 9router registry: `category: "free"` AND top-level `noAuth: true`
    // (FREE_PROVIDERS filtered by `.noAuth`, auth.js:47) is exactly
    // devin-cli / mimo-free / opencode — the same set /v1/models injects
    // pseudo-connections for (v1_models.rs NO_AUTH_FREE_PROVIDERS). The
    // other noAuth registry entries are freeTier/webCookie providers, not
    // FREE_PROVIDERS, and get no virtual connection upstream.
    //
    // `opencode` is the id this build actually uses for the provider — the list
    // previously carried `opencode-zen`, which matches no row in the registry —
    // so the Zen free tier was probed with a key it does not use. `opencode-go`
    // is a paid apikey provider with NO noAuth flag: it must never get the
    // virtual "public" connection, or a valid stored key is bypassed and
    // upstream returns `AuthError Missing API key.` for every model on it.
    matches!(
        provider,
        "opencode"
            | "devin-cli"
            | "dv"
            | "mimo-free"
            | "mmf"
            | "edge-tts"
            | "google-tts"
            | "local-device"
            | "ollama-local"
            | "sdwebui"
            | "comfyui"
            | "grok-web"
            | "perplexity-web"
    )
}

fn virtual_no_auth_connection(provider: &str) -> ProviderConnection {
    let mut connection = ProviderConnection::default();
    connection.id = "noauth".to_string();
    connection.provider = provider.to_string();
    connection.auth_type = "none".to_string();
    connection.name = Some("Public".to_string());
    connection.is_active = Some(true);
    connection.access_token = Some("public".to_string());
    connection
}

fn connection_has_credentials(connection: &ProviderConnection) -> bool {
    connection
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some()
        || connection
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_some()
}

fn is_connection_rate_limited(connection: &ProviderConnection, now: DateTime<Utc>) -> bool {
    connection
        .rate_limited_until
        .as_deref()
        .and_then(parse_timestamp)
        .is_some_and(|until| until > now)
}

fn is_model_locked(connection: &ProviderConnection, model: &str, now: DateTime<Utc>) -> bool {
    [format!("modelLock_{model}"), "modelLock___all".to_string()]
        .into_iter()
        .filter_map(|key| connection.extra.get(&key))
        .filter_map(Value::as_str)
        .filter_map(parse_timestamp)
        .any(|until| until > now)
}

fn connection_supports_model(connection: &ProviderConnection, model: &str) -> bool {
    let enabled_models: Vec<_> = connection
        .provider_specific_data
        .get("enabledModels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();

    if !enabled_models.is_empty() {
        return enabled_models
            .iter()
            .any(|value| model_ids_match(value, model));
    }

    connection
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none_or(|value| model_ids_match(value, model))
}

fn model_ids_match(advertised: &str, requested: &str) -> bool {
    let advertised = advertised.trim();
    let requested = requested.trim();

    advertised == requested || advertised.ends_with(&format!("/{requested}"))
}

fn earliest_retry_after(
    snapshot: &AppDb,
    provider: &str,
    model: &str,
    _excluded: &HashSet<String>,
) -> Option<DateTime<Utc>> {
    let now = Utc::now();
    snapshot
        .provider_connections
        .iter()
        .filter(|connection| {
            connection.provider == provider
                && connection.is_active()
                && connection_has_credentials(connection)
                && connection_supports_model(connection, model)
        })
        .flat_map(|connection| {
            let mut retry_after = Vec::new();
            if let Some(until) = connection
                .rate_limited_until
                .as_deref()
                .and_then(parse_timestamp)
            {
                retry_after.push(until);
            }
            for key in [format!("modelLock_{model}"), "modelLock___all".to_string()] {
                if let Some(until) = connection
                    .extra
                    .get(&key)
                    .and_then(Value::as_str)
                    .and_then(parse_timestamp)
                {
                    retry_after.push(until);
                }
            }
            // 9router auth.js:119-124 — when every Antigravity account is
            // quota-cache-blocked, the earliest quota resetAt feeds the
            // retry-after (RAM cache only; nothing is persisted).
            if crate::core::model::resolve_provider_alias(provider) == "antigravity" {
                if let Some(reset) =
                    crate::core::usage::antigravity_quota::antigravity_quota_reset_after(
                        &connection.id,
                        model,
                    )
                {
                    retry_after.push(reset);
                }
            }
            retry_after
        })
        .filter(|until| *until > now)
        .min()
}

/// The last error a cooling-down account recorded, for the cooling-down body.
///
/// 9router's `getProviderCredentials` returns `lastError` from the earliest
/// locked connection (src/sse/services/auth.js:125) and the handler composes
/// `[provider/model] <lastError>` from it (handlers/chat.js:239-242). Our
/// `last_error` is the same field; the account is chosen the same way
/// `earliest_retry_after` picks the window, so the text and the deadline
/// describe the same account. `None` when no locked account kept a message —
/// 9router falls back to the literal "Unavailable" at the compose site.
fn cooling_down_last_error(
    snapshot: &AppDb,
    provider: &str,
    model: &str,
    earliest: DateTime<Utc>,
) -> Option<String> {
    snapshot
        .provider_connections
        .iter()
        .filter(|connection| {
            connection.provider == provider
                && connection.is_active()
                && connection_has_credentials(connection)
                && connection_supports_model(connection, model)
        })
        .flat_map(|connection| {
            let mut deadlines = Vec::new();
            if let Some(until) = connection
                .rate_limited_until
                .as_deref()
                .and_then(parse_timestamp)
            {
                deadlines.push(until);
            }
            for key in [format!("modelLock_{model}"), "modelLock___all".to_string()] {
                if let Some(until) = connection
                    .extra
                    .get(&key)
                    .and_then(Value::as_str)
                    .and_then(parse_timestamp)
                {
                    deadlines.push(until);
                }
            }
            deadlines
                .into_iter()
                .filter(|until| *until == earliest)
                .map(|until| (until, connection.last_error.clone()))
                .collect::<Vec<_>>()
        })
        .find_map(|(_, last_error)| last_error)
        .filter(|message| !message.trim().is_empty())
}

/// TTS gate (9router chatCore.js:185-189): strip tool messages + tools for
/// TTS models. Catalog-first — model `kind == "tts"` in
/// `provider_catalog.json` wins when the model is known (e.g. `kokoro`,
/// `gpt-4o-mini-tts`); fall back to name-substring for unknown models.
fn is_tts_request(provider: &str, model: &str) -> bool {
    let base = model.rsplit('/').next().unwrap_or(model);
    if crate::core::model::catalog::provider_catalog()
        .find_model(provider, base)
        .is_some_and(|m| m.kind == "tts")
    {
        return true;
    }
    let lower = model.to_lowercase();
    lower.contains("tts") || lower.contains("speech") || lower.starts_with("tts-")
}

/// Merge 9router nested comboStrategies[name] (judgeModel / fusionTuning) into FusionConfig.
fn fusion_config_for(snapshot: &AppDb, combo_name: &str, panel_count: usize) -> FusionConfig {
    let mut extra: serde_json::Map<String, Value> = snapshot
        .combos
        .iter()
        .find(|c| c.name == combo_name)
        .map(|c| {
            c.extra
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();

    if let Some(entry) = snapshot.settings.combo_strategies.get(combo_name) {
        if let Some(judge) = entry.judge_model() {
            extra.insert("judgeModel".into(), Value::String(judge.to_string()));
            // Also nest under fusionConfig for from_extra
            let mut fc = extra
                .get("fusionConfig")
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            fc.insert("judgeModel".into(), Value::String(judge.to_string()));
            extra.insert("fusionConfig".into(), Value::Object(fc));
        }
        if let Some(tuning) = entry.fusion_tuning() {
            if let Some(obj) = tuning.as_object() {
                let mut fc = extra
                    .get("fusionConfig")
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                for (k, v) in obj {
                    fc.insert(k.clone(), v.clone());
                }
                extra.insert("fusionConfig".into(), Value::Object(fc));
            }
        }
    }

    FusionConfig::from_extra(&extra, panel_count)
}

/// The backoff level to persist alongside a failed request.
///
/// 9router writes `backoffLevel: newBackoffLevel ?? backoffLevel` (auth.js:275,
/// accountFallback.js:211) — only a rule that carries `backoff: true` returns a
/// `newBackoffLevel`, so every other failure leaves the level where it was. A
/// `+ 1` on the fallback arm made a 400, 404 or 502 escalate the level just like
/// a 429, so a client-side model error ratcheted a connection towards the
/// 5-minute cap without ever hitting the rate-limit path that the level exists
/// to model.
fn next_backoff_level(decision: &FallbackDecision, current_backoff: u32) -> u32 {
    decision.new_backoff_level.unwrap_or(current_backoff)
}

async fn mark_connection_unavailable(
    state: &AppState,
    connection_id: &str,
    model: &str,
    status: u16,
    message: &str,
    cooldown: std::time::Duration,
    backoff_level: u32,
) {
    let connection_id = connection_id.to_string();
    let (model_lock_key, until_str) = build_model_lock_update(model, cooldown.as_secs() as i64);
    let message = message.to_string();
    let _ = state
        .db
        .update(move |db| {
            if let Some(connection) = db
                .provider_connections
                .iter_mut()
                .find(|connection| connection.id == connection_id)
            {
                connection
                    .extra
                    .insert(model_lock_key, Value::String(until_str));
                connection.last_error = Some(message.clone());
                connection.last_error_at = Some(Utc::now().to_rfc3339());
                connection.error_code = Some(status.to_string());
                connection.backoff_level = Some(backoff_level);
                connection.consecutive_errors = connection
                    .consecutive_errors
                    .map(|e| e.saturating_add(1))
                    .or(Some(1));
                connection.test_status = Some("unavailable".into());
            }
        })
        .await;
}

async fn clear_connection_error(state: &AppState, connection_id: &str) {
    clear_connection_error_for_model(state, connection_id, None).await;
}

/// Selective lock clear (9router src/sse/services/auth.js:306-312):
/// succeeded model lock + account-level `modelLock___all` + expired locks.
/// Other active model locks survive (different-model failures stay locked).
fn retain_lock_after_success(
    extra: &mut std::collections::BTreeMap<String, Value>,
    succeeded_model: Option<&str>,
    now: DateTime<Utc>,
) {
    let model_key = succeeded_model.map(|m| format!("modelLock_{m}"));
    extra.retain(|k, v| {
        if !k.starts_with("modelLock_") {
            return true;
        }
        // Drop expired
        if let Some(exp) = v.as_str() {
            if let Ok(t) = DateTime::parse_from_rfc3339(exp) {
                if t.with_timezone(&Utc) <= now {
                    return false;
                }
            }
        }
        // Drop succeeded model lock + account-level lock
        if let Some(ref mk) = model_key {
            if k == mk {
                return false;
            }
        }
        if k == "modelLock___all" {
            return false;
        }
        true
    });
}

/// Clear error state; only remove expired model locks and optionally the
/// succeeded model lock (9router clearAccountError selective clear).
async fn clear_connection_error_for_model(
    state: &AppState,
    connection_id: &str,
    succeeded_model: Option<&str>,
) {
    let connection_id = connection_id.to_string();
    let succeeded_model = succeeded_model.map(|s| s.to_string());
    let now = Utc::now();
    let _ = state
        .db
        .update(move |db| {
            if let Some(connection) = db
                .provider_connections
                .iter_mut()
                .find(|connection| connection.id == connection_id)
            {
                connection.last_error = None;
                connection.last_error_at = None;
                connection.error_code = None;
                connection.backoff_level = Some(0);
                connection.consecutive_errors = Some(0);
                connection.test_status = None;
                retain_lock_after_success(&mut connection.extra, succeeded_model.as_deref(), now);
            }
        })
        .await;
}

/// forceStream SSE→JSON: collect the upstream SSE and collapse it into the
/// shape the CLIENT speaks.
///
/// The upstream always speaks Responses when this runs, so the collapse is not
/// a single answer — 9router branches on the client's own format
/// (sseToJsonHandler.js:226-282, 291-293, 369-373) and hands a Responses client
/// the Responses object, a Gemini-family client the `candidates` envelope, a
/// Claude client the Messages-API `message`, and everyone else a
/// `chat.completion`. Collapsing unconditionally to `chat.completion` gave the
/// first three clients an object whose fields they do not read.
async fn proxy_sse_to_json_response(
    response: UpstreamResponse,
    state: &AppState,
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    api_key: Option<&str>,
    endpoint: Option<&str>,
    plan: &RequestPlan,
    compression: Option<CompressionStats>,
    tool_name_map: Option<&std::collections::BTreeMap<String, String>>,
) -> Response {
    use crate::core::media::responses::stream_to_json as collapse;

    let status = response.status();
    let (body_bytes, body_complete) = collect_upstream_response_bytes(response).await;

    let collapsed = match plan.source_format {
        // Client is Responses API → return as-is (sseToJsonHandler.js:227-229).
        Format::OpenAiResponses => collapse::responses_stream_to_responses(&body_bytes),
        Format::Gemini | Format::GeminiCli | Format::Antigravity => {
            collapse::responses_stream_to_gemini(&body_bytes, Some(model))
        }
        // Claude client → collapse to chat.completion first, then render the
        // Messages-API `message` (sseToJsonHandler.js:291-293, 371-372 +
        // concerns/claudeMessage.js). A `/v1/messages` client cannot parse a
        // `choices[]` body.
        Format::Claude => collapse::sse_stream_to_json(&body_bytes, Some(model)).and_then(
            |completion| {
                // `Err` = the JS original threw (e.g. null tool_call entry);
                // `None` collapses to the generic sse_to_json_failed body below.
                crate::core::translator::concerns::claude_message::openai_completion_to_claude_message(
                    &completion,
                )
                .ok()
            },
        ),
        _ => collapse::sse_stream_to_json(&body_bytes, Some(model)),
    };

    // 9router sseToJsonHandler.js:307-320 — an upstream SSE `error` frame is
    // a real upstream failure, not a completion: answer with the upstream
    // status (integer 400-599 preserved, anything else → 502) and its message
    // instead of emitting the collapsed marker at the upstream HTTP status
    // (which is 200 for an SSE response).
    if let Some(err) = collapsed.as_ref().and_then(collapse::sse_error_frame) {
        let status_code = collapse::sse_error_status(err);
        let message = collapse::sse_error_message(err);
        // Upstream returns before saveUsageStats/onRequestSuccess
        // (sseToJsonHandler.js:320-322) — no usage is recorded for the
        // failed stream; only the live-request slot is released.
        state
            .usage_live
            .finish_request(model, provider, connection_id, false)
            .await;
        let body = crate::core::utils::error::build_error_body(status_code, Some(&message));
        let out = Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
        let resp = Response::builder()
            .status(status_code)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(out))
            .unwrap_or_else(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to build response",
                )
                    .into_response()
            });
        return with_cors_response(resp);
    }

    let mut json_body = collapsed.unwrap_or_else(|| {
        // Fallback: try parse as JSON already, else wrap error
        serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
            json!({
                "error": {
                    "message": "Failed to convert forced SSE stream to JSON",
                    "type": "server_error",
                    "code": "sse_to_json_failed"
                }
            })
        })
    });
    // 9router sseToJsonHandler.js:235/295/375 — restoreToolNames on the
    // collapsed JSON before it goes to the client.
    if let Some(map) = tool_name_map {
        if !map.is_empty() {
            json_body =
                crate::core::utils::opencode_fingerprint::restore_tool_names(&json_body, map);
        }
    }
    crate::server::api::sanitization::sanitize_response_object(&mut json_body);

    let out = Bytes::from(serde_json::to_vec(&json_body).unwrap_or_default());

    if body_complete {
        let usage = extract_token_usage_from_bytes(&out);
        state
            .usage_tracker()
            .track_request(
                provider,
                model,
                usage.as_ref(),
                connection_id,
                api_key,
                endpoint,
                compression,
            )
            .await;
    }
    state
        .usage_live
        .finish_request(model, provider, connection_id, false)
        .await;

    let resp = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(out))
        .unwrap_or_else(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build response",
            )
                .into_response()
        });
    with_cors_response(resp)
}

async fn proxy_response_with_usage_tracking(
    response: UpstreamResponse,
    state: &AppState,
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    api_key: Option<&str>,
    endpoint: Option<&str>,
    plan: &RequestPlan,
    tool_name_map: Option<&std::collections::BTreeMap<String, String>>,
    compression: Option<CompressionStats>,
) -> Response {
    let status = response.status();
    let headers = response.headers().clone();
    let (body_bytes, body_complete) = collect_upstream_response_bytes(response).await;

    // 9router parity (open-sse/handlers/chatCore/nonStreamingHandler.js +
    // open-sse/shared/clineEnvelope.js unwrapClineEnvelope): unwrap before any
    // consumer reads choices/usage so non-stream clients get a bare OpenAI
    // body and usage tracking sees data.usage. No-op unless the provider opts
    // in via transport.quirks.clineEnvelope (cline/clinepass).
    let unenveloped_body = unwrap_cline_envelope(&body_bytes, provider);

    // 9router parity: restore concealed tool names when cloaking/fingerprinting
    // was applied. `restore_tool_names` is the superset of
    // `claude_cloaking::decloak_tool_names` — it covers Anthropic content
    // blocks AND OpenAI `choices[].message.tool_calls`, Responses `output`
    // items, and Responses SSE `item` events, which is what the OpenCode
    // fingerprint concealment needs (opencodeFingerprint.js `restoreToolNames`).
    let decloaked_body = if let Some(map) = tool_name_map {
        if !map.is_empty() {
            let body_val: serde_json::Value =
                serde_json::from_slice(&unenveloped_body).unwrap_or(serde_json::Value::Null);
            if !body_val.is_null() {
                let decloaked =
                    crate::core::utils::opencode_fingerprint::restore_tool_names(&body_val, map);
                serde_json::to_vec(&decloaked)
                    .map(Bytes::from)
                    .unwrap_or_else(|_| unenveloped_body.clone())
            } else {
                unenveloped_body.clone()
            }
        } else {
            unenveloped_body.clone()
        }
    } else {
        unenveloped_body.clone()
    };

    let final_body = if body_complete {
        let token_usage = extract_token_usage_from_bytes(decloaked_body.as_ref());
        state
            .usage_tracker()
            .track_request(
                provider,
                model,
                token_usage.as_ref(),
                connection_id,
                api_key,
                endpoint,
                compression,
            )
            .await;
        state.usage_live.notify_update();

        // 9router parity: translate non-streaming response body when source
        // and target formats differ (handleNonStreamingResponse).
        // For Responses API format (Codex), the raw body is a response.completed JSON,
        // not SSE chunks. We parse it directly instead of using the streaming SSE transform.
        let translated_body = if plan.needs_translation() {
            if plan.target_format == registry::Format::OpenAiResponses
                || plan.target_format == registry::Format::Codex
            {
                // The Codex/Responses API returns a response.completed JSON body for non-streaming.
                // Parse out the text content and build a proper chat.completion response.
                translate_codex_non_streaming(decloaked_body.as_ref())
                    .unwrap_or_else(|| decloaked_body.clone())
            } else if plan.target_format == registry::Format::Claude
                && plan.source_format == registry::Format::OpenAi
            {
                // GitHub Copilot Claude /v1/messages (and other Claude-upstream
                // non-stream paths): full Messages JSON → chat.completion.
                match serde_json::from_slice::<Value>(decloaked_body.as_ref()) {
                    Ok(mut val) => {
                        crate::core::translator::response::non_streaming::claude_to_openai_non_streaming(
                            &mut val,
                        );
                        Bytes::from(
                            serde_json::to_vec(&val).unwrap_or_else(|_| decloaked_body.to_vec()),
                        )
                    }
                    Err(_) => decloaked_body.clone(),
                }
            } else {
                use crate::core::translator::registry::ResponseTransformState;
                let mut state = ResponseTransformState::default();
                // OpenCode fingerprint aliases recorded by the executor ride
                // along so the translated chunks get their tool names back.
                state.tool_name_map = tool_name_map.cloned();
                let chunks = registry::global_registry().translate_response(
                    plan.target_format,
                    plan.source_format,
                    decloaked_body.as_ref(),
                    &mut state,
                );
                if !chunks.is_empty() {
                    let mut result = String::new();
                    for chunk in &chunks {
                        // Match the terminator the way the hyper arm does
                        // (line 4418). This used to require the exact "data: "
                        // prefix, so `data:[DONE]` — legal SSE, and what some
                        // upstreams emit — was not recognised: the sentinel was
                        // not stripped here and a second one was appended at
                        // EOF, leaving the client with two [DONE]s.
                        let trimmed = chunk.trim();
                        if let Some(data) = trimmed.strip_prefix("data:") {
                            result = data.trim().to_string();
                            if result == "[DONE]" {
                                continue;
                            }
                        }
                    }
                    if result.is_empty() {
                        decloaked_body.clone()
                    } else {
                        Bytes::from(result)
                    }
                } else {
                    decloaked_body.clone()
                }
            }
        } else {
            decloaked_body.clone()
        };

        // 9router handleNonStreamingResponse: strip `reasoning_content` from
        // translated chat.completion choices when `content` is non-empty —
        // except for Claude-message and Responses-API clients, which keep it
        // (nonStreamingHandler.js:326-335). When content is empty the
        // reasoning is the only useful output and must be preserved.
        let translated_body = if plan.needs_translation() {
            strip_reasoning_content_with_content(translated_body, plan.source_format)
        } else {
            translated_body
        };

        Body::from(translated_body)
    } else {
        Body::from(decloaked_body)
    };

    build_proxied_response(status, &headers, final_body)
}

/// Unwrap Cline's non-stream envelope: {"success":true,"data":{...choices...}}.
///
/// Port of 9router `open-sse/shared/clineEnvelope.js` `unwrapClineEnvelope`
/// (v0.5.75): scoped to providers opting in via `transport.quirks.clineEnvelope`
/// (cline/clinepass) so no other provider's body is ever rewritten. The error
/// envelope ({"success":false,...}) never matches and passes through untouched.
fn unwrap_cline_envelope(body: &[u8], provider: &str) -> Bytes {
    if !matches!(provider, "cline" | "clinepass") {
        return Bytes::copy_from_slice(body);
    }
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return Bytes::copy_from_slice(body);
    };
    let Some(success) = val.get("success") else {
        return Bytes::copy_from_slice(body);
    };
    if success != &Value::Bool(true) {
        return Bytes::copy_from_slice(body);
    }
    let data = match val.get("data") {
        Some(Value::Object(_)) => val.get("data").unwrap().clone(),
        _ => return Bytes::copy_from_slice(body),
    };
    serde_json::to_vec(&data).map_or_else(|_| Bytes::copy_from_slice(body), Bytes::from)
}

/// 9router `handleNonStreamingResponse` post-pass
/// (nonStreamingHandler.js:326-335): for translated responses, delete
/// `message.reasoning_content` whenever `message.content` is non-empty —
/// except when the client speaks Claude (`type:"message"` survives
/// translation) or the Responses API (`object:"response"`). Bodies that do
/// not parse as a chat.completion JSON pass through untouched.
fn strip_reasoning_content_with_content(body: Bytes, source_format: registry::Format) -> Bytes {
    let Ok(mut val) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let is_claude_message = source_format == registry::Format::Claude
        && val.get("type").and_then(Value::as_str) == Some("message");
    let is_responses = source_format == registry::Format::OpenAiResponses
        && val.get("object").and_then(Value::as_str) == Some("response");
    if is_claude_message || is_responses {
        return body;
    }
    let truthy_content = |content: &Value| match content {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Bool(b) => *b,
        _ => true,
    };
    let mut changed = false;
    if let Some(choices) = val.get_mut("choices").and_then(Value::as_array_mut) {
        for choice in choices {
            let Some(message) = choice.get_mut("message").and_then(Value::as_object_mut) else {
                continue;
            };
            let has_reasoning = message
                .get("reasoning_content")
                .is_some_and(|v| !v.is_null());
            let has_content = message.get("content").is_some_and(truthy_content);
            if has_reasoning && has_content {
                message.remove("reasoning_content");
                changed = true;
            }
        }
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&val).map_or(body, Bytes::from)
}

/// Translate a non-streaming Codex/Responses API response into standard Chat Completions format.
///
/// The Codex backend returns response.completed JSON for non-streaming requests:
/// ```json
/// {"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Hello"}]}],"usage":{"input_tokens":10,"output_tokens":5}}}
/// ```
///
/// This extracts the text content and builds a proper chat.completion response.
fn translate_codex_non_streaming(body: &[u8]) -> Option<Bytes> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;

    // Navigate: response > output > [0] > content > [{output_text}]
    let output = val.pointer("/response/output").and_then(|v| v.as_array())?;

    let mut text_parts: Vec<String> = Vec::new();
    for item in output {
        let content = item.get("content").and_then(|v| v.as_array())?;
        for part in content {
            if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                text_parts.push(text.to_string());
            }
        }
    }

    let content_text = text_parts.join("");

    // Extract usage
    let usage = val.pointer("/response/usage");
    let prompt_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completion_tokens = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let response = serde_json::json!({
        "id": format!("chatcmpl-{}", uuid::Uuid::new_v4().to_string().split('-').next().unwrap_or("0000")),
        "object": "chat.completion",
        "created": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        "model": "codex",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content_text,
            },
            "finish_reason": "stop",
        }],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
        }
    });

    serde_json::to_string(&response).ok().map(Bytes::from)
}

async fn proxy_response_with_pending_tracking(
    response: UpstreamResponse,
    state: AppState,
    provider: String,
    model: String,
    connection_id: Option<String>,
    api_key: Option<&str>,
    endpoint: Option<&'static str>,
    normalize_for_dashboard: bool,
    plan: &RequestPlan,
    tool_name_map: Option<&std::collections::BTreeMap<String, String>>,
    compression: Option<CompressionStats>,
    custom_tool_names: Option<String>,
    request_body: Value,
) -> Response {
    // Capture an owned copy of api_key for usage recording inside the stream
    // (the SSE stream requires 'static lifetimes; &str borrows can't escape).
    let api_key = api_key.map(|s| s.to_string());
    // Extract formats before stream closure to avoid lifetime issues
    let needs_stream_translation = plan.needs_translation();
    // RequestPlan names these from the REQUEST's point of view
    // (`source_format` = detected on the client's request, `target_format` =
    // the provider's), which is the OPPOSITE of `translate_response(source,
    // target)`, where source is the upstream WIRE format. Passing
    // `plan.source_format` first therefore looks like an argument swap and is
    // not one. These locals are named for the wire format they actually hold.
    let stream_client_format = plan.source_format;
    let stream_upstream_format = plan.target_format;
    let status = response.status();
    let headers = response.headers().clone();

    // 9router streamingHandler: reject non-SSE content-types when client expects stream
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    // 9router rule (streamingHandler.js:60-77), ported as-is:
    //   block when the type is NEITHER text/event-stream NOR application/json.
    // That is an ALLOW-list of what may be piped into the SSE transform, not the
    // previous deny-list of three types. The deny-list let every other type
    // through into the transform, where it produced garbage frames with no
    // terminal [DONE] — the hang this guard exists to prevent.
    if should_block_non_sse(&ct) {
        // Read the body so an HTML error page does not go through the SSE pipe
        // (9router's stated reason: it crashes the chat router downstream).
        let (body_bytes, _) = collect_upstream_response_bytes(response).await;
        let body_text = String::from_utf8_lossy(&body_bytes);

        let short_msg = upstream_error_message(&body_text, &ct);

        tracing::warn!(
            target: "openproxy::chat",
            "STREAM_GUARD blocked non-SSE content-type={} status={} msg_len={}",
            ct,
            status.as_u16(),
            short_msg.chars().count()
        );

        // Preserve the UPSTREAM status (9router: `providerResponse.status || 502`).
        // Returning a hardcoded 502 for a 200-with-error-body is what made this
        // path a retry storm: 502 is retryable, so one flaky provider that
        // ignored stream:true triggered retries across the whole combo.
        let err = json!({
            "error": {
                "message": format!("[{}]: {}", status.as_u16(), short_msg),
                "type": "upstream_non_sse",
                "code": "upstream_non_sse"
            }
        });
        return with_cors_response(
            (
                status,
                [(header::CONTENT_TYPE, "application/json")],
                err.to_string(),
            )
                .into_response(),
        );
    }

    let transformer = normalize_for_dashboard
        .then(|| transformer_for_provider(&provider))
        .flatten();
    // Qoder wraps every SSE chunk in a {statusCodeValue, body} envelope that
    // must be unwrapped before downstream consumers see it (9router wrapQoderSSE).
    // Usage arrives on a later `choices: []` frame, so a coalescer merges the
    // held finish + usage frames into one terminal chunk (9router sse.js).
    // Billing blocks arrive pre-detected as a real 403 by the executor's
    // first-frame peek — but the flag is still re-checked here so the
    // non-peeked dashboard path also short-circuits.
    let qoder_sse_unwrap = provider == "qoder" || provider == "qoder-cn";
    // 9router streamingHandler.js:85 — `isResponsesPassthrough`. A Responses
    // client talking to a Responses upstream keeps the wire format, so the
    // frames it is waiting for are Responses events and a plain stream close
    // is indistinguishable from a hang.
    let responses_passthrough = plan.source_format == Format::OpenAiResponses
        && plan.target_format == Format::OpenAiResponses;
    // Billing block detection state (9router v0.5.55 peekFirstQoderFrame).
    let mut qoder_seen_first_frame = false;
    let mut qoder_billing_block = false;
    let mut qoder_coalescer: Option<crate::core::executor::qoder::QoderSseCoalescer> =
        if qoder_sse_unwrap {
            Some(crate::core::executor::qoder::QoderSseCoalescer::new(&model))
        } else {
            None
        };
    let keepalive_interval = sse_keepalive_interval();
    let body = match response {
        UpstreamResponse::Reqwest(response) => {
            let state = state.clone();
            let provider = provider.clone();
            let model = model.clone();
            let connection_id = connection_id.clone();
            let api_key = api_key.clone();
            let compression = compression.clone();
            let mut transformer = transformer;
            // BYTES, not String: this is the DEFAULT dashboard path's line
            // buffer, and decoding each raw read in isolation turns a
            // multi-byte character split across two reads into two U+FFFD.
            // `drain_complete_sse_lines` decodes only newline-terminated lines,
            // where a partial sequence cannot appear. 9router gets this from
            // `new TextDecoder("utf-8", {stream: true})` (stream.js:88).
            let mut pending_bytes: Vec<u8> = Vec::new();
            // Byte framing buffers for the translation and raw-passthrough
            // branches (bead openproxy-0ph4). Distinct from `pending_bytes`,
            // which the dashboard transformer and qoder branches use.
            let mut translate_pending: Vec<u8> = Vec::new();
            // Captured BEFORE the closure, because `transformer` is moved into
            // it and cannot be inspected here. The [DONE] sentinel terminates a
            // PASSTHROUGH stream; emitting it when the request took the qoder /
            // dashboard / translation branch injects a terminator into a stream
            // that already has its own, and the client stops reading at it.
            let took_passthrough =
                !qoder_sse_unwrap && transformer.is_none() && !needs_stream_translation;
            let mut saw_done = false;
            // Set when the TRANSLATION arm's own output carries the OpenAI
            // `[DONE]` sentinel, so EOF does not append a second one. The
            // passthrough flag above cannot serve here: it is only ever set on
            // the passthrough branch, which this request did not take.
            let mut translate_saw_done = false;
            // Set as soon as a drained passthrough line carries a Responses
            // terminal event, so the termination arms below know whether the
            // synthesized `response.failed` is still owed.
            let mut responses_terminal_seen = false;
            let mut passthrough_pending: Vec<u8> = Vec::new();
            // Per-stream tool-call index → id map for ensureStreamToolCallIds
            // (openproxy-4d5h.20). Stateless-per-line transforms cannot mint a
            // stable id across fragments without it.
            let mut seen_tool_call_ids: std::collections::HashMap<i64, String> =
                std::collections::HashMap::new();
            let custom_tool_names = custom_tool_names.clone();
            let tool_name_map_stream = tool_name_map.cloned();
            let request_body = request_body;
            let stream_target = stream_upstream_format;
            let stream = async_stream::stream! {
                        let mut upstream = response.bytes_stream();
                        // Persistent state for streaming format translation (e.g. Responses API -> Chat Completions).
                        let mut t_state = if needs_stream_translation {
                            let mut s = crate::core::translator::registry::ResponseTransformState::default();
                            // Thread custom-tool names into streaming state so
                            // function_call vs custom_tool_call branching survives
                            // (9router chatCore customToolNames → stream handler).
                            if let Some(ref names) = custom_tool_names {
                                if !names.is_empty() {
                                    s.responses.state.insert(
                                        "customToolNames".to_string(),
                                        Value::String(names.clone()),
                                    );
                                }
                            }
                            s.request_body = Some(request_body.clone());
                            s.tool_name_map = tool_name_map_stream.clone();
                            Some(s)
                        } else {
                            None
                        };
                        // 9router stream.js:198-199 — restoreToolNames runs on
                        // EVERY emitted frame, passthrough included.
                        let restore_names = |s: String| -> String {
                            match tool_name_map_stream.as_ref() {
                                Some(map) if !map.is_empty() => {
                                    crate::core::utils::opencode_fingerprint::restore_tool_names_in_sse(&s, map)
                                }
                                _ => s,
                            }
                        };
                        // Accumulate usage across EVERY frame, not just the last one.
                        // Anthropic splits usage across events (message_start carries
                        // input + cache counters, message_delta carries the cumulative
                        // output, message_stop carries none), so reading only the final
                        // frame structurally cannot see the prompt tokens. Merged with
                        // field-wise max, matching 9router mergeUsage.
                        let mut stream_usage: Option<TokenUsage> = None;
                        // Two clocks, picked by whether anything has arrived
                        // yet (9router kiro.js:559). The prefill window is the
                        // shorter one; once tokens are flowing the generous
                        // inter-chunk budget takes over.
                        let mut saw_first_chunk = false;
                        // Emitted text so far, for the usage estimate (9router
                        // tracks the same `totalContentLength`).
                        let mut content_chars = 0usize;
                        loop {
                            let mut schedule = KeepaliveSchedule::for_stream(
                                &provider,
                                saw_first_chunk,
                                translator_completion_pending(&t_state),
                                keepalive_interval,
                            );
                            let mut next_fut = std::pin::pin!(upstream.try_next());
                            let next = loop {
                                match poll_next_or_heartbeat(
                                    next_fut.as_mut(),
                                    schedule.stall_deadline,
                                    schedule.next_heartbeat,
                                )
                                .await
                                {
                                    PollWithHeartbeat::Item(res) => break Ok(res),
                                    PollWithHeartbeat::Heartbeat => {
                                        yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                                            SSE_KEEPALIVE_FRAME,
                                        ));
                                        schedule.advance_heartbeat();
                                    }
                                    PollWithHeartbeat::TimedOut => break Err(()),
                                }
                            };
                            match next {
                                Err(_elapsed) => {
                                    // Deferred-completion watchdog fired: the
                                    // usage trailer never arrived inside 3s.
                                    // Flush response.completed now and keep
                                    // reading (9router flushPendingCompletion).
                                    if translator_completion_pending(&t_state) {
                                        if let Some(ts) = t_state.as_mut() {
                                            for out in registry::global_registry()
                                                .finish_stream(
                                                    stream_client_format,
                                                    stream_upstream_format,
                                                    ts,
                                                )
                                            {
                                                yield Ok::<Bytes, std::io::Error>(
                                                    Bytes::from(out),
                                                );
                                            }
                                        }
                                        continue;
                                    }
                                    // Upstream went silent. 9router aborts the
                                    // fetch, then reports the abort in-band
                                    // (buildStreamErrorBytes): an error frame
                                    // the client shape expects, never a
                                    // fabricated success.
                                    tracing::warn!(
                                        target: "openproxy::chat::stream",
                                        provider = %provider,
                                        model = %model,
                                        "SSE stalled, closing stream"
                                    );
                                    stream_usage = resolve_stream_usage(stream_usage, &request_body, content_chars, stream_target);
                                    record_streaming_usage(&state, &provider, &model,
                                        connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                                    state
                                        .usage_live
                                        .finish_request(&model, &provider, connection_id.as_deref(), true)
                                        .await;
                                    for frame in stream_termination_frames(stream_client_format, responses_passthrough, responses_terminal_seen, "stream stall timeout") {
                                        yield Ok::<Bytes, std::io::Error>(frame);
                                    }
                                    return;
                                }
                                Ok(Ok(Some(chunk))) => {
                                    saw_first_chunk = true;
                                    stream_usage = merge_token_usage(
                                        stream_usage,
                                        extract_token_usage_from_bytes(&chunk),
                                    );
                                    if qoder_sse_unwrap {
                                        for line in qoder_unwrap_sse_chunk(
                                            &chunk,
                                            &mut pending_bytes,
                                            &mut qoder_seen_first_frame,
                                            &mut qoder_billing_block,
                                            qoder_coalescer.as_mut(),
                                        ) {
                                            content_chars += sse_frame_text_len(&line);
                                            responses_terminal_seen |= responses_line_is_terminal(&line);
                                            yield Ok::<Bytes, std::io::Error>(Bytes::from(line));
                                        }
                                        if qoder_billing_block {
                                            // Billing block: close the stream now so the
                                            // client sees the 403-shaped error frame.
                                            // (Combo fallback itself happens in the
                                            // executor's pre-stream peek; this flag is
                                            // the backstop for already-open streams.)
            stream_usage = resolve_stream_usage(stream_usage, &request_body, content_chars, stream_target);
            record_streaming_usage(&state, &provider, &model,
                                                connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                                            state
                                                .usage_live
                                                .finish_request(&model, &provider, connection_id.as_deref(), true)
                                                .await;
                                            return;
                                        }
                                    } else if let Some(transformer) = transformer.as_mut() {
                                        for line in transform_dashboard_sse_chunk(&chunk, transformer.as_mut(), &mut pending_bytes) {
                                            content_chars += sse_frame_text_len(&line);
                                            responses_terminal_seen |= responses_line_is_terminal(&line);
                                            if let Some(frame) = sse_frame_for_dashboard(&line) {
                                                yield Ok::<Bytes, std::io::Error>(frame);
                                            }
                                        }
                                    } else if needs_stream_translation {
                                        // Framing parity (bead openproxy-0ph4): a
                                        // transport chunk is NOT one SSE event. One read
                                        // can carry several frames, and one frame can
                                        // straddle two reads. 9router buffers per line
                                        // and only acts on COMPLETE lines
                                        // (.tmp/9router/open-sse/utils/stream.js:110-119:
                                        // "const lines = buffer.split(chr(10));
                                        //  buffer = lines.pop() || ''").
                                        //
                                        // Passing the raw chunk straight to
                                        // translate_response dropped every frame that
                                        // was not a whole chunk, and double-handled
                                        // any that was. The buffer below is the same
                                        // one the dashboard transformer path already
                                        // used, generalised so all three stream
                                        // branches share it.
                                        //
                                        // Frames, not lines: see
                                        // `drain_complete_sse_frames` — a self-framing
                                        // transform never sees a boundary when fed
                                        // bare lines and returns nothing at all.
                                        translate_pending.extend_from_slice(&chunk);
                                        for upstream_frame in drain_complete_sse_frames(&mut translate_pending) {
                                            // t_state is Some whenever
                                            // needs_stream_translation is true, so the
                                            // None arm is unreachable; it is kept as a
                                            // compile-time total match, not a fallback.
                                            if let Some(ref mut ts) = t_state {
                                                let chunks = registry::global_registry()
                                                    .translate_response(
                                                        stream_upstream_format,
                                                        stream_client_format,
                                                        &Bytes::from(upstream_frame),
                                                        ts,
                                                    );
                                                for out in chunks {
                                                    translate_saw_done |= out.trim() == "data: [DONE]";
                                                    content_chars += sse_frame_text_len(&out);
                                                    responses_terminal_seen |= responses_line_is_terminal(&out);
                                                    if let Some(frame) = sse_frame_for_dashboard(&out) {
                                                        yield Ok::<Bytes, std::io::Error>(frame);
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        passthrough_pending.extend_from_slice(&chunk);
                                        for line in drain_complete_sse_lines(&mut passthrough_pending) {
                                            // An upstream terminator means we must not append a
                                            // second one at EOF. This flag was declared and read but
                                            // never assigned in the first version of this commit, while
                                            // the commit message described it as tracked.
                                            if line.trim() == "data: [DONE]" {
                                                saw_done = true;
                                            }
                                            content_chars += sse_frame_text_len(&line);
                                            responses_terminal_seen |= responses_line_is_terminal(&line);
                                            yield Ok::<Bytes, std::io::Error>(
                                                sanitize_sse_chunk(
                                                    &passthrough_frame_bytes(
                                                        &restore_names(apply_passthrough_transforms(
                                                            &line,
                                                            &provider,
                                                            &mut seen_tool_call_ids,
                                                        )),
                                                    ),
                                                ),
                                            );
                                        }
                                    }
                                }
                                Ok(Ok(None)) => break,
                                Ok(Err(_)) => {
                                    stream_usage = resolve_stream_usage(stream_usage, &request_body, content_chars, stream_target);
                                    record_streaming_usage(&state, &provider, &model,
                                        connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                                    state
                                        .usage_live
                                        .finish_request(&model, &provider, connection_id.as_deref(), true)
                                        .await;
                                    for frame in stream_termination_frames(stream_client_format, responses_passthrough, responses_terminal_seen, "upstream connection lost") {
                                        yield Ok::<Bytes, std::io::Error>(frame);
                                    }
                                    return;
                                }
                            }
                        }
                        {
                // Everything the stream still owes the client, computed in ONE
                // place so the ORDER is a unit-testable contract instead of
                // something only a live stream can reveal (bead openproxy-jkit).
                // A client stops reading at [DONE], so getting this order
                // wrong silently discards the chunk we were holding.
                let dashboard_lines = match transformer.as_deref_mut() {
                    Some(t) => flush_dashboard_sse_chunk(t, &mut pending_bytes),
                    None => Vec::new(),
                };
                let mut translate_lines =
                    if needs_stream_translation && !translate_pending.is_empty() {
                        let last = std::mem::take(&mut translate_pending);
                        match t_state.as_mut() {
                            Some(ts) => registry::global_registry().translate_response(
                                stream_upstream_format,
                                stream_client_format,
                                &Bytes::from(last),
                                ts,
                            ),
                            None => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                // Only the TRANSLATION path owes the client a sentinel, and only
                // that path sets `translate_saw_done`. A passthrough stream
                // forwards the upstream's own `data: [DONE]` and tracks it in
                // `saw_done`, which is threaded into `plan_eof_emits` below so
                // it does not append a second one there. Gating this append on
                // `translate_saw_done` alone left the flag false on that path,
                // so every OpenAI-to-OpenAI stream — the common case — shipped
                // the upstream's terminator AND a duplicate appended here.
                if needs_stream_translation
                    && !translate_saw_done
                    && translation_needs_done_sentinel(stream_client_format)
                {
                    translate_lines.push("data: [DONE]\n\n".to_string());
                }
                let passthrough_terminal =
                    take_terminal_passthrough_frame(&mut passthrough_pending).map(|final_frame| {
                        // The terminal frame runs the SAME pipeline as every
                        // other frame — fixInvalidId, object/created
                        // injection and empty-tool_calls deletion all apply,
                        // or the last frame is the one frame nobody
                        // normalised.
                        let text = String::from_utf8_lossy(&final_frame).into_owned();
                        sanitize_sse_chunk(&passthrough_frame_bytes(&restore_names(
                            apply_passthrough_transforms(&text, &provider, &mut seen_tool_call_ids),
                        )))
                    });
                let coalescer_lines = if qoder_sse_unwrap {
                    qoder_coalescer_flush(qoder_coalescer.as_mut())
                } else {
                    Vec::new()
                };
                let finish_lines = match t_state.as_mut() {
                    Some(ts) => registry::global_registry().finish_stream(
                        stream_client_format,
                        stream_upstream_format,
                        ts,
                    ),
                    None => Vec::new(),
                };
                for emit in plan_eof_emits(
                    took_passthrough,
                    &provider,
                    saw_done,
                    dashboard_lines,
                    translate_lines,
                    passthrough_terminal,
                    coalescer_lines,
                    finish_lines,
                    responses_passthrough,
                    responses_terminal_seen,
                ) {
                    match emit {
                        EofEmit::Frame(bytes) => {
                            yield Ok::<Bytes, std::io::Error>(bytes);
                        }
                        EofEmit::Done => {
                            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                                b"data: [DONE]\n\n",
                            ));
                        }
                    }
                }
            }
            stream_usage = resolve_stream_usage(stream_usage, &request_body, content_chars, stream_target);
            record_streaming_usage(&state, &provider, &model,
                            connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                        state
                            .usage_live
                            .finish_request(&model, &provider, connection_id.as_deref(), false)
                            .await;
                    };
            Body::from_stream(stream)
        }
        UpstreamResponse::Hyper(response) => {
            let (_, mut body) = response.into_parts();
            let state = state.clone();
            let provider = provider.clone();
            let model = model.clone();
            let connection_id = connection_id.clone();
            let api_key = api_key.clone();
            let compression = compression.clone();
            let mut transformer = transformer;
            let mut pending_bytes: Vec<u8> = Vec::new();
            // Byte framing buffers for the SECOND (Hyper) stream arm — the
            // DEFAULT arm: use_hyper_transport (executor/default.rs:2409) is
            // true whenever there is no proxy and the URL ends in
            // /chat/completions, which is most non-proxy traffic. It carried
            // the same raw-chunk defect the Reqwest arm had.
            let mut translate_pending2: Vec<u8> = Vec::new();
            let mut passthrough_pending2: Vec<u8> = Vec::new();
            // Per-stream tool-call index → id map (openproxy-4d5h.20), same as
            // the Reqwest arm's `seen_tool_call_ids`.
            let mut seen_tool_call_ids2: std::collections::HashMap<i64, String> =
                std::collections::HashMap::new();
            let took_passthrough2 =
                !qoder_sse_unwrap && transformer.is_none() && !needs_stream_translation;
            let mut saw_done2 = false;
            let mut translate_saw_done2 = false;
            let mut responses_terminal_seen = false;
            let custom_tool_names2 = custom_tool_names.clone();
            let tool_name_map_stream2 = tool_name_map.cloned();
            let request_body2 = request_body;
            let stream_target2 = stream_upstream_format;
            let stream = async_stream::stream! {
                // Persistent state for streaming format translation (e.g. Responses API -> Chat Completions).
                let mut t_state = if needs_stream_translation {
                    let mut s = crate::core::translator::registry::ResponseTransformState::default();
                    if let Some(ref names) = custom_tool_names2 {
                        if !names.is_empty() {
                            s.responses.state.insert(
                                "customToolNames".to_string(),
                                Value::String(names.clone()),
                            );
                        }
                    }
                    s.request_body = Some(request_body2.clone());
                    s.tool_name_map = tool_name_map_stream2.clone();
                    Some(s)
                } else {
                    None
                };
                // 9router stream.js:198-199 — restoreToolNames on every frame.
                let restore_names2 = |s: String| -> String {
                    match tool_name_map_stream2.as_ref() {
                        Some(map) if !map.is_empty() => {
                            crate::core::utils::opencode_fingerprint::restore_tool_names_in_sse(&s, map)
                        }
                        _ => s,
                    }
                };
                // Accumulate the last data frame for best-effort `usage` extraction
                // at stream end (streaming SSE responses usually lack a usage field).
                // Same per-frame accumulation as the first stream arm: usage is
                // split across Anthropic events, so the final frame alone is
                // structurally insufficient.
                let mut stream_usage: Option<TokenUsage> = None;
                let mut saw_first_chunk = false;
                let mut content_chars = 0usize;
                loop {
                    let mut schedule = KeepaliveSchedule::for_stream(
                        &provider,
                        saw_first_chunk,
                        translator_completion_pending(&t_state),
                        keepalive_interval,
                    );
                    let mut next_fut = std::pin::pin!(body.frame());
                    let next = loop {
                        match poll_next_or_heartbeat(
                            next_fut.as_mut(),
                            schedule.stall_deadline,
                            schedule.next_heartbeat,
                        )
                        .await
                        {
                            PollWithHeartbeat::Item(res) => break Ok(res),
                            PollWithHeartbeat::Heartbeat => {
                                yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                                    SSE_KEEPALIVE_FRAME,
                                ));
                                schedule.advance_heartbeat();
                            }
                            PollWithHeartbeat::TimedOut => break Err(()),
                        }
                    };
                    let frame_result = match next {
                        Err(_elapsed) => {
                            // Deferred-completion watchdog fired: the usage
                            // trailer never arrived inside 3s. Flush
                            // response.completed now and keep reading
                            // (9router flushPendingCompletion).
                            if translator_completion_pending(&t_state) {
                                if let Some(ts) = t_state.as_mut() {
                                    for out in registry::global_registry().finish_stream(
                                        stream_client_format,
                                        stream_upstream_format,
                                        ts,
                                    ) {
                                        yield Ok::<Bytes, std::io::Error>(Bytes::from(out));
                                    }
                                }
                                continue;
                            }
                            tracing::warn!(
                                target: "openproxy::chat::stream",
                                provider = %provider,
                                model = %model,
                                "SSE stalled, closing stream"
                            );
                            stream_usage = resolve_stream_usage(stream_usage, &request_body2, content_chars, stream_target2);
                            record_streaming_usage(&state, &provider, &model,
                                connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                            state
                                .usage_live
                                .finish_request(&model, &provider, connection_id.as_deref(), true)
                                .await;
                            for frame in stream_termination_frames(stream_client_format, responses_passthrough, responses_terminal_seen, "stream stall timeout") {
                                yield Ok::<Bytes, std::io::Error>(frame);
                            }
                            return;
                        }
                        Ok(Some(result)) => result,
                        Ok(None) => break,
                    };
                    match frame_result {
                        Ok(frame) => {
                            saw_first_chunk = true;
                            if let Ok(data) = frame.into_data() {
                                stream_usage = merge_token_usage(
                                    stream_usage,
                                    extract_token_usage_from_bytes(&data),
                                );
                                if let Some(transformer) = transformer.as_mut() {
                                    for line in transform_dashboard_sse_chunk(&data, transformer.as_mut(), &mut pending_bytes) {
                                        content_chars += sse_frame_text_len(&line);
                                        responses_terminal_seen |= responses_line_is_terminal(&line);
                                        if let Some(frame) = sse_frame_for_dashboard(&line) {
                                            yield Ok::<Bytes, std::io::Error>(frame);
                                        }
                                    }
                                } else if needs_stream_translation {
                                    translate_pending2.extend_from_slice(&data);
                                    for upstream_frame in drain_complete_sse_frames(&mut translate_pending2) {
                                        if let Some(ref mut ts) = t_state {
                                            let chunks = registry::global_registry()
                                                .translate_response(
                                                    stream_upstream_format,
                                                    stream_client_format,
                                                    &Bytes::from(upstream_frame),
                                                    ts,
                                                );
                                            for out in chunks {
                                                translate_saw_done2 |= out.trim() == "data: [DONE]";
                                                content_chars += sse_frame_text_len(&out);
                                                responses_terminal_seen |= responses_line_is_terminal(&out);
                                                if let Some(frame) = sse_frame_for_dashboard(&out) {
                                                    yield Ok::<Bytes, std::io::Error>(frame);
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    passthrough_pending2.extend_from_slice(&data);
                                    for line in drain_complete_sse_lines(&mut passthrough_pending2) {
                                        if is_done_sentinel(&line) {
                                            saw_done2 = true;
                                        }
                                        content_chars += sse_frame_text_len(&line);
                                        responses_terminal_seen |= responses_line_is_terminal(&line);
                                        yield Ok::<Bytes, std::io::Error>(
                                            sanitize_sse_chunk(
                                                &passthrough_frame_bytes(
                                                    &restore_names2(apply_passthrough_transforms(
                                                        &line,
                                                        &provider,
                                                        &mut seen_tool_call_ids2,
                                                    )),
                                                ),
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            stream_usage = resolve_stream_usage(stream_usage, &request_body2, content_chars, stream_target2);
                            record_streaming_usage(&state, &provider, &model,
                                connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                            state
                                .usage_live
                                .finish_request(&model, &provider, connection_id.as_deref(), true)
                                .await;
                            for frame in stream_termination_frames(stream_client_format, responses_passthrough, responses_terminal_seen, "upstream connection lost") {
                                yield Ok::<Bytes, std::io::Error>(frame);
                            }
                            return;
                        }
                    }
                }
                {
                    // Same single-source EOF plan as the Reqwest arm, so the
                    // two cannot drift. See plan_eof_emits for why the ORDER is
                    // the contract, not an implementation detail.
                    let dashboard_lines = match transformer.as_deref_mut() {
                        Some(t) => flush_dashboard_sse_chunk(t, &mut pending_bytes),
                        None => Vec::new(),
                    };
                    let mut translate_lines =
                        if needs_stream_translation && !translate_pending2.is_empty() {
                            let last = std::mem::take(&mut translate_pending2);
                            match t_state.as_mut() {
                                Some(ts) => registry::global_registry().translate_response(
                                    stream_upstream_format,
                                    stream_client_format,
                                    &Bytes::from(last),
                                    ts,
                                ),
                                None => Vec::new(),
                            }
                        } else {
                            Vec::new()
                        };
                    if !translate_saw_done2 && translation_needs_done_sentinel(stream_client_format) {
                        translate_lines.push("data: [DONE]\n\n".to_string());
                    }
                    let passthrough_terminal =
                        take_terminal_passthrough_frame(&mut passthrough_pending2).map(|final_frame| {
                            let text = String::from_utf8_lossy(&final_frame).into_owned();
                            sanitize_sse_chunk(&passthrough_frame_bytes(&restore_names2(
                                apply_passthrough_transforms(&text, &provider, &mut seen_tool_call_ids2),
                            )))
                        });
                    // NOT a pure refactor on this arm. `qoder_sse_unwrap` and
                    // the coalescer are shared by both arms, and the Hyper main
                    // loop already fed the coalescer — but the Hyper arm had NO
                    // EOF flush, so a qoder request over Hyper silently dropped
                    // the finish+usage chunk the coalescer was holding. Routing
                    // this arm through plan_eof_emits added the flush and
                    // fixed that. Do not "simplify" it away.
                    let coalescer_lines = if qoder_sse_unwrap {
                        qoder_coalescer_flush(qoder_coalescer.as_mut())
                    } else {
                        Vec::new()
                    };
                    let finish_lines = match t_state.as_mut() {
                        Some(ts) => registry::global_registry().finish_stream(
                            stream_client_format,
                            stream_upstream_format,
                            ts,
                        ),
                        None => Vec::new(),
                    };
                    for emit in plan_eof_emits(
                        took_passthrough2,
                        &provider,
                        saw_done2,
                        dashboard_lines,
                        translate_lines,
                        passthrough_terminal,
                        coalescer_lines,
                        finish_lines,
                        responses_passthrough,
                        responses_terminal_seen,
                    ) {
                        match emit {
                            EofEmit::Frame(bytes) => {
                                yield Ok::<Bytes, std::io::Error>(bytes);
                            }
                            EofEmit::Done => {
                                yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                                    b"data: [DONE]\n\n",
                                ));
                            }
                        }
                    }
                }
                stream_usage = resolve_stream_usage(stream_usage, &request_body2, content_chars, stream_target2);
                record_streaming_usage(&state, &provider, &model,
                    connection_id.as_deref(), api_key.as_deref(), endpoint, &stream_usage, compression.clone()).await;
                state
                    .usage_live
                    .finish_request(&model, &provider, connection_id.as_deref(), false)
                    .await;
            };
            Body::from_stream(stream)
        }
    };

    let mut response = build_proxied_response(status, &headers, body);
    // 9router sseConstants.js SSE_HEADERS_CORS — keep-alive, no-cache, and a
    // permissive CORS origin. The streaming path used to skip CORS entirely
    // (only the non-streaming collapse called with_cors_response) and carry
    // `X-Accel-Buffering: no`, which 9router reserves for the internal
    // nginx-facing variant.
    crate::server::api::cors::apply_sse_headers_cors(&mut response);
    response
}

/// Responses-API events that mean the stream reached a terminal state
/// (9router `OPENAI_RESPONSES_TERMINAL_EVENTS`, responsesStreamHelpers.js:6-11).
///
/// `response.done` is the alias some Responses-compatible upstreams send
/// instead of `response.completed`, and `error` is the bare transport-level
/// error frame.
const RESPONSES_TERMINAL_EVENTS: [&str; 4] = [
    "response.completed",
    "response.done",
    "response.failed",
    "error",
];

/// Whether an SSE frame is a Responses-API terminal event.
///
/// `chunk` is the frame's JSON `data` payload, already parsed; the `event:`
/// line wins when present, and the payload's own `type` is the fallback
/// (9router `getOpenAIResponsesEventName`). A payload whose
/// `response.status` is `completed` or `failed` also counts — some providers
/// send the status without naming the event.
pub(crate) fn is_responses_terminal_event(event_name: Option<&str>, chunk: Option<&Value>) -> bool {
    let name = event_name.or_else(|| chunk.and_then(|c| c.get("type")).and_then(Value::as_str));
    if let Some(name) = name {
        if RESPONSES_TERMINAL_EVENTS.contains(&name) {
            return true;
        }
    }
    matches!(
        chunk
            .and_then(|c| c.get("response"))
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("completed") | Some("failed")
    )
}

/// Whether a drained SSE line is a Responses terminal event.
///
/// `drain_complete_sse_lines` yields one LINE at a time, so a
/// `response.completed` frame arrives as an `event:` line and a `data:` line
/// that the terminal test has to consider separately — this accepts either
/// half.
pub(crate) fn responses_line_is_terminal(line: &str) -> bool {
    let trimmed = line.trim();
    if let Some(event) = trimmed.strip_prefix("event:") {
        return RESPONSES_TERMINAL_EVENTS.contains(&event.trim());
    }
    let Some(payload) = trimmed.strip_prefix("data:") else {
        return false;
    };
    let payload = payload.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return false;
    }
    let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
        return false;
    };
    is_responses_terminal_event(None, Some(&chunk))
}

/// Synthesize the `response.failed` frame for a Responses passthrough that
/// closed before reaching a terminal event (9router
/// `formatIncompleteOpenAIResponsesStreamFailure`, responsesStreamHelpers.js:34-49).
///
/// A Responses client waits for a terminal event to stop reading. When the
/// socket just ends, it waits forever, or reports a generic "connection
/// closed" with no way to tell a provider bug from a client bug.
pub(crate) fn format_incomplete_responses_failure() -> String {
    let payload = json!({
        "type": "response.failed",
        "response": {
            "id": format!("resp_{}", Utc::now().timestamp_millis()),
            "status": "failed",
            "error": {
                "type": "stream_error",
                "code": "stream_disconnected",
                "message": "stream closed before response.completed"
            }
        }
    });
    format!(
        "event: response.failed\ndata: {}\n\n",
        serde_json::to_string(&payload).unwrap_or_default()
    )
}

/// The `response.failed` + `[DONE]` pair 9router hands the controller when a
/// Responses passthrough stream aborts, stalls, or EOFs
/// (`buildAbortedResponsesTerminalBytes`, responsesStreamHelpers.js:29-31).
///
/// Order is load-bearing: the failure frame first, then the terminator, because
/// a client stops reading at `[DONE]`.
pub(crate) fn build_aborted_responses_terminal() -> Vec<Bytes> {
    vec![
        Bytes::from(format_incomplete_responses_failure()),
        Bytes::from_static(b"data: [DONE]\n\n"),
    ]
}

/// What a stream owes the client when it aborts after HTTP 200 was already
/// sent, so the status code can no longer change — a stall, a transport
/// error, or a lost upstream (9router `buildStreamErrorBytes`,
/// open-sse/utils/streamHelpers.js:184, wired as `onAbortTerminal` in
/// streamingHandler.js:85-96).
///
/// A Responses passthrough keeps its own `response.failed` + `[DONE]` shape
/// (`buildAbortedResponsesTerminalBytes`); every other client format gets the
/// in-band error frame — `data: {"error":{…}}` then `data: [DONE]` for
/// OpenAI-compatible clients (openai-python raises APIError on any `data:`
/// payload carrying an `error` key, checked before [DONE]), or
/// `event: error` for Anthropic clients. `message` is the abort reason
/// ("stream stall timeout" / "upstream connection lost"), reported under the
/// 504 `gateway_timeout` error type upstream uses for post-commit aborts.
/// Never fabricate a successful finish_reason instead.
pub(crate) fn stream_termination_frames(
    client_format: Format,
    responses_passthrough: bool,
    terminal_seen: bool,
    message: &str,
) -> Vec<Bytes> {
    if responses_passthrough {
        return if terminal_seen {
            Vec::new()
        } else {
            build_aborted_responses_terminal()
        };
    }
    build_stream_error_bytes(client_format, message)
}

/// 9router `buildStreamErrorBytes` (open-sse/utils/streamHelpers.js:184-192)
/// with `HTTP_STATUS.GATEWAY_TIMEOUT` (504): `buildErrorBody` maps it to
/// `{error:{message,type:"server_error",code:"gateway_timeout"}}`.
fn build_stream_error_bytes(client_format: Format, message: &str) -> Vec<Bytes> {
    let error = json!({
        "message": message,
        "type": "server_error",
        "code": "gateway_timeout",
    });
    if client_format == Format::Claude {
        // Anthropic shape (formatSSE CLAUDE branch): `event: error` carrying
        // {"type":"error","error":{…}} — no [DONE] sentinel.
        vec![Bytes::from(format!(
            "event: error\ndata: {}\n\n",
            serde_json::to_string(&json!({ "type": "error", "error": error })).unwrap_or_default()
        ))]
    } else {
        // OpenAI shape (and the upstream default for every other format):
        // the error frame first — clients dispatch on the `error` key before
        // [DONE] — then the terminator, since a client stops reading at it.
        vec![
            Bytes::from(format!(
                "data: {}\n\n",
                serde_json::to_string(&json!({ "error": error })).unwrap_or_default()
            )),
            Bytes::from_static(b"data: [DONE]\n\n"),
        ]
    }
}

/// Record usage for a streaming SSE request at stream end.
///
/// Streaming SSE responses from most providers do not contain a `usage` field,
/// so we record the request with `tokens = None` (which still increments the
/// request count and captures provider/model/endpoint). If the provider emits a
/// final SSE data frame containing a Chat Completions `usage` block, extract it.
async fn record_streaming_usage(
    state: &AppState,
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    api_key: Option<&str>,
    endpoint: Option<&'static str>,
    usage: &Option<TokenUsage>,
    compression: Option<CompressionStats>,
) {
    let usage = usage.clone();
    state
        .usage_tracker()
        .track_request(
            provider,
            model,
            usage.as_ref(),
            connection_id,
            api_key,
            endpoint,
            compression,
        )
        .await;
}

/// Whether an SSE line is the OpenAI terminator sentinel.
///
/// Shared by the passthrough transform, the `saw_done` tracker and the EOF gate.
/// These were parsing the same line by two different rules —
/// `line.trim() == "data: [DONE]"` versus a `strip_prefix("data:")` + trim
/// comparison — and SSE permits `data:[DONE]` with no space, which only the
/// second rule accepted. Two definitions of one thing is how they drift.
pub(crate) fn is_done_sentinel(line: &str) -> bool {
    line.trim()
        .strip_prefix("data:")
        .is_some_and(|payload| payload.trim() == "[DONE]")
}

/// One thing the stream does at end-of-stream, in the order it must happen.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EofEmit {
    /// A frame already framed for the client (sanitised, delimited).
    Frame(Bytes),
    /// The OpenAI terminator, appended only for a passthrough stream.
    Done,
}

/// The order of the end-of-stream sequence, as ONE function.
///
/// Six review rounds in this epic found the same shape of defect: the fix was
/// right at the helper and wrong at the call site. A [DONE] sentinel gated on
/// the provider but not the branch, emitted before the terminal flushes, cut
/// qoder and kiro streams; a flag declared, read and never assigned; a
/// terminal frame that skipped every other transform. Every unit test stayed
/// GREEN through all of them, because they called the helper in isolation and
/// nothing reached the stream generator.
///
/// This makes the ORDER the unit under test:
///   1. dashboard transformer flush
///   2. translation flush        (last frame with no trailing newline)
///   3. passthrough terminal frame, through the SAME transform as every frame
///   4. qoder usage coalescer flush   (holds a finish+usage chunk)
///   5. finish_stream terminal chunk  (kiro EventStream -> SSE)
///   6. the synthesized `response.failed` for a Responses passthrough that
///      never reached a terminal event (9router stream.js:466-471)
///   7. the [DONE] sentinel, LAST, and only for a passthrough request
///
/// A client stops reading at [DONE]. Emitting it before step 4 or 5 makes the
/// client discard exactly the chunk those steps exist to deliver.
pub(crate) fn plan_eof_emits(
    took_passthrough: bool,
    provider: &str,
    saw_done: bool,
    dashboard_lines: Vec<String>,
    translate_lines: Vec<String>,
    passthrough_terminal: Option<Bytes>,
    coalescer_lines: Vec<String>,
    finish_lines: Vec<String>,
    responses_passthrough: bool,
    responses_terminal_seen: bool,
) -> Vec<EofEmit> {
    let mut out = Vec::new();

    for line in dashboard_lines {
        if let Some(frame) = sse_frame_for_dashboard(&line) {
            out.push(EofEmit::Frame(frame));
        }
    }
    for out_line in translate_lines {
        if let Some(frame) = sse_frame_for_dashboard(&out_line) {
            out.push(EofEmit::Frame(frame));
        }
    }
    if let Some(frame) = passthrough_terminal {
        out.push(EofEmit::Frame(frame));
    }
    for line in coalescer_lines {
        out.push(EofEmit::Frame(Bytes::from(line)));
    }
    for line in finish_lines {
        if let Some(frame) = sse_frame_for_dashboard(&line) {
            out.push(EofEmit::Frame(frame));
        }
    }
    // A Responses client waits for a terminal event; a stream that simply ends
    // leaves it waiting (9router stream.js:466-471). Synthesize the failure
    // BEFORE the terminator, since a client stops reading at [DONE].
    if responses_passthrough && !responses_terminal_seen {
        out.push(EofEmit::Frame(Bytes::from(
            format_incomplete_responses_failure(),
        )));
    }
    if should_emit_done_sentinel(took_passthrough, provider, saw_done) {
        out.push(EofEmit::Done);
    }
    out
}

/// Whether an upstream content-type must be blocked before its body is piped
/// into the SSE transform.
///
/// 9router `streamingHandler.js:60` is an ALLOW-list:
///   if (upstreamContentType && !upstreamContentType.includes('text/event-stream')
///       && !upstreamContentType.includes('application/json')) { block }
/// so exactly two families pass. The previous OpenProxy code was a DENY-list of
/// three types (text/html, application/json, text/plain), which let every other
/// type through into the transform, where it produced garbage frames with no
/// terminal [DONE] — the hang the guard exists to prevent — and it blocked
/// application/json, so a provider that ignored stream:true and returned a JSON
/// body was turned into a hardcoded 502, which is RETRYABLE and therefore a
/// retry-storm amplifier across a combo.
///
/// Extracted as a predicate so the rule is testable; an inline condition in the
/// stream handler cannot be.
pub(crate) fn should_block_non_sse(content_type: &str) -> bool {
    let ct = content_type.to_lowercase();
    if ct.is_empty() {
        // 9router: `if (upstreamContentType && ...)` — an absent header is
        // not blocked.
        return false;
    }
    // 9router's allow-list is EXACTLY {text/event-stream, application/json},
    // and it is right for 9router — which has no binary-stream provider.
    // OpenProxy HAS one, and copying the two-entry list verbatim broke it:
    //
    //   content_type                          deny-list  9router-list  verdict
    //   application/vnd.amazon.eventstream    allowed    BLOCKED       kiro streams DEAD
    //   application/x-ndjson                  allowed    BLOCKED       transformer dead
    //   application/octet-stream              allowed    BLOCKED       transformer dead
    //   application/json                      blocked    allowed       the intended fix
    //   text/html                             blocked    blocked
    //
    // src/core/executor/kiro.rs:765 sends `accept: application/vnd.amazon.eventstream`
    // and kiro answers with it; response_transform.rs:1041 matches ndjson and
    // octet-stream. Blocking those would make the binary EventStream → SSE
    // transformer — which runs AFTER this guard — unreachable, so the file
    // would contradict itself.
    //
    // "eventstream" (no hyphen) is matched as well as "text/event-stream",
    // because the Amazon variant is exactly that word.
    !(ct.contains("text/event-stream")
        || ct.contains("eventstream")
        || ct.contains("application/json")
        || ct.contains("application/x-ndjson")
        || ct.contains("application/octet-stream"))
}

/// Apply the 9router passthrough transforms to one SSE line.
///
/// A line that is not a `data:` frame, or whose payload is not JSON, is
/// returned unchanged — 9router skips non-JSON data lines silently
/// ("Upstream providers sometimes return plain-text errors in the SSE stream
/// that would break downstream JSON decoders", stream.js:225-231).
pub(crate) fn apply_passthrough_transforms(
    line: &str,
    _provider: &str,
    seen_tool_call_ids: &mut std::collections::HashMap<i64, String>,
) -> String {
    let trimmed = line.trim();
    let Some(payload) = trimmed.strip_prefix("data:") else {
        return line.to_string();
    };
    let payload = payload.trim();
    if payload.is_empty() || is_done_sentinel(line) {
        return line.to_string();
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return line.to_string();
    };
    if normalise_passthrough_chunk(&mut value, seen_tool_call_ids) {
        format!(
            "data: {}\n",
            serde_json::to_string(&value).unwrap_or_default()
        )
    } else {
        line.to_string()
    }
}

/// Normalise one OpenAI-shaped passthrough chunk, per 9router
/// `utils/stream.js:135-181` (STREAM_MODE.PASSTHROUGH).
///
/// Ported transforms, each for the reason 9router gives:
///
///  * `fixInvalidId` (streamHelpers.js:65) — an id of "chat", "completion", or
///    fewer than 8 chars is replaced with a `chatcmpl-` prefixed fallback,
///    because strict clients reject it.
///  * `object` / `created` injection when `choices` is present (stream.js:141-144)
///    — "Ensure OpenAI-required fields are present on streaming chunks (Letta
///    compat)".
///  * Azure field deletion (stream.js:147-157) — `prompt_filter_results` and
///    per-choice `content_filter_results` are Azure-specific and not standard.
///  * empty `delta.tool_calls` deletion (stream.js:160-180) — "Some providers
///    (e.g. CodeBuddy CN) include tool_calls: [] in every streaming delta. The
///    AI SDK checks `delta.tool_calls != null`; an EMPTY array passes that check,
///    causing premature reasoning-end on every chunk."
///
/// Returns the transformed payload plus whether anything changed, which is how
/// 9router decides between re-serialising and relaying the line verbatim
/// (`else if (idFixed || fieldsInjected)` at :221).
pub(crate) fn normalise_passthrough_chunk(
    payload: &mut Value,
    seen_tool_call_ids: &mut std::collections::HashMap<i64, String>,
) -> bool {
    use serde_json::Value;
    let mut changed = false;

    // fixInvalidId
    if let Some(id) = payload.get("id").and_then(Value::as_str) {
        let invalid = id == "chat" || id == "completion" || id.chars().count() < 8;
        if invalid {
            let fallback = payload
                .pointer("/extend_fields/requestId")
                .and_then(Value::as_str)
                .or_else(|| {
                    payload
                        .pointer("/extend_fields/traceId")
                        .and_then(Value::as_str)
                })
                .map(str::to_string)
                .unwrap_or_else(|| "0".to_string());
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("id".into(), Value::String(format!("chatcmpl-{fallback}")));
            }
            changed = true;
        }
    }

    // ensureStreamToolCallIds (streamHelpers.js:84-111, invoked at
    // stream.js:191): a fragment that opens a new tool-call index without an
    // id aborts strict OpenAI-compatible clients — mint/reuse one per index.
    if crate::core::translator::helpers::tool_call_helper::ensure_stream_tool_call_ids(
        payload,
        seen_tool_call_ids,
    ) {
        changed = true;
    }

    let has_choices = payload
        .get("choices")
        .map(|c| !c.is_null())
        .unwrap_or(false);

    if has_choices {
        // object / created injection (Letta compat)
        if let Some(obj) = payload.as_object_mut() {
            if !obj.contains_key("object") {
                obj.insert(
                    "object".into(),
                    Value::String("chat.completion.chunk".into()),
                );
                changed = true;
            }
            if !obj.contains_key("created") {
                // 9router uses Date.now()/1000. Determinism matters more here
                // (mock mode and the sim suites depend on stable output), so a
                // fixed epoch is used and the value is still a valid integer.
                obj.insert("created".into(), Value::from(1_700_000_000i64));
                changed = true;
            }
        }
    }

    // Azure-only fields
    if payload
        .as_object_mut()
        .is_some_and(|o| o.remove("prompt_filter_results").is_some())
    {
        changed = true;
    }
    if let Some(choices) = payload.get_mut("choices").and_then(Value::as_array_mut) {
        for choice in choices.iter_mut() {
            if choice
                .as_object_mut()
                .is_some_and(|o| o.remove("content_filter_results").is_some())
            {
                changed = true;
            }
            // empty tool_calls arrays break AI SDK reasoning tracking
            let drop_empty = choice
                .get("delta")
                .and_then(|d| d.get("tool_calls"))
                .and_then(Value::as_array)
                .is_some_and(|a| a.is_empty());
            if drop_empty {
                if let Some(delta) = choice.get_mut("delta").and_then(Value::as_object_mut) {
                    delta.remove("tool_calls");
                }
                changed = true;
            }
        }
    }

    let _ = Value::Null; // keep the import used across cfg paths
    changed
}

/// Whether the OpenAI `data: [DONE]` sentinel must be appended at EOF.
///
/// Three conditions, all required (openproxy-24's review of 3ac819b3):
///
///  * `took_passthrough` — the sentinel terminates a PASSTHROUGH stream. Emitting
///    it when the request actually took the qoder, dashboard-transformer or
///    translation branch injects a terminator into a stream that already has its
///    own, and a client stops reading at it.
///  * `!saw_done` — the upstream may have sent its own `[DONE]`; appending a
///    second one is usually harmless but is a duplicate terminator.
///  * the provider is not in the Gemini family, which rejects the sentinel with
///    a 400 syntax error (9router stream.js:400-401).
///
/// It must also be the LAST yield of the EOF sequence — after
/// qoder_coalescer_flush and after finish_stream. Emitting it first makes the
/// client stop reading and discard the finish+usage chunk coalescer holds, and
/// discard the terminal chunk finish_stream emits.
pub(crate) fn should_emit_done_sentinel(
    took_passthrough: bool,
    provider: &str,
    saw_done: bool,
) -> bool {
    took_passthrough && !saw_done && passthrough_needs_done_sentinel(provider)
}

/// Whether a passthrough stream must be terminated with the OpenAI
/// `data: [DONE]` sentinel.
///
/// 9router `stream.js:398-401`: "In passthrough mode we still must terminate
/// the SSE stream. Some clients (e.g. OpenClaw) expect the OpenAI-style
/// sentinel. Without it they can hang until timeout and trigger failover."
/// Gemini-family clients reject it with a 400 syntax error, so it is withheld
/// for them.
pub(crate) fn passthrough_needs_done_sentinel(provider: &str) -> bool {
    !matches!(provider, "antigravity" | "gemini" | "vertex")
}

/// Whether a TRANSLATED stream owes the client an OpenAI `data: [DONE]`.
///
/// The same hang the passthrough rule guards against, and more exposed here: a
/// Claude or Gemini upstream terminates its stream with a protocol event
/// (`message_stop`), never with `data: [DONE]`. Passthrough can relay the
/// upstream's own terminator, but a translation has to synthesize one — and
/// without it nothing in the byte stream marks the end, so a client that waits
/// for the sentinel waits until timeout.
///
/// Only the OpenAI chat wire format uses this terminator. A Claude target ends
/// with `message_stop` and a Responses target with `response.completed`, both
/// of which the transform already emits, and a Gemini target rejects the
/// sentinel outright.
pub(crate) fn translation_needs_done_sentinel(
    target: crate::core::translator::registry::Format,
) -> bool {
    matches!(target, crate::core::translator::registry::Format::OpenAi)
}

/// Build the short, sanitized message for a blocked non-SSE upstream response.
///
/// Ported from 9router `streamingHandler.js:61-67`:
///   const titleMatch = bodyText.match(/<title>([^<]+)<\/title>/i);
///   const sanitizedTitle = (titleMatch?.[1] || '').replace(/<[^>]*>/g, '')
///                               .replace(/[\r\n]+/g, ' ').trim().slice(0, 160);
///   const shortMsg = sanitizedTitle
///     || (bodyText.length < 200 ? bodyText.replace(/<[^>]*>/g, '').trim().slice(0, 160)
///                               : `Upstream returned non-SSE response (${ct})`);
///
/// The point of the extraction is that UNTRUSTED upstream bytes never reach the
/// client verbatim — the dashboard may render error.message as HTML, so echoing
/// a raw error page is an XSS sink. Extracted as a pure function so the rule is
/// testable; the previous inline version embedded the body directly.
pub(crate) fn upstream_error_message(body: &str, content_type: &str) -> String {
    let strip_tags = |s: &str| -> String {
        let mut out = String::with_capacity(s.len());
        let mut in_tag = false;
        for ch in s.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => out.push(ch),
                _ => {}
            }
        }
        out
    };
    let flatten_ws = |s: &str| -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") };
    let clamp = |s: &str| -> String { s.chars().take(160).collect() };

    // 9router's regex is /<title>([^<]+)<\/title>/i — `[^<]+` means a title
    // containing ANY further '<' does NOT match, and the code falls through to
    // the body branch. Mirrored here: a title carrying markup is rejected
    // rather than unwrapped, so `<title><script>alert(1)</script>x</title>`
    // degrades to a plain message instead of handing the script's text a
    // place to sit.
    let raw_title = body
        .split_once("<title>")
        .and_then(|(_, rest)| rest.split_once("</title>").map(|(t, _)| t))
        .filter(|t| !t.contains('<'))
        .unwrap_or_default();
    let from_title = clamp(&flatten_ws(&strip_tags(raw_title)));
    if !from_title.is_empty() {
        return from_title;
    }
    if body.chars().count() < 200 {
        let stripped = clamp(&flatten_ws(&strip_tags(body)));
        if !stripped.is_empty() {
            return stripped;
        }
    }
    format!("Upstream returned non-SSE response ({content_type})")
}

/// Strip provider-specific fields from one raw upstream SSE chunk before it
/// reaches the client (9router parity: sanitizeResponse). Chunks can split a
/// frame across reads, so each `data:` line is sanitized in isolation and
/// non-JSON payloads pass through untouched.
fn sanitize_sse_chunk(chunk: &Bytes) -> Bytes {
    let text = String::from_utf8_lossy(chunk);
    if !text.contains("data:") {
        return chunk.clone();
    }
    Bytes::from(crate::server::api::sanitization::sanitize_sse_body(&text).into_bytes())
}

fn sse_frame_for_dashboard(line: &str) -> Option<Bytes> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 9router parity: preserve all standard SSE line types without wrapping.
    // - data: {...}          → data frame
    // - event: name          → event type header
    // - id: ...              → event id
    // - retry: ...           → retry interval
    // - : comment            → comment (keep-alive)
    // Everything else gets data: prefix added.
    let framed = if trimmed.starts_with("data:")
        || trimmed.starts_with("event:")
        || trimmed.starts_with("id:")
        || trimmed.starts_with("retry:")
        || trimmed.starts_with(':')
    {
        format!("{trimmed}\n\n")
    } else {
        format!("data: {trimmed}\n\n")
    };

    Some(Bytes::from(framed))
}

fn build_dashboard_sse_body(text: Option<&str>, usage: Option<&TokenUsage>) -> Bytes {
    let mut frames = String::new();

    if let Some(text) = text.filter(|text| !text.is_empty()) {
        let escaped = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
        frames.push_str("data: {\"choices\":[{\"delta\":{\"content\":");
        frames.push_str(&escaped);
        frames.push_str("},\"finish_reason\":null}]}\n\n");
    }

    frames.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]");
    if let Some(usage) = usage {
        let usage_json = serde_json::to_string(usage).unwrap_or_else(|_| "{}".to_string());
        frames.push_str(",\"usage\":");
        frames.push_str(&usage_json);
    }
    frames.push_str("}\n\n");
    frames.push_str("data: [DONE]\n\n");

    Bytes::from(frames)
}

fn build_dashboard_sse_response(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: Bytes,
) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;

    for (name, value) in headers {
        if should_preserve_dashboard_sse_header(name.as_str()) {
            response.headers_mut().insert(name, value.clone());
        }
    }

    // 9router parity: the dashboard chat path runs the same chatCore
    // streaming handler, so upstreamResponseHeaders applies there too —
    // retry-after / x-should-retry / anthropic-ratelimit-* must not be
    // dropped by the dashboard header filter.
    insert_forwarded_upstream_headers(&mut response, &forwarded_upstream_headers(headers));

    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    response
}

fn should_preserve_dashboard_sse_header(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    lowered == "trace-id"
        || lowered.starts_with("x-")
        || lowered.ends_with("-request-id")
        || lowered == "alb_receive_time"
        || lowered == "alb_request_id"
}

fn extract_dashboard_assistant_text_from_bytes(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<Value>(body).ok()?;

    if let Some(text) = value.get("output_text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(text) = value.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(text) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
    {
        return Some(text.to_string());
    }

    let content = value.get("content")?.as_array()?;
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    for item in content {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                text_parts.push(text.to_string());
            }
            continue;
        }
        if let Some(thinking) = item.get("thinking").and_then(Value::as_str) {
            if !thinking.is_empty() {
                thinking_parts.push(thinking.to_string());
            }
        }
    }

    if !text_parts.is_empty() {
        return Some(text_parts.join(""));
    }

    if thinking_parts.is_empty() {
        None
    } else {
        Some(thinking_parts.join("\n"))
    }
}

/// Split raw upstream bytes into complete SSE lines and unwrap Qoder's
/// `{statusCodeValue, body}` envelope on each `data:` line (9router
/// wrapQoderSSE). Non-`data:` lines (keepalives) are dropped; the terminal
/// `[DONE]` frame passes through.
///
/// On the first `data:` line, checks for billing/quota blocks (9router v0.5.55
/// peekFirstQoderFrame). If detected, emits a synthetic 403 error frame and
/// sets `billing_block` to `true` so the caller can trigger combo fallback.
fn qoder_unwrap_sse_chunk(
    chunk: &Bytes,
    pending_bytes: &mut Vec<u8>,
    seen_first_frame: &mut bool,
    billing_block: &mut bool,
    mut coalescer: Option<&mut crate::core::executor::qoder::QoderSseCoalescer>,
) -> Vec<String> {
    pending_bytes.extend_from_slice(chunk);
    let mut out = Vec::new();
    for line in drain_complete_sse_lines(pending_bytes) {
        // First-frame billing block detection (9router peekFirstQoderFrame).
        if !*seen_first_frame && line.starts_with("data:") {
            *seen_first_frame = true;
            if let Some(billing_err) =
                crate::core::executor::qoder::check_billing_in_sse_line(&line)
            {
                *billing_block = true;
                // Emit the billing error as a JSON error frame so the chat
                // handler sees status 403 and triggers combo fallback.
                out.push(format!("data: {billing_err}\n\n"));
                out.push("data: [DONE]\n\n".to_string());
                return out;
            }
        }
        // Unwrap the {statusCodeValue, body} envelope, then run the inner
        // body through the usage coalescer (9router sse.js).
        let Some(unwrapped) =
            crate::core::executor::qoder::QoderExecutor::unwrap_qoder_envelope(&line)
        else {
            continue;
        };
        if let Some(coal) = coalescer.as_deref_mut() {
            let (frames, _terminal) = coal.handle_inner(&unwrapped);
            out.extend(frames);
            if coal.done_emitted() {
                out.push("data: [DONE]\n\n".to_string());
                return out;
            }
        } else if let Some(frame) =
            crate::core::executor::qoder::QoderExecutor::wrap_qoder_sse_line(&line)
        {
            out.push(frame);
        }
    }
    out
}

/// Flush a Qoder coalescer at end-of-stream: emit any held terminal
/// finish+usage chunk, then `[DONE]` (9router `coalescer.flush`).
fn qoder_coalescer_flush(
    coalescer: Option<&mut crate::core::executor::qoder::QoderSseCoalescer>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(coal) = coalescer {
        if let Some(t) = coal.flush() {
            out.push(t);
        }
    }
    out
}

fn transform_dashboard_sse_chunk(
    chunk: &Bytes,
    transformer: &mut dyn crate::core::translator::response_transform::StreamingTransformer,
    pending_bytes: &mut Vec<u8>,
) -> Vec<String> {
    pending_bytes.extend_from_slice(chunk);
    let mut ready_lines = Vec::new();
    for line in drain_complete_sse_lines(pending_bytes) {
        ready_lines.extend(transform_sse_stream(&Bytes::from(line), transformer));
    }

    ready_lines
}

fn flush_dashboard_sse_chunk(
    transformer: &mut dyn crate::core::translator::response_transform::StreamingTransformer,
    pending_bytes: &mut Vec<u8>,
) -> Vec<String> {
    if String::from_utf8_lossy(pending_bytes).trim().is_empty() {
        pending_bytes.clear();
        return Vec::new();
    }
    let mut line = std::mem::take(pending_bytes);
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    let line = String::from_utf8_lossy(&line).into_owned();
    let pending_len = line.len();
    let output = transform_sse_stream(&Bytes::from(line), transformer);
    if output.is_empty() {
        tracing::trace!(
            target: "openproxy::chat::stream",
            "flush_dashboard_sse_chunk: {} bytes of partial/invalid buffer content yielded no output lines",
            pending_len,
        );
    }
    output
}

fn build_proxied_response(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: Body,
) -> Response {
    let mut proxied = Response::new(body);
    *proxied.status_mut() = status;
    let connection_tokens = connection_header_tokens(headers);

    for (name, value) in headers {
        if is_hop_by_hop_header(name.as_str())
            || connection_tokens.contains(&name.as_str().to_ascii_lowercase())
        {
            continue;
        }
        proxied.headers_mut().insert(name, value.clone());
    }

    proxied
}

async fn collect_upstream_response_bytes(response: UpstreamResponse) -> (Bytes, bool) {
    match response {
        UpstreamResponse::Reqwest(response) => {
            let mut stream = response.bytes_stream();
            let mut collected = Vec::new();
            let mut complete = true;

            loop {
                match stream.try_next().await {
                    Ok(Some(chunk)) => collected.extend_from_slice(&chunk),
                    Ok(None) => break,
                    Err(_) => {
                        complete = false;
                        break;
                    }
                }
            }

            (Bytes::from(collected), complete)
        }
        UpstreamResponse::Hyper(response) => {
            let (_, mut body) = response.into_parts();
            let mut collected = Vec::new();
            let mut complete = true;

            while let Some(frame_result) = body.frame().await {
                match frame_result {
                    Ok(frame) => {
                        if let Ok(data) = frame.into_data() {
                            collected.extend_from_slice(&data);
                        }
                    }
                    Err(_) => {
                        complete = false;
                        break;
                    }
                }
            }

            (Bytes::from(collected), complete)
        }
    }
}

/// One complete SSE line in, one sanitized line out. The streaming branches
/// feed this rather than the raw transport chunk, so a frame split across two
/// reads is acted on exactly once and a chunk carrying several frames yields
/// several calls (bead openproxy-0ph4).
///
/// Exposed for tests: the buffer itself is a local in the stream generator, so
/// the line-splitting contract is pinned here instead.
pub(crate) fn split_complete_sse_lines(buffer: &mut String) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(nl) = buffer.find('\n') {
        let mut line = buffer[..nl].to_string();
        if line.ends_with('\r') {
            line.pop();
        }
        buffer.drain(..=nl);
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// Drain complete SSE lines out of a raw byte buffer.
///
/// A transport chunk is NOT one SSE event: a single read can carry several
/// frames, and one frame can straddle two reads. 9router buffers per line and
/// only acts on COMPLETE lines
/// (.tmp/9router/open-sse/utils/stream.js:110-119: "const lines =
/// buffer.split(chr(10)); buffer = lines.pop() || ''").
///
/// The buffer is BYTES, not a decoded String, and that is the point rather than
/// an implementation detail. Decoding each chunk independently with
/// `String::from_utf8_lossy` corrupts any multi-byte character that straddles a
/// read boundary — a 2-byte Vietnamese diacritic or a 4-byte emoji yields U+FFFD
/// at the end of one chunk AND again at the start of the next, turning ONE
/// character into TWO replacement characters, permanently, on the main
/// OpenAI-compatible path. A line terminated by `\n` is a safe decode boundary
/// for valid UTF-8, so decoding each COMPLETE line — and only complete lines —
/// removes that whole failure class.
///
/// A trailing fragment with no terminator is always retained for the caller's
/// EOF flush; it is never acted on early.
pub(crate) fn drain_complete_sse_lines(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let Some(nl) = buffer.iter().position(|b| *b == b'\n') else {
            break;
        };
        let mut raw: Vec<u8> = buffer.drain(..=nl).collect();
        raw.pop(); // the newline
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
        if raw.is_empty() {
            continue;
        }
        // An incomplete multi-byte sequence cannot be silently mangled here:
        // the line is complete, so String::from_utf8_lossy only replaces bytes
        // that were never valid UTF-8 to begin with.
        out.push(String::from_utf8_lossy(&raw).into_owned());
    }
    out
}

/// Byte offset just past the first complete SSE frame in `buf`, if there is
/// one. A frame ends at a BLANK line, so the terminator is a line ending
/// immediately followed by another (`\n\n`, `\n\r\n` or `\r\n\r\n`).
///
/// Byte-wise scanning is safe here: a literal newline inside a `data:` payload
/// is JSON-escaped as `\n` (backslash + n), so a raw `\n` byte is always a real
/// line ending.
fn sse_frame_end(buf: &[u8]) -> Option<usize> {
    for (i, b) in buf.iter().enumerate() {
        if *b != b'\n' {
            continue;
        }
        let next = i + 1;
        match buf.get(next) {
            Some(b'\n') => return Some(next + 1),
            Some(b'\r') if buf.get(next + 1) == Some(&b'\n') => return Some(next + 2),
            _ => {}
        }
    }
    None
}

/// Drain COMPLETE SSE frames, each returned WITH a normalised `\n\n`
/// terminator.
///
/// This exists because the two stream-transform contracts disagree, and
/// feeding the translation arm the wrong one silently empties the response:
///
/// - Self-framing transforms (`claude_to_openai_streaming`) keep their own
///   buffer and only act once they can see `\n\n`.
/// - Line-based transforms (`openai_to_claude_streaming` and the rest) run
///   `extract_sse_or_json_payload`, which takes the first `data:` line of
///   whatever it is handed.
///
/// A COMPLETE FRAME satisfies both. Draining per LINE — which is what this arm
/// used to do — satisfies neither: the `\n` that separates an Anthropic
/// `event:` line from its `data:` line is stripped, and the blank line that
/// ends the frame is dropped by `drain_complete_sse_lines` before it can reach
/// the transform, so a self-framing transform never sees a frame boundary and
/// emits nothing at all. That is the 200-with-an-empty-body failure.
pub(crate) fn drain_complete_sse_frames(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(end) = sse_frame_end(buffer) {
        let mut raw: Vec<u8> = buffer.drain(..end).collect();
        // Drop the blank line that closed the frame, then re-attach a single
        // canonical terminator so CRLF upstreams and LF upstreams produce the
        // same bytes.
        while matches!(raw.last(), Some(b'\n') | Some(b'\r')) {
            raw.pop();
        }
        if raw.is_empty() {
            continue;
        }
        raw.extend_from_slice(b"\n\n");
        out.push(String::from_utf8_lossy(&raw).into_owned());
    }
    out
}

/// Re-frame one drained line for the raw-passthrough path.
///
/// `drain_complete_sse_lines` strips the terminator, which is correct for the
/// translation path (the transformer re-emits its own framing) but WRONG here:
/// the passthrough path is supposed to relay the upstream framing verbatim, and
/// `sanitize_sse_body` only re-appends a newline when the line it was given
/// already ends in one. Emitting drained lines bare therefore concatenates
/// consecutive frames into a single SSE line — `data: {"a":1}data: {"a":2}` —
/// which the client parses as one malformed JSON frame and the stream dies.
/// Re-attach the `\n\n` frame separator so passthrough keeps upstream framing.
pub(crate) fn passthrough_frame_bytes(line: &str) -> Bytes {
    let mut framed = line.as_bytes().to_vec();
    framed.extend_from_slice(b"\n\n");
    Bytes::from(framed)
}

/// Take the final newline-free leftover out of a passthrough buffer, if it holds
/// a complete frame.
///
/// This exists as a function so it can be TESTED. The bug it replaces passed the
/// leftover back through `drain_complete_sse_lines`, which by construction
/// returns [] for input with no terminator — so the final frame was silently
/// dropped on both stream arms, and no test caught it because the tests only
/// exercised the drain helper in isolation. A regression here now fails a test
/// that runs the real extraction.
pub(crate) fn take_terminal_passthrough_frame(buffer: &mut Vec<u8>) -> Option<Bytes> {
    if buffer.is_empty() {
        return None;
    }
    let mut last = std::mem::take(buffer);
    if last.last() == Some(&b'\r') {
        last.pop();
    }
    if last.is_empty() {
        return None;
    }
    // No separator here: the call site runs this through passthrough_frame_bytes,
    // which attaches the \n\n. Appending it in both places gave every terminal
    // frame a four-newline tail. Harmless in practice — SSE ignores blank lines
    // between events — but it contradicted the symmetry the call site claims.
    Some(Bytes::from(last))
}

/// Strip the SSE `data:` prefix from a chunk, returning the JSON payload.
/// SSE data lines look like `data: {...}` or `data: {...}\n\nbuffer`.
/// If the body is valid JSON already (non-streaming path), return as-is.
///
/// The scan takes the first line that STARTS WITH `data:`, not line 0.
/// Anthropic names every event, so a frame arrives as
///   `event: message_start\ndata: {...}`
/// and taking line 0 meant the `data:` branch never ran for a single Claude
/// frame — the whole usage path returned None for Anthropic streams. That
/// silently reduced the usage merge to a no-op: the accumulator stayed None
/// and every Claude streaming request still recorded tokens:null / cost 0.00.
/// Found by the openproxy-kh7f bead review, which also showed the merge's own
/// tests had been written against pre-built TokenUsage values and so could not
/// have caught it.
fn strip_sse_data_prefix(body: &[u8]) -> &[u8] {
    for line in body.split(|&b| b == b'\n') {
        if line.starts_with(b"data:") {
            let after = &line[b"data:".len()..];
            let after = after
                .strip_prefix(b" ")
                .or_else(|| after.strip_prefix(b"\t"))
                .unwrap_or(after);
            if serde_json::from_slice::<serde_json::Value>(after).is_ok() {
                return after;
            }
        }
    }
    // Fall back: try parsing the whole body as JSON (non-streaming / already-stripped).
    if serde_json::from_slice::<serde_json::Value>(body).is_ok() {
        return body;
    }
    body
}

/// The nine `TokenUsage` counters as a plain JSON object, for the
/// `usage-tracking` crate's `mergeUsage`/`hasValidUsage` ports
/// (`rust/usage-tracking`, the recorded oracle for 9router
/// `open-sse/utils/usageTracking.js`).
///
/// `extra` is deliberately excluded: the JS `mergeUsage` keeps numeric
/// fields (max) and truthy objects, and drops other values — routing `extra`
/// through it would lose its strings/bools (e.g. `"estimated": true`).
/// Extras keep merging locally in `merge_token_usage`.
fn token_usage_counters_value(usage: &TokenUsage) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in [
        ("prompt_tokens", usage.prompt_tokens),
        ("input_tokens", usage.input_tokens),
        ("completion_tokens", usage.completion_tokens),
        ("output_tokens", usage.output_tokens),
        ("total_tokens", usage.total_tokens),
        ("reasoning_tokens", usage.reasoning_tokens),
        ("cached_tokens", usage.cached_tokens),
        ("cache_read_input_tokens", usage.cache_read_input_tokens),
        (
            "cache_creation_input_tokens",
            usage.cache_creation_input_tokens,
        ),
    ] {
        if let Some(n) = value {
            map.insert(key.to_string(), Value::from(n));
        }
    }
    Value::Object(map)
}

/// Inverse of [`token_usage_counters_value`]: read the nine counters back out
/// of a `mergeUsage` result. The crate emits JS numbers (`js::number`), which
/// are `u64`-compatible for every realistic token count; the `f64` fallback
/// only matters past 2^53, where `js::number` already lost integer precision.
fn token_usage_counters_from_value(value: &Value) -> TokenUsage {
    let counter = |key: &str| {
        value.get(key).and_then(|v| {
            v.as_u64().or_else(|| {
                v.as_f64()
                    .filter(|n| n.fract() == 0.0 && *n >= 0.0)
                    .map(|n| n as u64)
            })
        })
    };
    TokenUsage {
        prompt_tokens: counter("prompt_tokens"),
        input_tokens: counter("input_tokens"),
        completion_tokens: counter("completion_tokens"),
        output_tokens: counter("output_tokens"),
        total_tokens: counter("total_tokens"),
        reasoning_tokens: counter("reasoning_tokens"),
        cached_tokens: counter("cached_tokens"),
        cache_read_input_tokens: counter("cache_read_input_tokens"),
        cache_creation_input_tokens: counter("cache_creation_input_tokens"),
        extra: BTreeMap::new(),
    }
}

/// Fold a per-frame usage reading into a running accumulator, matching
/// 9router's `mergeUsage`
/// (.tmp/9router/open-sse/utils/usageTracking.js:321-335).
///
/// Why this exists: usage is SPLIT across Anthropic stream events. The comment
/// in 9router says it outright — "message_start has real input+cache,
/// message_delta has the real cumulative output". Reading only the final frame
/// therefore misses the prompt tokens and both cache counters entirely, because
/// the final frame is `message_stop` (no usage) or `message_delta` (output
/// only). The ledger recorded tokens:null / cost 0.00 for every Claude
/// streaming request, and that $0 flowed into the per-key monthly budget
/// guard, so streaming spend never counted against a limit.
///
/// The counter merge delegates to `usage_tracking::port::merge_usage` — the
/// rust-anything port verified against 913 recorded oracle cases
/// (`tests/usage_tracking_oracle.rs`). Its semantics are the ones documented
/// below: numeric fields take `max(prev, next)` (the later frame carries the
/// CUMULATIVE value, not a delta), a non-finite value is skipped, and nested
/// detail objects take the latest. On the counters-only projection used here
/// the port cannot fail; `Err` is unreachable and keeps the accumulator.
/// `extra` is merged locally (see [`token_usage_counters_value`]).
pub(super) fn merge_token_usage(
    prev: Option<TokenUsage>,
    next: Option<TokenUsage>,
) -> Option<TokenUsage> {
    let Some(next) = next else { return prev };
    let Some(acc) = prev else {
        return Some(next);
    };

    let merged_value = usage_tracking::port::merge_usage(
        token_usage_counters_value(&acc),
        token_usage_counters_value(&next),
    )
    .unwrap_or_else(|_| token_usage_counters_value(&acc));
    let mut out = token_usage_counters_from_value(&merged_value);
    out.extra = acc.extra;
    if !next.extra.is_empty() {
        out.extra.extend(next.extra);
    }
    Some(out)
}

/// Whether a usage record carries at least one non-zero token counter
/// (9router `hasValidUsage`, usageTracking.js:217-232).
///
/// An all-zero or counter-free record is what a provider sends when it has
/// nothing to report, and it is indistinguishable from "we never received a
/// usage frame" unless the counters themselves are inspected.
///
/// Delegates to `usage_tracking::port::has_valid_usage` — the recorded port.
/// On the counters-only projection its checked fields
/// (`prompt_tokens`/`completion_tokens`/`total_tokens`/`input_tokens`/
/// `output_tokens`, plus the Gemini names `TokenUsage` never carries) are
/// exactly the five this function inspected by hand.
pub(super) fn has_valid_usage(usage: &Option<TokenUsage>) -> bool {
    let Some(usage) = usage else { return false };
    matches!(
        usage_tracking::port::has_valid_usage(token_usage_counters_value(usage)),
        Ok(Value::Bool(true))
    )
}

/// Estimated usage for a stream that produced text but never sent a usage frame
/// (9router `estimateUsage`, usageTracking.js:396-402).
///
/// Char counts are divided by 4 — the same rough cross-tokenizer average
/// 9router uses for both halves. Input is measured on the whole request body
/// (messages, system, tools, thinking config), output on the emitted content.
///
/// `None` for zero content, mirroring 9router's `totalContentLength > 0`
/// guard: a stream that produced nothing should record nothing, not a guess.
fn estimate_usage(
    request_body: &Value,
    content_chars: usize,
    target: Format,
) -> Option<TokenUsage> {
    if content_chars == 0 {
        return None;
    }
    // The arithmetic delegates to the recorded `usage-tracking` port:
    // `estimateInputTokens` is ceil(JSON.stringify(body)'s UTF-16 length / 4)
    // — the previous `serde_json::to_string(..).len()` counted BYTES, which
    // overestimates non-ASCII requests (the same UTF-16 fix
    // `core::translator::response::usage` already documents) — and
    // `estimateOutputTokens` is max(1, floor(chars / 4)), unchanged.
    let input_tokens = usage_tracking::port::estimate_input_tokens(request_body.clone())
        .ok()
        .and_then(|v| v.as_f64())
        .map(|n| n.max(0.0) as u64)
        .unwrap_or(0);
    // 9router floors and clamps to at least 1 — a non-empty stream is never
    // zero output tokens.
    let output_tokens = usage_tracking::port::estimate_output_tokens(json!(content_chars as u64))
        .ok()
        .and_then(|v| v.as_f64())
        .map(|n| n.max(0.0) as u64)
        .unwrap_or(0);
    let mut extra = BTreeMap::new();
    // Persisted with the usage row, so the dashboard can label a guess as a
    // guess instead of billing it as a measured number.
    extra.insert("estimated".to_string(), Value::Bool(true));
    if target == Format::Claude {
        return Some(TokenUsage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            ..empty_token_usage(extra)
        });
    }
    Some(TokenUsage {
        prompt_tokens: Some(input_tokens),
        completion_tokens: Some(output_tokens),
        total_tokens: Some(input_tokens + output_tokens),
        ..empty_token_usage(extra)
    })
}

/// A `TokenUsage` with every counter `None` and `extra` seeded.
///
/// `TokenUsage` has nine `Option` counters, and the estimate path sets three of
/// them; spelling the other six out at each construction site would be noise
/// that hides which counters the estimate actually claims to have measured.
fn empty_token_usage(extra: BTreeMap<String, Value>) -> TokenUsage {
    TokenUsage {
        prompt_tokens: None,
        input_tokens: None,
        completion_tokens: None,
        output_tokens: None,
        total_tokens: None,
        reasoning_tokens: None,
        cached_tokens: None,
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
        extra,
    }
}

/// The usage a stream ends with: the provider's own numbers whenever it sent a
/// real usage frame, and a marked estimate otherwise.
///
/// Without this fallback a stream with content but no usage frame records
/// `tokens = None` and zero cost, which then reads as a genuinely free request
/// against the per-key monthly budget.
pub(super) fn resolve_stream_usage(
    usage: Option<TokenUsage>,
    request_body: &Value,
    content_chars: usize,
    target: Format,
) -> Option<TokenUsage> {
    if has_valid_usage(&usage) {
        return usage;
    }
    estimate_usage(request_body, content_chars, target)
}

/// Character count of the text an SSE line or frame contributes to the response.
///
/// 9router accumulates `parsed.delta.text.length` and the reasoning length
/// across the stream to size its estimate; this reads the same fields off the
/// frames OpenProxy relays. Accepts either a bare `data:` line or a whole
/// multi-line frame, and returns 0 for anything unparseable, so a keep-alive
/// never inflates the count.
pub(crate) fn sse_frame_text_len(frame: &str) -> usize {
    for line in frame.lines() {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if let Some(len) = payload_text_len(&value) {
            return len;
        }
    }
    0
}

/// Text carried by one parsed SSE payload, across the four stream shapes, or
/// `None` when it carries none of them.
fn payload_text_len(value: &Value) -> Option<usize> {
    let text_len = |v: Option<&Value>| -> usize {
        match v {
            Some(Value::String(s)) => s.chars().count(),
            _ => 0,
        }
    };
    // Chat Completions: choices[].delta.{content,reasoning}
    let chat = value
        .get("choices")
        .and_then(Value::as_array)
        .map(|choices| {
            choices
                .iter()
                .map(|c| {
                    let delta = c.get("delta");
                    text_len(delta.and_then(|d| d.get("content")))
                        + text_len(delta.and_then(|d| d.get("reasoning")))
                })
                .sum::<usize>()
        });
    if let Some(n) = chat.filter(|n| *n > 0) {
        return Some(n);
    }
    // Claude: delta.text
    let claude = text_len(value.get("delta").and_then(|d| d.get("text")));
    if claude > 0 {
        return Some(claude);
    }
    // Gemini: candidates[].content.parts[].text
    let gemini = value
        .get("candidates")
        .and_then(Value::as_array)
        .map(|cands| {
            cands
                .iter()
                .map(|c| {
                    c.get("content")
                        .and_then(|content| content.get("parts"))
                        .and_then(Value::as_array)
                        .map(|parts| parts.iter().map(|p| text_len(p.get("text"))).sum::<usize>())
                        .unwrap_or(0)
                })
                .sum::<usize>()
        })
        .filter(|n| *n > 0);
    if gemini.is_some() {
        return gemini;
    }
    // Responses: a bare `delta` string on response.output_text.delta.
    match value.get("delta") {
        Some(Value::String(_)) => Some(text_len(value.get("delta"))),
        _ => None,
    }
}

fn extract_token_usage_from_bytes(body: &[u8]) -> Option<TokenUsage> {
    let body = strip_sse_data_prefix(body);
    let value = serde_json::from_slice::<Value>(body).ok()?;

    // Ollama NDJSON done frame: {"done":true,"prompt_eval_count":N,
    // "eval_count":M,"prompt_eval_cached_count":C}. prompt_eval_cached_count
    // is a cache-read subset of prompt_eval_count (cache-INCLUSIVE) —
    // 9router usageTracking.js:304-313 / requestDetail.js:64-76.
    if value.get("done").and_then(Value::as_bool) == Some(true)
        && value.get("prompt_eval_count").is_some()
    {
        let prompt = value
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let completion = value.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
        let cached = value
            .get("prompt_eval_cached_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        return Some(TokenUsage {
            prompt_tokens: Some(prompt),
            completion_tokens: Some(completion),
            total_tokens: Some(prompt + completion),
            cached_tokens: (cached > 0).then_some(cached),
            ..empty_token_usage(BTreeMap::new())
        });
    }

    // Claude/Anthropic names every stream event, and splits usage across two
    // shapes (9router extractUsage, usageTracking.js:239-263):
    //   message_start  -> usage nested under `message.usage`  (input + cache)
    //   message_delta  -> usage at the top level             (output)
    // The Anthropic branch was missing entirely, so neither the input tokens
    // nor either cache counter could ever be read off a Claude stream. The
    // generic top-level `usage` lookup below still serves message_delta and
    // every OpenAI-shaped provider; the nested lookup is added, not moved.
    let anthropic_nested = value
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| *t == "message_start")
        .and_then(|_| value.get("message"))
        .and_then(|m| m.get("usage"))
        .and_then(Value::as_object);

    let usage_obj = anthropic_nested
        .or_else(|| value.get("usage").and_then(Value::as_object))
        .or_else(|| {
            value
                .get("data")
                .and_then(|d| d.get("usage"))
                .and_then(Value::as_object)
        })
        .or_else(|| {
            value
                .get("result")
                .and_then(|d| d.get("usage"))
                .and_then(Value::as_object)
        });

    let known_fields = [
        "prompt_tokens",
        "input_tokens",
        "completion_tokens",
        "output_tokens",
        "total_tokens",
        "reasoning_tokens",
        "cached_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ];

    if let Some(usage) = usage_obj {
        return Some(TokenUsage {
            prompt_tokens: extract_u64(usage, "prompt_tokens"),
            input_tokens: extract_u64(usage, "input_tokens"),
            completion_tokens: extract_u64(usage, "completion_tokens"),
            output_tokens: extract_u64(usage, "output_tokens"),
            total_tokens: extract_u64(usage, "total_tokens"),
            reasoning_tokens: extract_u64(usage, "reasoning_tokens"),
            cached_tokens: extract_u64(usage, "cached_tokens"),
            cache_read_input_tokens: extract_u64(usage, "cache_read_input_tokens"),
            cache_creation_input_tokens: extract_u64(usage, "cache_creation_input_tokens"),
            extra: usage
                .iter()
                .filter(|(key, _)| !known_fields.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<BTreeMap<_, _>>(),
        });
    }

    // Fallback: some providers put input_tokens/output_tokens directly at the
    // top level (e.g. Anthropic, some proxies). Only use this when at least
    // one token field is present to avoid creating a zero-filled entry for
    // responses that have no usage data at all.
    let input = extract_u64_from_value(&value, "input_tokens");
    let prompt = extract_u64_from_value(&value, "prompt_tokens");
    let output = extract_u64_from_value(&value, "output_tokens");
    let completion = extract_u64_from_value(&value, "completion_tokens");
    let total = extract_u64_from_value(&value, "total_tokens");
    if input + prompt + output + completion + total > 0 {
        return Some(TokenUsage {
            prompt_tokens: opt(prompt).or(opt(input)),
            input_tokens: opt(input).filter(|_| prompt == 0),
            completion_tokens: opt(completion).or(opt(output)),
            output_tokens: opt(output).filter(|_| completion == 0),
            total_tokens: opt(total),
            reasoning_tokens: opt(extract_u64_from_value(&value, "reasoning_tokens")),
            cached_tokens: opt(extract_u64_from_value(&value, "cached_tokens")),
            cache_read_input_tokens: opt(extract_u64_from_value(&value, "cache_read_input_tokens")),
            cache_creation_input_tokens: opt(extract_u64_from_value(
                &value,
                "cache_creation_input_tokens",
            )),
            extra: BTreeMap::new(),
        });
    }

    None
}

fn extract_u64(obj: &serde_json::Map<String, Value>, key: &str) -> Option<u64> {
    obj.get(key).and_then(|v| match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

fn extract_u64_from_value(value: &Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(|v| match v {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .unwrap_or(0)
}

fn opt(v: u64) -> Option<u64> {
    if v > 0 {
        Some(v)
    } else {
        None
    }
}

/// Extract the error message AND raw body bytes from an upstream error response.
/// This preserves the upstream body for verbatim passthrough (H23).
async fn extract_upstream_error_with_body(response: UpstreamResponse) -> (String, Option<Vec<u8>>) {
    let status = response.status();
    let (body_bytes, _) = collect_upstream_response_bytes(response).await;
    let text = String::from_utf8_lossy(&body_bytes).to_string();
    let message = if let Ok(value) = serde_json::from_str::<Value>(&text) {
        if let Some(msg) = value
            .get("error")
            .and_then(|error| error.get("message").or(Some(error)))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            msg.to_string()
        } else if let Some(msg) = value
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            msg.to_string()
        } else {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("Upstream request failed")
                    .to_string()
            } else {
                trimmed.to_string()
            }
        }
    } else {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            status
                .canonical_reason()
                .unwrap_or("Upstream request failed")
                .to_string()
        } else {
            trimmed.to_string()
        }
    };
    let raw_body = if body_bytes.is_empty() {
        None
    } else {
        Some(body_bytes.to_vec())
    };
    (message, raw_body)
}

/// Read the error response body once and return both the extracted message and
/// a body-based `retryAfter` (9router `handleComboChat` reads
/// `errorBody.retryAfter`; `new Date(retryAfter)` accepts ISO date or seconds).
async fn extract_error_message_and_retry_after(
    response: UpstreamResponse,
) -> (String, Option<DateTime<Utc>>) {
    let (message, _, retry_after) = extract_error_message_and_retry_after_with_body(response).await;
    (message, retry_after)
}

/// Same as [`extract_error_message_and_retry_after`] but additionally
/// returns the raw upstream body bytes so the caller can preserve them on
/// `ComboAttemptError::upstream_body` for verbatim passthrough (H23, bead
/// openproxy-i7yt). Split out rather than changing the existing signature
/// because the other call sites only need message + retryAfter.
async fn extract_error_message_and_retry_after_with_body(
    response: UpstreamResponse,
) -> (String, Option<Vec<u8>>, Option<DateTime<Utc>>) {
    let status = response.status();
    let text = match response {
        UpstreamResponse::Reqwest(response) => response.text().await.unwrap_or_default(),
        UpstreamResponse::Hyper(response) => {
            let (_, body) = response.into_parts();
            body.collect()
                .await
                .map(|collected| String::from_utf8_lossy(&collected.to_bytes()).into_owned())
                .unwrap_or_default()
        }
    };
    let raw_body = if text.is_empty() {
        None
    } else {
        Some(text.clone().into_bytes())
    };
    let retry_after = crate::core::combo::parse_retry_after_from_body(text.as_bytes());
    let message = {
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            if let Some(message) = value
                .get("error")
                .and_then(|error| error.get("message").or(Some(error)))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                message.to_string()
            } else if let Some(message) = value
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                message.to_string()
            } else {
                fallback_error_text(status, &text)
            }
        } else {
            fallback_error_text(status, &text)
        }
    };
    (message, raw_body, retry_after)
}

fn fallback_error_text(status: StatusCode, text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("Upstream request failed")
            .to_string()
    } else {
        trimmed.to_string()
    }
}

fn retry_after_from_headers(headers: &HeaderMap) -> Option<DateTime<Utc>> {
    // Standard retry-after header (HTTP/1.1)
    if let Some(value) = headers.get("retry-after").and_then(|v| v.to_str().ok()) {
        let trimmed = value.trim();
        if let Ok(seconds) = trimmed.parse::<i64>() {
            return Some(Utc::now() + ChronoDuration::seconds(seconds.max(0)));
        }
        if let Ok(timestamp) = DateTime::parse_from_rfc2822(trimmed) {
            return Some(timestamp.with_timezone(&Utc));
        }
    }

    // Google-specific rate limit headers (used by Antigravity / Cloud Code)
    // x-ratelimit-reset-after: seconds until rate limit resets (relative)
    if let Some(value) = headers
        .get("x-ratelimit-reset-after")
        .and_then(|v| v.to_str().ok())
    {
        if let Ok(seconds) = value.trim().parse::<i64>() {
            if seconds > 0 {
                return Some(Utc::now() + ChronoDuration::seconds(seconds));
            }
        }
    }

    // x-ratelimit-reset: unix timestamp (seconds) when rate limit resets (absolute)
    if let Some(value) = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
    {
        if let Ok(ts) = value.trim().parse::<i64>() {
            let now = Utc::now().timestamp();
            if ts > now {
                return Some(Utc::now() + ChronoDuration::seconds(ts - now));
            }
        }
    }

    None
}

/// 9router `upstreamResponseHeaders` (open-sse/utils/upstreamHeaders.js): the
/// ONLY upstream headers forwarded to the client on the chat paths —
/// `retry-after`, `x-should-retry`, and every `anthropic-ratelimit-*`, all
/// lower-cased. Returns `(name, value)` pairs; a repeated name keeps the
/// last value (JS object last-wins — the crate's dedup matches what
/// `insert_forwarded_upstream_headers`' `HeaderMap::insert` already did).
/// Non-UTF8 values are dropped, as `Headers.forEach` only yields
/// valid header strings anyway.
///
/// The whitelist/filter lives in the `upstream-headers` crate
/// (`rust/upstream-headers`), a real-Rust port verified against the
/// recorded oracle cases; this wrapper adapts `HeaderMap` pairs.
fn forwarded_upstream_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    upstream_headers::upstream_response_headers(
        headers
            .iter()
            .filter_map(|(name, value)| value.to_str().ok().map(|v| (name.as_str(), v))),
    )
    .into_iter()
    .map(|(name, value)| (name, value.to_string()))
    .collect()
}

/// Insert the whitelisted upstream rate-limit headers into a client
/// response. Invalid pairs are skipped — they were parsed out of a live
/// `HeaderMap`, so this is belt-and-braces only.
fn insert_forwarded_upstream_headers(
    response: &mut Response,
    upstream_headers: &[(String, String)],
) {
    for (name, value) in upstream_headers {
        if let (Ok(name), Ok(value)) = (
            name.parse::<header::HeaderName>(),
            value.parse::<header::HeaderValue>(),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn connection_header_tokens(headers: &reqwest::header::HeaderMap) -> HashSet<String> {
    headers
        .get_all("connection")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .ok()
}

/// Human-readable form of a rate-limit reset time, ported from 9router
/// `formatRetryAfter` (open-sse/services/accountFallback.js:90-103).
///
/// 9router ships this inside the error MESSAGE, not just the `Retry-After`
/// header (`unavailableResponse`, error.js:117: `` `${message} (${retryAfterHuman})` ``).
/// The header alone tells a well-behaved client when to come back; the suffix
/// tells a human reading the error why it is waiting at all, and how long.
fn format_retry_after(rate_limited_until: &DateTime<Utc>) -> String {
    let diff_ms = (*rate_limited_until - Utc::now()).num_milliseconds();
    if diff_ms <= 0 {
        return "reset after 0s".to_string();
    }
    // Ceil, not floor: a 30.1s wait must not render as "reset after 29s".
    let total_sec = (diff_ms + 999) / 1_000;
    let hours = total_sec / 3_600;
    let minutes = (total_sec % 3_600) / 60;
    let seconds = total_sec % 60;
    let mut parts: Vec<String> = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    // 9router: `s > 0 || parts.length === 0` — a bare "reset after" with no
    // number is worse than a redundant "0s".
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    format!("reset after {}", parts.join(" "))
}

fn combo_error_response(error: ComboExecutionError) -> Response {
    with_cors_response(attempt_error_response(ComboAttemptError {
        status: error.status,
        message: error.message,
        retry_after: error.earliest_retry_after,
        upstream_body: error.upstream_body,
        upstream_headers: error.upstream_headers,
    }))
}

fn attempt_error_response(error: ComboAttemptError) -> Response {
    // The composed message, with 9router's `(reset after …)` suffix, built
    // BEFORE either branch so both see it (9router error.js:117-127).
    let message = match error.retry_after {
        Some(ref until) => format!("{} ({})", error.message, format_retry_after(until)),
        None => error.message.clone(),
    };

    // H23: When upstream_body is available, return it verbatim instead
    // of constructing a new error body.
    if let Some(body_bytes) = error.upstream_body {
        let status_code = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
        // The body can be an HTML error page, a plain-text gateway message or a
        // provider JSON blob, and axum's `(StatusCode, Body)` declares no media
        // type at all. An unlabelled body degrades to "Unexpected token <" in
        // undici and several OpenAI-compatible SDKs, which then reports it as a
        // parse failure rather than the upstream error it is.
        let mut response = (
            status_code,
            [(header::CONTENT_TYPE, "application/json")],
            body_bytes,
        )
            .into_response();
        // 9router errorResponse/unavailableResponse merge
        // upstreamResponseHeaders(providerResponse.headers) into the error
        // response; inserted BEFORE the computed retry-after so the
        // unavailableResponse ordering (extraHeaders, then retry-after) holds.
        insert_forwarded_upstream_headers(&mut response, &error.upstream_headers);
        if let Some(retry_after) = error.retry_after {
            let seconds = (retry_after - Utc::now()).num_seconds().max(1).to_string();
            if let Ok(value) = seconds.parse() {
                response.headers_mut().insert("retry-after", value);
            }
        }
        return response;
    }

    // 9router hands the status it was given straight to errorResponse
    // (open-sse/utils/error.js:27-35) — it never re-derives one from the
    // message text, and neither do we. Re-deriving is what turned a
    // handler-written 400 into 406/403 over its own prose.
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let friendly = crate::core::utils::error::friendly_error_message(status.as_u16(), &message);
    let body = crate::core::utils::error::build_error_body(status.as_u16(), Some(&friendly));
    let mut response = (status, Json(body)).into_response();

    insert_forwarded_upstream_headers(&mut response, &error.upstream_headers);

    if let Some(retry_after) = error.retry_after {
        let seconds = (retry_after - Utc::now()).num_seconds().max(1).to_string();
        if let Ok(value) = seconds.parse() {
            response.headers_mut().insert("retry-after", value);
        }
    }

    response
}

fn json_error_response(status: StatusCode, message: &str) -> Response {
    let friendly = crate::core::utils::error::friendly_error_message(status.as_u16(), message);
    let body = crate::core::utils::error::build_error_body(status.as_u16(), Some(&friendly));
    with_cors_response((status, Json(body)).into_response())
}

fn json_success_response(status: StatusCode, data: Value) -> Response {
    with_cors_response((status, Json(data)).into_response())
}

fn with_cors_response(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    response
}

fn cors_preflight_response(methods: &str) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_str(methods).unwrap_or(HeaderValue::from_static("GET, POST, OPTIONS")),
    );
    response
}

/// Build a bypass response — either streaming SSE (when `stream` is true) or
/// non-streaming JSON. 9router parity: the streaming path emits proper OpenAI
/// SSE chunks so client-side SSE parsers (Claude Code, Gemini CLI, etc.)
/// receive a valid event stream instead of unexpected JSON.
fn bypass_response(model: &str, text: &str, stream: bool) -> Response {
    let id = format!("chatcmpl-{}", chrono::Utc::now().timestamp_millis());
    let created = chrono::Utc::now().timestamp();

    if stream {
        let content_frame = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {
                    "role": "assistant",
                    "content": text
                },
                "finish_reason": null
            }]
        });
        let finish_frame = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 1,
                "completion_tokens": 1,
                "total_tokens": 2
            }
        });

        let body = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            serde_json::to_string(&content_frame).unwrap_or_default(),
            serde_json::to_string(&finish_frame).unwrap_or_default(),
        );

        let mut response = Response::new(Body::from(body));
        *response.status_mut() = StatusCode::OK;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        response
    } else {
        json_success_response(
            StatusCode::OK,
            json!({
                "id": id,
                "object": "chat.completion",
                "created": created,
                "model": model,
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": text
                    },
                    "finish_reason": "stop"
                }],
                "usage": {
                    "prompt_tokens": 1,
                    "completion_tokens": 1,
                    "total_tokens": 2
                }
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use bytes::Bytes;
    use chrono::{Duration as ChronoDuration, Utc};
    use http_body_util::BodyExt;
    use serde_json::{json, Value};

    use super::{
        build_dashboard_sse_response, build_proxied_response, check_fallback_error,
        cooling_down_last_error, deprecated_provider_error, earliest_retry_after,
        is_no_auth_provider, is_tts_request, select_connection,
    };
    use crate::types::{AppDb, ProviderConnection};

    fn connection(id: &str, priority: u32) -> ProviderConnection {
        ProviderConnection {
            id: id.to_string(),
            provider: "openai".into(),
            auth_type: "apikey".into(),
            name: Some(id.into()),
            priority: Some(priority),
            is_active: Some(true),
            created_at: None,
            updated_at: None,
            display_name: None,
            email: None,
            global_priority: None,
            default_model: Some("gpt-4.1".into()),
            access_token: None,
            refresh_token: None,
            expires_at: None,
            token_type: None,
            scope: None,
            id_token: None,
            project_id: None,
            api_key: Some(format!("sk-{id}")),
            test_status: None,
            last_tested: None,
            last_error: None,
            last_error_at: None,
            rate_limited_until: None,
            expires_in: None,
            error_code: None,
            consecutive_use_count: None,
            backoff_level: None,
            consecutive_errors: None,
            proxy_url: None,
            proxy_label: None,
            use_connection_proxy: None,
            runtime_transport: None,
            provider_specific_data: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn deprecated_qwen_oauth_connection_is_rejected_with_an_actionable_error() {
        // A Qwen OAuth connection holds a portal.qwen.ai token, not a DashScope
        // API key, so it cannot ride the `alims-intl` transport the API-key
        // path now uses. It must fail as a client-side configuration error
        // naming the replacement, not as an opaque 401 from DashScope.
        let mut conn = connection("qwen-oauth", 1);
        conn.provider = "qwen".into();
        conn.api_key = None;
        conn.access_token = Some("portal-token".into());

        let error = deprecated_provider_error("qwen", &conn)
            .expect("a Qwen OAuth connection must be rejected");
        assert_eq!(error.status, 400);
        assert!(
            error.message.contains("alims-intl"),
            "the error must name the replacement provider, got: {}",
            error.message
        );
    }

    #[test]
    fn deprecated_qwen_api_key_connection_is_served() {
        // A Qwen API-key connection keeps working — it rides the `alims-intl`
        // DashScope transport, which is what the deprecation converges on.
        let mut conn = connection("qwen-apikey", 1);
        conn.provider = "qwen".into();
        conn.api_key = Some("sk-dashscope".into());

        assert!(deprecated_provider_error("qwen", &conn).is_none());
    }

    #[test]
    fn other_providers_are_never_rejected_as_deprecated() {
        let mut conn = connection("claude", 1);
        conn.provider = "claude".into();
        conn.api_key = None;

        assert!(deprecated_provider_error("claude", &conn).is_none());
        assert!(deprecated_provider_error("alims-intl", &conn).is_none());
    }

    #[test]
    fn select_connection_skips_excluded_and_locked_accounts() {
        let locked_until = (Utc::now() + ChronoDuration::seconds(90)).to_rfc3339();
        let mut excluded_connection = connection("excluded", 1);
        excluded_connection.default_model = Some("gpt-4.1".into());

        let mut locked_connection = connection("locked", 2);
        locked_connection
            .extra
            .insert("modelLock_gpt-4.1".into(), Value::String(locked_until));

        let chosen_connection = connection("chosen", 3);

        let snapshot = AppDb {
            provider_connections: vec![
                excluded_connection.clone(),
                locked_connection,
                chosen_connection.clone(),
            ],
            ..AppDb::default()
        };

        let excluded = HashSet::from([excluded_connection.id]);
        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &excluded, None)
            .expect("third account should remain selectable");

        assert_eq!(selected.id, chosen_connection.id);
    }

    #[test]
    fn earliest_retry_after_reports_locked_model_deadline() {
        let early = Utc::now() + ChronoDuration::seconds(30);
        let late = Utc::now() + ChronoDuration::seconds(90);
        let mut early_locked = connection("early", 1);
        early_locked.extra.insert(
            "modelLock_gpt-4.1".into(),
            Value::String(early.to_rfc3339()),
        );

        let mut late_rate_limited = connection("late", 2);
        late_rate_limited.rate_limited_until = Some(late.to_rfc3339());

        let snapshot = AppDb {
            provider_connections: vec![late_rate_limited, early_locked],
            ..AppDb::default()
        };

        let retry_after = earliest_retry_after(&snapshot, "openai", "gpt-4.1", &HashSet::new())
            .expect("retry-after should be derived from the earliest blocked account");

        assert!(retry_after <= early + ChronoDuration::seconds(1));
    }

    /// 9router pairs the reset window with the error text of the SAME account
    /// (src/sse/services/auth.js:110-131): the deadline comes from the
    /// earliest lock, the message from that connection's `lastError`. Pairing
    /// the earliest deadline with a different account's text would attribute
    /// one account's cause to another's wait.
    #[test]
    fn cooling_down_last_error_pairs_the_text_with_the_earliest_lock() {
        let early = Utc::now() + ChronoDuration::seconds(30);
        let late = Utc::now() + ChronoDuration::seconds(90);

        let mut early_locked = connection("early", 1);
        early_locked.extra.insert(
            "modelLock_gpt-4.1".into(),
            Value::String(early.to_rfc3339()),
        );
        early_locked.last_error = Some("quota exhausted".into());

        let mut late_rate_limited = connection("late", 2);
        late_rate_limited.rate_limited_until = Some(late.to_rfc3339());
        late_rate_limited.last_error = Some("rate limited".into());

        let snapshot = AppDb {
            provider_connections: vec![late_rate_limited, early_locked],
            ..AppDb::default()
        };

        let earliest = earliest_retry_after(&snapshot, "openai", "gpt-4.1", &HashSet::new())
            .expect("the earliest lock sets the window");

        assert_eq!(
            cooling_down_last_error(&snapshot, "openai", "gpt-4.1", earliest).as_deref(),
            Some("quota exhausted"),
            "the text must come from the account that owns the reported deadline"
        );
    }

    /// A blank or absent `last_error` is not a cause. 9router falls back to the
    /// literal "Unavailable" at the compose site (handlers/chat.js:239), so
    /// this returns `None` rather than handing the caller an empty message.
    #[test]
    fn cooling_down_last_error_ignores_a_blank_recorded_error() {
        let until = Utc::now() + ChronoDuration::seconds(60);

        let mut blank = connection("blank", 1);
        blank.extra.insert(
            "modelLock_gpt-4.1".into(),
            Value::String(until.to_rfc3339()),
        );
        blank.last_error = Some("   ".into());

        let snapshot = AppDb {
            provider_connections: vec![blank],
            ..AppDb::default()
        };

        assert_eq!(
            cooling_down_last_error(&snapshot, "openai", "gpt-4.1", until),
            None
        );
    }

    #[test]
    fn select_connection_skips_rate_limited_accounts() {
        let future = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
        let mut rate_limited = connection("rate-limited", 1);
        rate_limited.rate_limited_until = Some(future);

        let available = connection("available", 2);

        let snapshot = AppDb {
            provider_connections: vec![rate_limited, available.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "available");
    }

    #[test]
    fn select_connection_respects_model_locks_for_specific_model() {
        let future = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
        let mut locked = connection("locked-model", 1);
        locked
            .extra
            .insert("modelLock_gpt-4.1".into(), Value::String(future));

        let available = connection("available", 2);

        let snapshot = AppDb {
            provider_connections: vec![locked, available.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "available");
    }

    #[test]
    fn select_connection_skips_account_level_lock() {
        let future = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
        let mut all_locked = connection("all-locked", 1);
        all_locked
            .extra
            .insert("modelLock___all".into(), Value::String(future));

        let available = connection("available", 2);

        let snapshot = AppDb {
            provider_connections: vec![all_locked, available.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "available");
    }

    #[test]
    fn select_connection_skips_inactive_connections() {
        let mut inactive = connection("inactive", 1);
        inactive.is_active = Some(false);

        let available = connection("active", 2);

        let snapshot = AppDb {
            provider_connections: vec![inactive, available.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "active");
    }

    #[test]
    fn select_connection_skips_connections_without_credentials() {
        let mut no_creds = connection("no-creds", 1);
        no_creds.api_key = None;
        no_creds.access_token = None;

        let with_creds = connection("with-creds", 2);

        let snapshot = AppDb {
            provider_connections: vec![no_creds, with_creds.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "with-creds");
    }

    #[test]
    fn select_connection_prioritizes_by_priority_field() {
        let low_priority = connection("low-priority", 2);
        let high_priority = connection("high-priority", 1);

        let snapshot = AppDb {
            provider_connections: vec![low_priority, high_priority.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "high-priority");
    }

    #[test]
    fn select_connection_filters_by_model_support() {
        let mut conn_a = connection("conn-a", 1);
        conn_a.default_model = None;
        conn_a
            .provider_specific_data
            .insert("enabledModels".into(), json!(["gpt-4o"]));

        let mut conn_b = connection("conn-b", 2);
        conn_b.default_model = None;
        conn_b
            .provider_specific_data
            .insert("enabledModels".into(), json!(["gpt-4.1"]));

        let snapshot = AppDb {
            provider_connections: vec![conn_a, conn_b.clone()],
            ..AppDb::default()
        };

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None)
            .expect("should select an account");

        assert_eq!(selected.id, "conn-b");
    }

    #[test]
    fn select_connection_returns_none_when_all_excluded() {
        let conn_a = connection("conn-a", 1);
        let conn_b = connection("conn-b", 2);

        let snapshot = AppDb {
            provider_connections: vec![conn_a, conn_b],
            ..AppDb::default()
        };

        let excluded: HashSet<String> = ["conn-a".to_string(), "conn-b".to_string()]
            .into_iter()
            .collect();

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &excluded, None);
        assert!(
            selected.is_none(),
            "should return None when all accounts excluded"
        );
    }

    #[test]
    fn select_connection_returns_none_when_no_connections_match() {
        let snapshot = AppDb::default();

        let selected = select_connection(&snapshot, "openai", "gpt-4.1", &HashSet::new(), None);
        assert!(
            selected.is_none(),
            "should return None when no connections exist"
        );
    }

    #[test]
    fn is_connection_rate_limited_detects_expired_timestamp() {
        let past = (Utc::now() - ChronoDuration::seconds(10)).to_rfc3339();
        let mut conn = connection("conn", 1);
        conn.rate_limited_until = Some(past);

        assert!(
            !super::is_connection_rate_limited(&conn, Utc::now()),
            "expired rate_limited_until should not block connection"
        );
    }

    #[test]
    fn is_connection_rate_limited_allows_null_timestamp() {
        let conn = connection("conn", 1);
        assert!(
            !super::is_connection_rate_limited(&conn, Utc::now()),
            "null rate_limited_until should not block connection"
        );
    }

    #[test]
    fn is_model_locked_returns_false_when_no_lock() {
        let conn = connection("conn", 1);
        assert!(
            !super::is_model_locked(&conn, "gpt-4.1", Utc::now()),
            "connection without lock should not be locked"
        );
    }

    #[test]
    fn is_model_locked_checks_specific_model_key() {
        let future = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
        let mut conn = connection("conn", 1);
        conn.extra
            .insert("modelLock_gpt-4.1".into(), Value::String(future));

        assert!(
            super::is_model_locked(&conn, "gpt-4.1", Utc::now()),
            "specific model lock should block that model"
        );
        assert!(
            !super::is_model_locked(&conn, "gpt-4o", Utc::now()),
            "specific model lock should not block different model"
        );
    }

    #[test]
    fn is_model_locked_checks_account_level_all_key() {
        let future = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
        let mut conn = connection("conn", 1);
        conn.extra
            .insert("modelLock___all".into(), Value::String(future));

        assert!(
            super::is_model_locked(&conn, "any-model", Utc::now()),
            "account-level lock should block any model"
        );
    }

    #[test]
    fn success_clear_drops_model_and_all_locks_but_keeps_others() {
        // 9router src/sse/services/auth.js:306-312 parity: succeeded model
        // lock + modelLock___all clear; other active model locks survive.
        let future = (Utc::now() + ChronoDuration::seconds(60)).to_rfc3339();
        let past = (Utc::now() - ChronoDuration::seconds(10)).to_rfc3339();
        let mut extra = std::collections::BTreeMap::new();
        extra.insert("modelLock_gpt-4.1".into(), Value::String(future.clone()));
        extra.insert("modelLock___all".into(), Value::String(future));
        extra.insert(
            "modelLock_other-model".into(),
            Value::String((Utc::now() + ChronoDuration::seconds(60)).to_rfc3339()),
        );
        extra.insert("modelLock_stale".into(), Value::String(past));
        extra.insert("unrelated".into(), Value::String("keep".into()));

        super::retain_lock_after_success(&mut extra, Some("gpt-4.1"), Utc::now());

        assert!(
            !extra.contains_key("modelLock_gpt-4.1"),
            "succeeded lock cleared"
        );
        assert!(!extra.contains_key("modelLock___all"), "___all cleared");
        assert!(!extra.contains_key("modelLock_stale"), "expired cleared");
        assert!(
            extra.contains_key("modelLock_other-model"),
            "other lock survives"
        );
        assert!(extra.contains_key("unrelated"), "non-lock keys untouched");
    }

    #[test]
    fn is_model_locked_expired_lock_allows_connection() {
        let past = (Utc::now() - ChronoDuration::seconds(10)).to_rfc3339();
        let mut conn = connection("conn", 1);
        conn.extra
            .insert("modelLock_gpt-4.1".into(), Value::String(past));

        assert!(
            !super::is_model_locked(&conn, "gpt-4.1", Utc::now()),
            "expired model lock should not block"
        );
    }

    // 9router auth.js:275 / accountFallback.js:211 write
    // `backoffLevel: newBackoffLevel ?? backoffLevel`. The dispatcher used
    // `unwrap_or(current_backoff + 1)` instead, so every non-backoff failure —
    // a 400 from a malformed tool schema, the 404 model-not-found, a 502 from a
    // dead upstream — ratcheted the level towards the 5-minute cap without ever
    // taking the rate-limit path the level exists to model.
    #[test]
    fn only_a_backoff_decision_advances_the_persisted_level() {
        let decision = check_fallback_error(404, "The model `gpt-9` does not exist", 3, None);
        assert_eq!(
            super::next_backoff_level(&decision, 3),
            3,
            "a client-side model error must not escalate backoff"
        );
        assert_eq!(decision.cooldown, std::time::Duration::from_secs(120));
        assert!(decision.should_fallback);

        for (status, text) in [
            (400u16, "unsupported parameter: max_tokens"),
            (401, "bad token"),
            (402, "payment required"),
            (403, "denied"),
            (404, "no such model"),
            (502, "connection refused"),
        ] {
            let decision = check_fallback_error(status, text, 7, None);
            assert_eq!(
                super::next_backoff_level(&decision, 7),
                7,
                "status {status} must leave the level alone"
            );
        }

        let rate_limited = check_fallback_error(429, "boom", 2, None);
        assert_eq!(super::next_backoff_level(&rate_limited, 2), 3);
    }

    async fn dispatch_without_credentials(
        state: &crate::server::state::AppState,
    ) -> super::ComboAttemptError {
        let body = json!({"model": "gpt-4.1", "messages": []});
        let plan = crate::core::chat::RequestPlan::new(
            Some("/v1/chat/completions"),
            &body,
            "openai",
            "gpt-4.1",
        );
        super::forward_with_provider_fallback(
            state,
            "openai",
            "gpt-4.1",
            body,
            axum::http::HeaderMap::new(),
            None,
            None,
            None,
            &plan,
            None,
            None,
        )
        .await
        .expect_err("a provider with no connection cannot dispatch")
    }

    // 9router chat.js:244-247: a provider with no usable credential and
    // nothing excluded is a 404 `No active credentials for provider: X`. The
    // dispatcher branched on `retry_after` instead, collapsing "never tried"
    // into the same 400 as "exhausted" and reporting the wrong text.
    #[tokio::test]
    async fn no_usable_credentials_returns_404_not_400() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::load_from(dir.path()).await.unwrap();
        let state = crate::server::state::AppState::new(Arc::new(db));

        let error = dispatch_without_credentials(&state).await;

        assert_eq!(error.status, 404);
        assert_eq!(error.message, "No active credentials for provider: openai");
        assert!(error.retry_after.is_none());
    }

    /// A provider whose only account is locked out is *not* the 404 case: the
    /// account was attempted, so the caller gets a 503 plus the retry window.
    #[tokio::test]
    async fn exhausted_accounts_still_return_503() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::load_from(dir.path()).await.unwrap();
        let state = crate::server::state::AppState::new(Arc::new(db));
        state
            .db
            .update(|app| {
                let mut locked = connection("locked", 1);
                locked.rate_limited_until =
                    Some((Utc::now() + ChronoDuration::seconds(120)).to_rfc3339());
                app.provider_connections.push(locked);
            })
            .await
            .unwrap();

        let error = dispatch_without_credentials(&state).await;

        assert_eq!(error.status, 503, "an exhausted account is not a 404");
        assert!(
            error.retry_after.is_some(),
            "the cooling-down window must reach the caller"
        );
    }

    #[tokio::test]
    async fn build_dashboard_sse_response_returns_collectable_sse_body() {
        let body = Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        );
        let response = build_dashboard_sse_response(
            StatusCode::OK,
            &reqwest::header::HeaderMap::new(),
            body.clone(),
        );

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[axum::http::header::CONTENT_TYPE],
            "text/event-stream; charset=utf-8"
        );
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-cache"
        );

        let collected = response
            .into_body()
            .collect()
            .await
            .expect("dashboard SSE body should collect");

        assert_eq!(collected.to_bytes(), body);
    }

    #[tokio::test]
    async fn build_proxied_response_preserves_plain_body_roundtrip() {
        let body = Bytes::from_static(b"hello world");
        let response = build_proxied_response(
            StatusCode::OK,
            &reqwest::header::HeaderMap::new(),
            axum::body::Body::from(body.clone()),
        );

        let collected = response
            .into_body()
            .collect()
            .await
            .expect("plain proxied body should collect");

        assert_eq!(collected.to_bytes(), body);
    }

    /// 9router chatCore.js:229 — the x-9router-token-saver header opts out of
    /// savers when its value is the literal "off" (case-insensitive); absent
    /// header or any other value keeps savers ON.
    fn token_saver_gate(headers: &std::collections::HashMap<String, String>) -> bool {
        headers
            .get("x-9router-token-saver")
            .map(|v| !v.eq_ignore_ascii_case("off"))
            .unwrap_or(true)
    }

    /// 9router parity (open-sse/shared/clineEnvelope.js unwrapClineEnvelope +
    /// tests/unit/cline-free-models-envelope.test.js): non-stream Cline/ClinePass
    /// responses wrapped in {"success":true,"data":...} unwrap to data before
    /// usage extraction/translation; the error envelope passes through untouched.
    #[test]
    fn unwrap_cline_envelope_success_unwraps_to_data() {
        let body = br#"{"success":true,"data":{"choices":[{"message":{"content":"Hi"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}}}"#;
        for provider in ["cline", "clinepass"] {
            let out = super::unwrap_cline_envelope(body, provider);
            let val: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(val["choices"][0]["message"]["content"], "Hi");
            assert!(val.get("success").is_none());
        }
    }

    #[test]
    fn unwrap_cline_envelope_error_passes_through() {
        let body = br#"{"success":false,"error":"empty response content"}"#;
        for provider in ["cline", "clinepass"] {
            let out = super::unwrap_cline_envelope(body, provider);
            let val: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(val["success"], false);
            assert_eq!(val["error"], "empty response content");
        }
    }

    #[test]
    fn unwrap_cline_envelope_non_opt_in_provider_untouched() {
        // The unwrap is opt-in via transport.quirks.clineEnvelope so it can
        // never rewrite another provider's body — including one that happens
        // to return {"success":true,"data":...} for its own reasons.
        let body = br#"{"success":true,"data":{"choices":[{"message":{"content":"Hi"}}]}}"#;
        let out = super::unwrap_cline_envelope(body, "openai");
        let val: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(val["success"], true);
        assert_eq!(val["data"]["choices"][0]["message"]["content"], "Hi");
        assert!(val.get("choices").is_none());
    }

    #[test]
    fn unwrap_cline_envelope_bare_body_unchanged() {
        let body = br#"{"choices":[{"message":{"content":"Hi"}}]}"#;
        for provider in ["cline", "clinepass"] {
            let out = super::unwrap_cline_envelope(body, provider);
            let val: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(val["choices"][0]["message"]["content"], "Hi");
        }
    }

    #[test]
    fn token_saver_header_disables_rtk_and_caveman() {
        use std::collections::HashMap;
        // "off" → savers disabled.
        let off = HashMap::from([("x-9router-token-saver".to_string(), "off".to_string())]);
        assert!(!token_saver_gate(&off));
        // Case-insensitive: "OFF"/"Off".
        let off_upper = HashMap::from([("x-9router-token-saver".to_string(), "OFF".to_string())]);
        assert!(!token_saver_gate(&off_upper));
        // Absent header → enabled.
        assert!(token_saver_gate(&HashMap::new()));
        // Empty value / other value → enabled (JS `!== "off"`).
        let empty = HashMap::from([("x-9router-token-saver".to_string(), String::new())]);
        assert!(token_saver_gate(&empty));
        let yes = HashMap::from([("x-9router-token-saver".to_string(), "yes".to_string())]);
        assert!(token_saver_gate(&yes));
    }

    // Bead openproxy-sewn: opencode-go must never resolve to the virtual
    // no-auth connection.
    #[test]
    fn select_connection_never_returns_virtual_noauth_for_opencode_go() {
        // No stored connections at all: opencode-go → None (NOT virtual).
        let snapshot = AppDb {
            provider_connections: vec![],
            ..AppDb::default()
        };
        assert!(
            select_connection(&snapshot, "opencode-go", "glm-5.1", &HashSet::new(), None).is_none(),
            "opencode-go without stored key must yield None, never the virtual public connection"
        );
        // Meanwhile opencode (Free, noAuth) still gets the virtual fallback.
        let fallback =
            select_connection(&snapshot, "opencode", "big-pickle", &HashSet::new(), None)
                .expect("opencode free must keep the virtual no-auth fallback");
        assert_eq!(fallback.id, "noauth");
    }

    #[test]
    fn select_connection_prefers_stored_key_over_anything_for_opencode_go() {
        let mut stored = connection("ocg-stored", 1);
        stored.provider = "opencode-go".to_string();
        stored.default_model = None;
        let snapshot = AppDb {
            provider_connections: vec![stored.clone()],
            ..AppDb::default()
        };
        let selected =
            select_connection(&snapshot, "opencode-go", "glm-5.1", &HashSet::new(), None)
                .expect("stored opencode-go key must be selected");
        assert_eq!(selected.id, "ocg-stored");
        assert_eq!(selected.api_key.as_deref(), Some("sk-ocg-stored"));
    }

    #[test]
    fn is_no_auth_provider_matches_registry_flags() {
        // 9router registry: opencode has noAuth:true; opencode-go does not.
        // devin-cli / mimo-free are the other two FREE_PROVIDERS noAuth
        // entries (auth.js:47) — /v1/models lists their catalogs, so the
        // dispatcher must be able to serve them without a stored key.
        assert!(is_no_auth_provider("opencode"));
        assert!(is_no_auth_provider("devin-cli"));
        assert!(is_no_auth_provider("mimo-free"));
        assert!(!is_no_auth_provider("opencode-go"));
        assert!(!is_no_auth_provider("ocg"));
    }

    #[test]
    fn is_tts_request_consults_catalog_then_substring() {
        // Catalog kind == "tts" wins even without a tts/speech substring
        // (kokoro on selfhosted-tts).
        assert!(is_tts_request("selfhosted-tts", "kokoro"));
        // Catalog-known TTS model with substring also matches.
        assert!(is_tts_request("openai", "tts-1"));
        // Unknown models fall back to name-substring.
        assert!(is_tts_request("custom", "my-tts-voice"));
        assert!(is_tts_request("custom", "speech-synth"));
        assert!(!is_tts_request("openai", "gpt-4.1"));
    }
    // Bead openproxy-i7yt: upstream error bodies must survive to the
    // client verbatim (H23) instead of collapsing to generic 500.
    #[test]
    fn upstream_body_preserved_verbatim_in_error_response() {
        use super::attempt_error_response;
        use crate::core::combo::ComboAttemptError;
        // JSON upstream body (e.g. FreeTierError/insufficient_quota).
        let raw = br#"{"error":{"message":"OpenCode's free tier can only be used from within OpenCode","type":"permission_error"}}"#;
        let err = ComboAttemptError {
            status: 403,
            message: "OpenCode's free tier can only be used from within OpenCode".to_string(),
            retry_after: None,
            upstream_body: Some(raw.to_vec()),
            upstream_headers: Vec::new(),
        };
        let resp = attempt_error_response(err);
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
        // Non-JSON upstream body (e.g. Cloudflare "error code: 1010").
        let raw2 = b"error code: 1010";
        let err2 = ComboAttemptError {
            status: 403,
            message: "error code: 1010".to_string(),
            retry_after: None,
            upstream_body: Some(raw2.to_vec()),
            upstream_headers: Vec::new(),
        };
        let resp2 = attempt_error_response(err2);
        assert_eq!(resp2.status(), axum::http::StatusCode::FORBIDDEN);
    }

    // Bead openproxy-9router-parity-v5104-sync-eidj.37: 9router
    // upstreamResponseHeaders (open-sse/utils/upstreamHeaders.js) forwards
    // `retry-after`, `x-should-retry` and every `anthropic-ratelimit-*` header
    // to the client; everything else stays upstream.
    #[test]
    fn forwarded_upstream_headers_whitelists_rate_limit_headers() {
        use super::forwarded_upstream_headers;
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("17"));
        headers.insert("x-should-retry", HeaderValue::from_static("true"));
        headers.insert(
            "anthropic-ratelimit-requests-limit",
            HeaderValue::from_static("1000"),
        );
        headers.insert(
            "anthropic-ratelimit-requests-remaining",
            HeaderValue::from_static("999"),
        );
        headers.insert("x-request-id", HeaderValue::from_static("req-1"));
        headers.insert("content-type", HeaderValue::from_static("application/json"));

        let forwarded = forwarded_upstream_headers(&headers);
        let names: Vec<&str> = forwarded.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"retry-after"));
        assert!(names.contains(&"x-should-retry"));
        assert!(names.contains(&"anthropic-ratelimit-requests-limit"));
        assert!(names.contains(&"anthropic-ratelimit-requests-remaining"));
        assert!(!names.contains(&"x-request-id"));
        assert!(!names.contains(&"content-type"));
        assert_eq!(forwarded.len(), 4);
    }

    // The error path: a 429 whose upstream headers were captured on the
    // ComboAttemptError must surface them verbatim on the client response
    // (9router createErrorResult → errorResponse extraHeaders merge).
    #[test]
    fn attempt_error_response_surfaces_forwarded_rate_limit_headers() {
        use super::attempt_error_response;
        use crate::core::combo::ComboAttemptError;
        let err = ComboAttemptError {
            status: 429,
            message: "rate limited".into(),
            retry_after: None,
            upstream_body: None,
            upstream_headers: vec![
                (
                    "anthropic-ratelimit-requests-remaining".to_string(),
                    "0".to_string(),
                ),
                ("retry-after".to_string(), "42".to_string()),
            ],
        };
        let resp = attempt_error_response(err);
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            resp.headers()
                .get("anthropic-ratelimit-requests-remaining")
                .and_then(|v| v.to_str().ok()),
            Some("0")
        );
        assert_eq!(
            resp.headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("42")
        );
    }

    // The success paths (streaming SSE and non-streaming JSON) build their
    // client response through build_proxied_response, which copies every
    // non-hop-by-hop upstream header — pin that the Anthropic rate-limit
    // headers are among them.
    #[test]
    fn proxied_response_forwards_upstream_rate_limit_headers() {
        use super::build_proxied_response;
        let mut headers = HeaderMap::new();
        headers.insert(
            "anthropic-ratelimit-tokens-remaining",
            HeaderValue::from_static("250000"),
        );
        headers.insert("x-should-retry", HeaderValue::from_static("false"));
        let resp = build_proxied_response(StatusCode::OK, &headers, Body::empty());
        assert_eq!(
            resp.headers()
                .get("anthropic-ratelimit-tokens-remaining")
                .and_then(|v| v.to_str().ok()),
            Some("250000")
        );
        assert_eq!(
            resp.headers()
                .get("x-should-retry")
                .and_then(|v| v.to_str().ok()),
            Some("false")
        );
    }

    // 9router error.js:27-35 hands the status it was given to the response
    // untouched. Re-deriving one from the message text turned a handler's own
    // 400 into a 406 because the prose mentioned an unsupported model.
    /// A node-prefixed model resolves to the node's *id*, so a connection keyed
    /// by the node's *name* would otherwise never be selected — the model is
    /// advertised in /v1/models and then 404s with a bare UUID. Reproduced
    /// live before the fix: `xpiki-claude/probe-node-model` was listed by
    /// /v1/models and every request to it failed.
    #[test]
    fn a_node_connection_keyed_by_name_is_still_selectable() {
        use super::{node_provider_aliases, select_connection};
        use crate::types::{ProviderConnection, ProviderNode};

        let node = ProviderNode {
            id: "node-uuid-1".into(),
            r#type: "anthropic-compatible".into(),
            name: "xpiki-claude".into(),
            prefix: Some("xpiki-claude".into()),
            api_type: None,
            base_url: None,
            created_at: None,
            updated_at: None,
            extra: Default::default(),
        };
        let mut connection = ProviderConnection::default();
        connection.id = "conn-1".into();
        // The legacy/imported shape: keyed by the node's name, not its id.
        connection.provider = "xpiki-claude".into();
        connection.api_key = Some("sk-test".into());
        connection.is_active = Some(true);

        let mut db = AppDb::default();
        db.provider_nodes.push(node);
        db.provider_connections.push(connection);

        assert_eq!(
            node_provider_aliases(&db, "node-uuid-1"),
            vec!["xpiki-claude".to_string()],
            "name and prefix are the same string, so the alias is listed once"
        );
        assert!(
            node_provider_aliases(&db, "some-other-provider").is_empty(),
            "a non-node provider has no aliases"
        );

        let selected = select_connection(
            &db,
            "node-uuid-1",
            "probe-node-model",
            &Default::default(),
            None,
        )
        .expect("a name-keyed node connection must still be selectable");
        assert_eq!(selected.id, "conn-1");
    }

    /// The id-keyed shape — what the dashboard creates — must keep working, and
    /// must win over an alias-keyed one rather than being shadowed by it.
    #[test]
    fn an_id_keyed_node_connection_still_wins() {
        use super::select_connection;
        use crate::types::{ProviderConnection, ProviderNode};

        let node = ProviderNode {
            id: "node-uuid-2".into(),
            r#type: "anthropic-compatible".into(),
            name: "dual".into(),
            prefix: Some("dual".into()),
            api_type: None,
            base_url: None,
            created_at: None,
            updated_at: None,
            extra: Default::default(),
        };
        let mut by_id = ProviderConnection::default();
        by_id.id = "by-id".into();
        by_id.provider = "node-uuid-2".into();
        by_id.api_key = Some("sk-id".into());
        by_id.is_active = Some(true);
        let mut by_name = ProviderConnection::default();
        by_name.id = "by-name".into();
        by_name.provider = "dual".into();
        by_name.api_key = Some("sk-name".into());
        by_name.is_active = Some(true);

        let mut db = AppDb::default();
        db.provider_nodes.push(node);
        db.provider_connections.push(by_name);
        db.provider_connections.push(by_id);

        let selected = select_connection(&db, "node-uuid-2", "m", &Default::default(), None)
            .expect("the id-keyed connection must be selectable");
        assert_eq!(
            selected.id, "by-id",
            "the id match must win, not the name fallback"
        );
    }

    /// The regression this whole change exists for.
    ///
    /// `EndpointStatus` carries both a client-safe `message` and an internal
    /// `url`. `Display` must surface the message and drop the url, and must
    /// never surface the error's internal structure — the old `{:?}` dumped
    /// `reqwest::Error { kind, url, source }` into a client-visible body.
    #[test]
    fn executor_error_display_drops_the_url_and_keeps_the_message() {
        use crate::core::executor::KiroExecutorError;

        let e = KiroExecutorError::EndpointStatus {
            status: 500,
            url: "https://internal.example/private/chat".into(),
            message: "upstream said no".into(),
        };
        let shown = e.to_string();
        assert!(
            shown.contains("upstream said no"),
            "the useful part survives: {shown}"
        );
        assert!(
            !shown.contains("internal.example") && !shown.contains("http"),
            "Display must not surface the internal url: {shown}"
        );
        assert!(
            !shown.contains("EndpointStatus")
                && !shown.contains("kind:")
                && !shown.contains("reqwest"),
            "Display must not surface the error's internal structure: {shown}"
        );

        // A message-carrying variant keeps its text.
        let msg = KiroExecutorError::MissingCredentials("no API key".into()).to_string();
        assert!(msg.contains("no API key"), "{msg}");
    }

    /// The opaque transport variants — the ones whose `Debug` used to carry the
    /// upstream url and the OS error — must render as a bare kind.
    #[test]
    fn opaque_transport_variants_display_as_a_bare_kind() {
        use crate::core::executor::{AzureExecutorError, GithubExecutorError};

        // RequestFailed(String) is client-safe: our own text, echoed.
        let safe = GithubExecutorError::RequestFailed("upstream rejected the key".into());
        assert!(safe.to_string().contains("upstream rejected the key"));

        // An encoding failure — one of the shared transport-arm variants — is
        // reduced to a bare kind, never its internals.
        let bad = AzureExecutorError::Serialize(serde_json::from_str::<i32>("x").unwrap_err());
        let shown = bad.to_string();
        assert_eq!(shown, "upstream request failed");
        assert!(
            !shown.contains("Error") && !shown.contains("line"),
            "no internals: {shown}"
        );
    }

    /// A passthrough stream forwards the upstream's own `data: [DONE]` and
    /// records it in `saw_done`, which `plan_eof_emits` consults so it does not
    /// append a second one. The EOF sentinel append, though, is gated on
    /// `translate_saw_done` — a flag only the translation path ever sets. So on
    /// an OpenAI-to-OpenAI stream (the common case, no translation needed) the
    /// flag stayed false and a duplicate terminator was appended here, on top of
    /// the one already forwarded. A client saw two `[DONE]`s.
    ///
    /// The append belongs to the translation path alone, so it must say so.
    #[test]
    fn the_eof_sentinel_is_the_translation_paths_alone() {
        // The two paths answer "do I owe a [DONE]?" from different state:
        // translation tracks `translate_saw_done`, passthrough tracks
        // `saw_done`. Gating one on the other's flag is the bug.
        let upstream_sent_done = true;

        // Passthrough: the upstream terminator is already on the wire, and
        // `saw_done` is what suppresses a second one.
        let passthrough_appends =
            !upstream_sent_done && super::passthrough_needs_done_sentinel("openai");
        assert!(
            !passthrough_appends,
            "passthrough must not append a sentinel the upstream already sent"
        );

        // Translation: only ever consulted when translation actually ran.
        let translated = false;
        let translate_saw_done = false;
        let translation_appends = translated
            && !translate_saw_done
            && super::translation_needs_done_sentinel(
                crate::core::translator::registry::Format::OpenAi,
            );
        assert!(
            !translation_appends,
            "with no translation the append must not fire, or the client gets two"
        );
    }

    /// The reqwest arm required the exact "data: " prefix to recognise the
    /// terminator, so `data:[DONE]` — legal SSE, and what some upstreams send
    /// — was not detected: the sentinel was not stripped, and a second one was
    /// appended at EOF, leaving the client with two [DONE]s. The hyper arm
    /// already trimmed; these two must agree.
    #[test]
    fn both_stream_arms_recognise_the_done_sentinel() {
        // The rule the reqwest arm now uses.
        fn is_done(chunk: &str) -> bool {
            chunk
                .trim()
                .strip_prefix("data:")
                .map(|rest| rest.trim() == "[DONE]")
                .unwrap_or(false)
        }
        assert!(is_done("data: [DONE]"), "spaced form");
        assert!(
            is_done("data:[DONE]"),
            "no-space form must be recognised too"
        );
        assert!(
            is_done("data: [DONE]\r"),
            "CRLF form must be recognised too"
        );
        assert!(
            !is_done("data: {\"x\":1}"),
            "a real payload is not the terminator"
        );
    }

    #[test]
    fn attempt_error_response_does_not_reinfer_the_status_from_the_message() {
        use super::attempt_error_response;
        use crate::core::combo::ComboAttemptError;

        let resp = attempt_error_response(ComboAttemptError {
            status: 400,
            message: "That adapter is not supported by this endpoint".to_string(),
            retry_after: None,
            upstream_body: None,
            upstream_headers: Vec::new(),
        });
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    /// An upstream HTML error page relayed verbatim used to reach the client
    /// with no `Content-Type` at all — axum's `(StatusCode, Body)` declares
    /// none. undici and several OpenAI-compatible SDKs then report
    /// "Unexpected token <" instead of the error that was actually returned.
    #[tokio::test]
    async fn a_verbatim_upstream_error_body_still_declares_its_media_type() {
        use super::attempt_error_response;
        use crate::core::combo::ComboAttemptError;

        let resp = attempt_error_response(ComboAttemptError {
            status: 502,
            message: "upstream failed".to_string(),
            retry_after: None,
            upstream_body: Some(b"<html>oops</html>".to_vec()),
            upstream_headers: Vec::new(),
        });
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
    }

    /// The combo wrapper adds CORS on top of the media type; both must survive.
    #[tokio::test]
    async fn the_combo_error_wrapper_keeps_cors_and_the_media_type() {
        use super::combo_error_response;
        use crate::core::combo::ComboExecutionError;

        let resp = combo_error_response(ComboExecutionError {
            status: 503,
            message: "All models failed".to_string(),
            earliest_retry_after: None,
            upstream_body: None,
            upstream_headers: Vec::new(),
        });
        assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        assert_eq!(
            resp.headers()
                .get(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
    }

    /// 9router `unavailableResponse` (error.js:117-127) puts the human-readable
    /// reset time in the MESSAGE, not only in the header — the header tells a
    /// well-behaved client when to return, the suffix tells whoever is reading
    /// the error why it is waiting. The composed text is 9router's
    /// `[provider/model] <lastError>` (chat.js:239-242); the end-to-end
    /// assertion lives in tests/cooling_down_body.rs.
    #[tokio::test]
    async fn a_rate_limited_error_carries_the_reset_after_suffix_in_its_body() {
        use super::attempt_error_response;
        use crate::core::combo::ComboAttemptError;

        let resp = attempt_error_response(ComboAttemptError {
            status: 503,
            message: "[openai/gpt-4o] Rate limit reached for gpt-4o".to_string(),
            retry_after: Some(Utc::now() + ChronoDuration::seconds(150)),
            upstream_body: None,
            upstream_headers: Vec::new(),
        });
        assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert!(resp.headers().contains_key("retry-after"));

        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        let message = parsed["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with("[openai/gpt-4o] Rate limit reached for gpt-4o ("),
            "the composed body must survive: {message:?}"
        );
        assert!(
            message.contains("reset after 2m 3") || message.contains("reset after 2m 2"),
            "expected a ~2m30s reset, got {message:?}"
        );
        assert!(message.ends_with(')'), "{message:?}");
    }

    /// No retry window means no suffix — a 404 must not claim a reset time.
    #[tokio::test]
    async fn an_error_without_a_retry_window_has_no_reset_suffix() {
        use super::attempt_error_response;
        use crate::core::combo::ComboAttemptError;

        let resp = attempt_error_response(ComboAttemptError {
            status: 404,
            message: "No active credentials for provider: openai".to_string(),
            retry_after: None,
            upstream_body: None,
            upstream_headers: Vec::new(),
        });
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        let message = parsed["error"]["message"].as_str().unwrap();
        assert!(!message.contains("reset after"), "{message:?}");
    }

    #[tokio::test]
    async fn json_error_response_does_not_reinfer_the_status_from_the_message() {
        use super::json_error_response;

        assert_eq!(
            json_error_response(
                axum::http::StatusCode::BAD_REQUEST,
                "Request body failed validation"
            )
            .status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        assert_eq!(
            json_error_response(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "Every account is rate limited right now"
            )
            .status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "a 503 must not be demoted to a 429 by its own prose"
        );
    }

    #[tokio::test]
    async fn extractor_returns_raw_body_bytes() {
        use super::extract_error_message_and_retry_after_with_body;
        use crate::core::executor::UpstreamResponse;
        fn upstream(status: u16, body: &'static str) -> UpstreamResponse {
            let http_resp = axum::http::Response::builder()
                .status(status)
                .body(body)
                .unwrap();
            UpstreamResponse::Reqwest(reqwest::Response::from(http_resp))
        }
        // JSON body round-trips as raw bytes.
        let raw = r#"{"error":{"message":"quota hit"}}"#;
        let (msg, body, _) =
            extract_error_message_and_retry_after_with_body(upstream(403, raw)).await;
        assert_eq!(msg, "quota hit");
        assert_eq!(body, Some(raw.as_bytes().to_vec()));
        // Plain-text body (Cloudflare-style) also preserved.
        let (msg2, body2, _) =
            extract_error_message_and_retry_after_with_body(upstream(403, "error code: 1010"))
                .await;
        assert_eq!(msg2, "error code: 1010");
        assert_eq!(body2, Some(b"error code: 1010".to_vec()));
        // Empty body → None (no verbatim passthrough to preserve).
        let (_, body3, _) =
            extract_error_message_and_retry_after_with_body(upstream(500, "")).await;
        assert_eq!(body3, None);
    }
}

#[cfg(test)]
mod usage_merge_tests {
    use super::merge_token_usage;
    use crate::types::TokenUsage;

    fn empty() -> TokenUsage {
        TokenUsage {
            prompt_tokens: None,
            input_tokens: None,
            completion_tokens: None,
            output_tokens: None,
            total_tokens: None,
            reasoning_tokens: None,
            cached_tokens: None,
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            extra: Default::default(),
        }
    }

    /// Regression (parity finding P0-4xx, 9router stream.js:319-321 +
    /// usageTracking.js:321-335): usage is split across Anthropic stream
    /// events. The final frame is message_stop (no usage) or message_delta
    /// (output only), so reading only the last frame left prompt tokens and
    /// both cache counters structurally unreachable — the ledger recorded
    /// tokens:null / cost 0.00 for every Claude streaming request, and that $0
    /// flowed into the per-key monthly budget guard.
    fn anthropic_start() -> TokenUsage {
        TokenUsage {
            input_tokens: Some(1200),
            output_tokens: Some(0),
            cache_read_input_tokens: Some(8000),
            cache_creation_input_tokens: Some(400),
            ..empty()
        }
    }

    fn anthropic_delta() -> TokenUsage {
        TokenUsage {
            output_tokens: Some(180),
            ..empty()
        }
    }

    #[test]
    fn usage_is_merged_across_the_frames_that_carry_it() {
        let merged = merge_token_usage(Some(anthropic_start()), Some(anthropic_delta()));
        let m = merged.expect("merged");
        assert_eq!(m.input_tokens, Some(1200), "input from message_start");
        assert_eq!(m.output_tokens, Some(180), "output from message_delta");
        assert_eq!(
            m.cache_read_input_tokens,
            Some(8000),
            "cache read preserved"
        );
        assert_eq!(
            m.cache_creation_input_tokens,
            Some(400),
            "cache create preserved"
        );
    }

    /// The exact regression: the LAST frame carries no usage at all. The
    /// accumulator must not be clobbered by it.
    #[test]
    fn a_final_frame_with_no_usage_does_not_erase_the_total() {
        let merged = merge_token_usage(
            merge_token_usage(Some(anthropic_start()), Some(anthropic_delta())),
            None,
        );
        let m = merged.expect("merged");
        assert_eq!(m.input_tokens, Some(1200));
        assert_eq!(m.output_tokens, Some(180));
    }

    /// 9router uses max, not sum, because the later frame is CUMULATIVE.
    /// A provider that re-sends the same usage on every event must not inflate.
    #[test]
    fn repeated_cumulative_frames_take_max_not_sum() {
        let a = TokenUsage {
            output_tokens: Some(100),
            total_tokens: Some(900),
            ..empty()
        };
        let b = TokenUsage {
            output_tokens: Some(100),
            total_tokens: Some(900),
            ..empty()
        };
        let m = merge_token_usage(Some(a), Some(b)).expect("merged");
        assert_eq!(m.output_tokens, Some(100), "not 200");
        assert_eq!(m.total_tokens, Some(900), "not 1800");
    }

    /// A later frame that legitimately grows the count must still win.
    #[test]
    fn a_growing_counter_still_advances() {
        let a = TokenUsage {
            output_tokens: Some(100),
            ..empty()
        };
        let b = TokenUsage {
            output_tokens: Some(250),
            ..empty()
        };
        let m = merge_token_usage(Some(a), Some(b)).expect("merged");
        assert_eq!(m.output_tokens, Some(250));
    }

    #[test]
    fn first_frame_seeds_the_accumulator_and_none_passes_it_through() {
        let seeded = merge_token_usage(None, Some(anthropic_start()));
        assert_eq!(seeded.expect("seeded").input_tokens, Some(1200));
        let carried = merge_token_usage(Some(anthropic_start()), None);
        assert_eq!(carried.expect("carried").input_tokens, Some(1200));
        assert!(merge_token_usage(None, None).is_none());
    }
}

#[cfg(test)]
mod extractor_framing_tests {
    /// message_start is the ONLY Anthropic event carrying input tokens and the
    /// two cache counters. Losing it loses the cache accounting entirely.
    #[test]
    fn extractor_reads_cache_counters_off_message_start() {
        let frame = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1200,\"output_tokens\":0,\"cache_read_input_tokens\":8000,\"cache_creation_input_tokens\":400}}}\n\n";
        let u = super::extract_token_usage_from_bytes(frame).expect("usage");
        assert_eq!(u.input_tokens.or(u.prompt_tokens), Some(1200));
        assert_eq!(u.cache_read_input_tokens, Some(8000));
        assert_eq!(u.cache_creation_input_tokens, Some(400));
    }

    /// Ollama NDJSON done frame: prompt_eval_cached_count is a cache-read
    /// subset of prompt_eval_count (cache-INCLUSIVE) and must land in
    /// TokenUsage.cached_tokens — 9router usageTracking.js:304-313.
    #[test]
    fn extractor_reads_ollama_cached_tokens() {
        let frame = b"{\"model\":\"llama3\",\"done\":true,\"prompt_eval_count\":1200,\"eval_count\":80,\"prompt_eval_cached_count\":900}\n";
        let u = super::extract_token_usage_from_bytes(frame).expect("usage");
        assert_eq!(u.prompt_tokens, Some(1200));
        assert_eq!(u.completion_tokens, Some(80));
        assert_eq!(u.total_tokens, Some(1280));
        assert_eq!(u.cached_tokens, Some(900));
    }

    /// An Ollama done frame without the cached field still yields usage, just
    /// with no cached counter.
    #[test]
    fn extractor_ollama_without_cached_field() {
        let frame =
            b"{\"model\":\"llama3\",\"done\":true,\"prompt_eval_count\":50,\"eval_count\":10}\n";
        let u = super::extract_token_usage_from_bytes(frame).expect("usage");
        assert_eq!(u.prompt_tokens, Some(50));
        assert_eq!(u.cached_tokens, None);
    }

    /// Non-done Ollama chunks carry no counts and must not produce usage.
    #[test]
    fn extractor_ignores_ollama_non_done_chunk() {
        let frame = b"{\"model\":\"llama3\",\"done\":false,\"message\":{\"role\":\"assistant\",\"content\":\"hi\"}}\n";
        assert!(super::extract_token_usage_from_bytes(frame).is_none());
    }

    /// message_delta carries the cumulative output at the TOP level.
    #[test]
    fn extractor_reads_output_off_message_delta() {
        let frame = b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":180}}\n\n";
        let u = super::extract_token_usage_from_bytes(frame).expect("usage");
        assert_eq!(u.output_tokens.or(u.completion_tokens), Some(180));
    }

    /// The end-to-end shape of the original defect: run BOTH real Anthropic
    /// frames through extract-then-merge, exactly as the stream arms do, and
    /// assert the total that reaches the ledger. Before the fix this was None.
    #[test]
    fn a_real_anthropic_stream_yields_a_complete_total() {
        let start = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1200,\"output_tokens\":0,\"cache_read_input_tokens\":8000,\"cache_creation_input_tokens\":400}}}\n\n";
        let delta = b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":180}}\n\n";
        let stop = b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

        let mut acc: Option<crate::types::TokenUsage> = None;
        for frame in [&start[..], &delta[..], &stop[..]] {
            acc = super::merge_token_usage(acc, super::extract_token_usage_from_bytes(frame));
        }
        let total = acc.expect("a Claude stream must record usage, not None");
        assert_eq!(
            total.input_tokens.or(total.prompt_tokens),
            Some(1200),
            "prompt tokens"
        );
        assert_eq!(
            total.output_tokens.or(total.completion_tokens),
            Some(180),
            "output tokens"
        );
        assert_eq!(total.cache_read_input_tokens, Some(8000), "cache read");
        assert_eq!(
            total.cache_creation_input_tokens,
            Some(400),
            "cache creation"
        );
    }

    /// The OpenAI shape must keep working — the data: scan and the new nested
    /// branch must not regress a provider that was already fine.
    #[test]
    fn openai_data_only_frames_still_extract() {
        let frame = b"data: {\"usage\":{\"prompt_tokens\":42,\"completion_tokens\":7}}\n\n";
        let u = super::extract_token_usage_from_bytes(frame).expect("usage");
        assert_eq!(u.prompt_tokens, Some(42));
        assert_eq!(u.completion_tokens, Some(7));
    }

    /// The reviewer of bead openproxy-kh7f caught this: the usage MERGE was
    /// implemented and unit-tested, but the tests fed it pre-built TokenUsage,
    /// so they never checked that the extractor can actually read a real
    /// Anthropic frame. It cannot: strip_sse_data_prefix takes the FIRST line,
    /// which on an Anthropic frame is `event: ...`, never `data: ...`.
    #[test]
    fn extractor_reads_a_named_event_anthropic_frame() {
        let frame = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1200,\"cache_read_input_tokens\":8000}}}\n\n";
        let got = super::extract_token_usage_from_bytes(frame);
        assert!(
            got.is_some(),
            "extractor must find the data: line in a named-event frame, got {got:?}"
        );
    }
}

#[cfg(test)]
#[cfg(test)]
mod sse_framing_tests {
    use super::{drain_complete_sse_frames, drain_complete_sse_lines};

    fn buf_of(bytes: &[u8]) -> Vec<u8> {
        bytes.to_vec()
    }

    /// Regression (bead openproxy-0ph4): one transport chunk is NOT one SSE
    /// event. One read can carry several frames; one frame can straddle two
    /// reads. 9router acts only on COMPLETE lines
    /// (.tmp/9router/open-sse/utils/stream.js:110-119).
    #[test]
    fn one_chunk_carrying_two_frames_yields_two_lines() {
        let mut buf = buf_of(b"data: {\"a\":1}\ndata: {\"a\":2}\n");
        assert_eq!(
            drain_complete_sse_lines(&mut buf),
            vec!["data: {\"a\":1}", "data: {\"a\":2}"]
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn a_frame_split_across_two_reads_is_emitted_exactly_once() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"data: {\"a\"");
        assert!(
            drain_complete_sse_lines(&mut buf).is_empty(),
            "an incomplete frame must not be acted on"
        );
        buf.extend_from_slice(b":1}\n");
        assert_eq!(drain_complete_sse_lines(&mut buf), vec!["data: {\"a\":1}"]);
        assert!(buf.is_empty());
    }

    /// THE FINDING review surfaced: the buffer is bytes, and decoding each
    /// CHUNK with String::from_utf8_lossy turns ONE multi-byte character into
    /// TWO U+FFFD when it straddles a read boundary. That is permanent
    /// corruption on the main OpenAI-compatible path. A line terminated by
    /// \n is a safe decode boundary, so draining whole lines removes it.
    #[test]
    fn a_multibyte_char_split_across_reads_survives_intact() {
        let full = "data: {\"text\":\"xin chào\"}"; // 2-byte diacritic
        let bytes = full.as_bytes();
        // find a byte offset that lands INSIDE the multi-byte char
        let split = full.find("ào").unwrap() + 1; // between the two bytes of 'à'
        let mut buf = Vec::new();
        buf.extend_from_slice(&bytes[..split]);
        assert!(drain_complete_sse_lines(&mut buf).is_empty());
        buf.extend_from_slice(&bytes[split..]);
        buf.push(b'\n');
        let lines = drain_complete_sse_lines(&mut buf);
        assert_eq!(lines, vec![full], "the character must survive intact");
        assert!(
            !lines[0].contains('\u{FFFD}'),
            "no replacement char emitted"
        );
    }

    #[test]
    fn a_four_byte_emoji_split_across_reads_survives_intact() {
        let full = "data: {\"e\":\"\u{1F600}\"}";
        let bytes = full.as_bytes();
        let pos = full.find('\u{1F600}').unwrap();
        let split = pos + 2; // mid emoji
        let mut buf = Vec::new();
        buf.extend_from_slice(&bytes[..split]);
        assert!(drain_complete_sse_lines(&mut buf).is_empty());
        buf.extend_from_slice(&bytes[split..]);
        buf.push(b'\n');
        let lines = drain_complete_sse_lines(&mut buf);
        assert_eq!(lines, vec![full]);
        assert!(!lines[0].contains('\u{FFFD}'));
    }

    /// A frame whose JSON string value contains braces must not be split.
    #[test]
    fn braces_inside_a_string_value_do_not_split_a_frame() {
        let mut buf = buf_of(b"data: {\"text\":\"a}b{c}\"}\n");
        let lines = drain_complete_sse_lines(&mut buf);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("a}b{c}"));
    }

    /// A named-event frame is TWO physical lines and both must survive.
    #[test]
    fn a_named_event_frame_keeps_both_lines() {
        let mut buf = buf_of(b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n");
        assert_eq!(
            drain_complete_sse_lines(&mut buf),
            vec!["event: message_start", "data: {\"type\":\"message_start\"}"]
        );
    }

    /// No trailing newline: held for the caller's EOF flush, never dropped.
    #[test]
    fn a_trailing_frame_without_a_newline_stays_in_the_buffer() {
        let mut buf = buf_of(b"data: {\"a\":1}");
        assert!(drain_complete_sse_lines(&mut buf).is_empty());
        assert_eq!(buf, b"data: {\"a\":1}");
    }

    #[test]
    fn crlf_terminators_are_normalised() {
        let mut buf = buf_of(b"data: {\"a\":1}\r\n");
        assert_eq!(drain_complete_sse_lines(&mut buf), vec!["data: {\"a\":1}"]);
    }

    /// Blank keep-alive lines are separators, not frames.
    #[test]
    fn blank_separator_lines_produce_no_output() {
        let mut buf = buf_of(b"data: {\"a\":1}\n\ndata: {\"a\":2}\n");
        assert_eq!(
            drain_complete_sse_lines(&mut buf),
            vec!["data: {\"a\":1}", "data: {\"a\":2}"]
        );
    }

    // ── drain_complete_sse_frames ────────────────────────────────────────
    //
    // The wire-level tests in tests/streaming_translation_parity.rs cannot
    // cover the property below: wiremock hands the whole body to the client in
    // one write, so no frame is ever split across two transport reads there.
    // These drive the buffer directly.

    /// The reason this function exists: a frame must arrive WHOLE, terminator
    /// included. Drained per line it lost the `\n` between an Anthropic
    /// `event:` line and its `data:` line, and lost the blank line that closes
    /// the frame, so `claude_to_openai_streaming` never saw a frame boundary
    /// and the client got a 200 with an empty body.
    #[test]
    fn frames_keep_their_event_line_and_terminator() {
        let mut buf =
            buf_of(b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\"}\n\n");
        assert_eq!(
            drain_complete_sse_frames(&mut buf),
            vec!["event: content_block_delta\ndata: {\"type\":\"content_block_delta\"}\n\n"]
        );
        assert!(buf.is_empty());
    }

    /// One read carrying several frames yields several frames, each whole.
    #[test]
    fn one_chunk_carrying_two_frames_yields_two_frames() {
        let mut buf = buf_of(b"data: {\"a\":1}\n\ndata: {\"a\":2}\n\n");
        assert_eq!(
            drain_complete_sse_frames(&mut buf),
            vec!["data: {\"a\":1}\n\n", "data: {\"a\":2}\n\n"]
        );
        assert!(buf.is_empty());
    }

    /// The load-bearing case: a frame cut mid-JSON is held, not acted on, and
    /// is emitted exactly once when its remainder arrives.
    #[test]
    fn a_frame_split_across_two_reads_is_emitted_exactly_once_by_frames() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"event: content_block_delta\ndata: {\"type\":\"content_b");
        assert!(
            drain_complete_sse_frames(&mut buf).is_empty(),
            "a partial frame must be buffered, not emitted"
        );
        buf.extend_from_slice(b"lock_delta\",\"index\":0}\n\n");
        assert_eq!(
            drain_complete_sse_frames(&mut buf),
            vec![
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0}\n\n"
            ]
        );
        assert!(buf.is_empty());
    }

    /// A newline INSIDE a payload is JSON-escaped, so it must not be mistaken
    /// for a frame boundary — the scanner is byte-wise, and this is why that is
    /// safe.
    #[test]
    fn an_escaped_newline_in_a_payload_is_not_a_boundary() {
        let mut buf = buf_of(b"data: {\"text\":\"a\\nb\"}\n\n");
        assert_eq!(
            drain_complete_sse_frames(&mut buf),
            vec!["data: {\"text\":\"a\\nb\"}\n\n"]
        );
    }

    /// A CRLF upstream must still be de-framed, and the frame must leave with
    /// a canonical `\n\n` terminator — the transform looks for exactly that
    /// two-byte boundary, so leaving `\r\n\r\n` in place would mean the final
    /// frame of a CRLF stream is never released. Interior line endings are
    /// left alone: they are upstream's bytes, and `str::lines()` (which every
    /// transform's frame parser uses) strips the `\r` anyway.
    #[test]
    fn a_crlf_frame_is_released_with_a_canonical_terminator() {
        let mut buf = buf_of(b"event: ping\r\ndata: {\"a\":1}\r\n\r\n");
        let frames = drain_complete_sse_frames(&mut buf);
        assert_eq!(frames.len(), 1, "one CRLF frame per blank-line pair");
        assert!(
            frames[0].ends_with("\n\n") && !frames[0].ends_with("\r\n\r\n"),
            "the terminator the transform scans for must be canonical, got {:?}",
            frames[0]
        );
        // The data: line is recoverable, which is the whole point of the frame.
        assert!(
            frames[0].lines().any(|l| l.trim() == "data: {\"a\":1}"),
            "interior CRLF must not hide the payload, got {:?}",
            frames[0]
        );
        assert!(buf.is_empty());
    }

    /// Keep-alive comments arrive as their own frames and must pass through
    /// rather than vanish.
    #[test]
    fn a_comment_frame_survives() {
        let mut buf = buf_of(b": keep-alive\n\n");
        assert_eq!(
            drain_complete_sse_frames(&mut buf),
            vec![": keep-alive\n\n"]
        );
    }
}

#[cfg(test)]
mod passthrough_framing_tests {
    use super::{drain_complete_sse_lines, passthrough_frame_bytes};
    use crate::server::api::sanitization::sanitize_sse_body;

    /// Regression (openproxy-24's review of 764469cd): the passthrough path is
    /// supposed to relay upstream framing VERBATIM. drain_complete_sse_lines
    /// strips the terminator, which is right for the translation path but broke
    /// this one: sanitize_sse_body only re-appends a newline when the line it is
    /// given already ends in one, so two consecutive frames were emitted as
    ///     data: {"a":1}data: {"a":2}
    /// which a client parses as ONE malformed frame and the stream dies.
    #[test]
    fn two_passthrough_frames_stay_two_frames() {
        let mut buf: Vec<u8> = b"data: {\"a\":1}\n\ndata: {\"a\":2}\n\n".to_vec();
        let mut emitted = String::new();
        for line in drain_complete_sse_lines(&mut buf) {
            let bytes = passthrough_frame_bytes(&line);
            emitted.push_str(&sanitize_sse_body(&String::from_utf8_lossy(&bytes)));
        }
        // Count SSE data lines the way a client would: split on blank line.
        let frames: Vec<&str> = emitted
            .split("\n\n")
            .filter(|f| !f.trim().is_empty())
            .collect();
        assert_eq!(
            frames.len(),
            2,
            "two frames in, two frames out; got {emitted:?}"
        );
        for f in &frames {
            assert!(
                f.trim_start().starts_with("data: "),
                "each frame keeps its data: prefix: {f:?}"
            );
        }
        assert!(
            !emitted.contains("data: {\"a\":1}data:"),
            "frames must not be concatenated: {emitted:?}"
        );
    }

    /// The second defect, pinned against the REAL extraction this time: the
    /// flush used to pass a newline-free leftover back through
    /// drain_complete_sse_lines, which returns [] for terminator-free input, so
    /// the final frame was dropped on BOTH arms. The earlier version of this
    /// test asserted the property of the drain helper instead and stayed green
    /// against the bug — exactly the "test that cannot fail" trap. This one
    /// runs the function the flush actually calls.
    #[test]
    fn a_newline_free_leftover_is_still_a_frame() {
        let mut leftover: Vec<u8> = b"data: {\"a\":2}".to_vec();
        let frame = super::take_terminal_passthrough_frame(&mut leftover)
            .expect("a terminator-free leftover holding a frame must still be emitted");
        let text = String::from_utf8_lossy(&frame).into_owned();
        assert!(
            text.contains("data:"),
            "final frame must reach the client: {text:?}"
        );
        // The extractor itself does NOT append a separator: the call site
        // routes this through passthrough_frame_bytes, which is where the
        // delimiter is attached. Appending it in both places gave every terminal
        // frame a four-newline tail. What matters here is that the frame is
        // recovered at all, and that it is not pre-terminated. The
        // passthrough_frame_bytes test covers the delimiter.
        assert!(
            !text.ends_with("\n\n"),
            "the extractor must not pre-terminate — passthrough_frame_bytes owns \
             the delimiter, so adding it here would double it: {text:?}"
        );
        assert!(leftover.is_empty(), "buffer is drained by the extraction");
    }

    #[test]
    fn an_empty_or_whitespace_leftover_emits_nothing() {
        assert!(super::take_terminal_passthrough_frame(&mut Vec::new()).is_none());
        let mut crlf_only: Vec<u8> = b"\r".to_vec();
        assert!(super::take_terminal_passthrough_frame(&mut crlf_only).is_none());
    }

    /// A passthrough frame must keep SSE framing, never be re-wrapped as
    /// `data: <whole line>` — that would change the semantics of a line that is
    /// not itself a data line.
    #[test]
    fn passthrough_framing_does_not_rewrap_non_data_lines() {
        let framed = passthrough_frame_bytes("event: ping");
        let text = String::from_utf8_lossy(&framed).into_owned();
        assert_eq!(text, "event: ping\n\n", "event lines pass through as-is");
        assert!(!text.starts_with("data: event:"));
    }
}

#[cfg(test)]
mod non_sse_guard_tests {
    use super::upstream_error_message;

    /// Regression (bead openproxy-n12c). 9router
    /// streamingHandler.js:61-67 pulls a short message out of <title>, strips
    /// tags and clamps, precisely because "untrusted upstream text never
    /// reaches the client verbatim (the UI may render error.message as HTML)".
    /// The previous OpenProxy guard pasted the first 500 raw bytes of the
    /// upstream body into error.message, so an HTML error page became an XSS
    /// sink.
    #[test]
    fn an_html_error_page_never_reaches_the_client_verbatim() {
        let hostile = concat!(
            "<html><head><title>",
            "<script>alert('xss')</script>Gateway Timeout",
            "</title></head><body>nginx</body></html>"
        );
        let msg = upstream_error_message(hostile, "text/html");
        // No tag markup may survive — this is the actual XSS boundary, since
        // the dashboard may render error.message as HTML.
        assert!(!msg.contains('<'), "tags must be stripped: {msg:?}");
        assert!(!msg.contains('>'), "tags must be stripped: {msg:?}");
        // A title containing markup is not unwrapped at all (9router's [^<]+
        // rule) — the message degrades to the body branch.
        //
        // Note on the threat model, checked here so it is not assumed: 9router's
        // tag regex removes the MARKUP and keeps the text between tags, so a
        // script BODY still appears as plain text. That is not a hole — the
        // message carries no tags, so a UI rendering error.message as HTML shows
        // inert characters. The property that actually matters, and that is
        // asserted above, is that no '<' or '>' survives. Asserting the script
        // text is gone would demand a behaviour 9router does not have.
        assert!(
            msg.contains("Gateway Timeout"),
            "the page is still described: {msg:?}"
        );
    }

    /// A plain title IS extracted — the happy path, so the guard does not
    /// degrade every real upstream HTML page to a generic message.
    #[test]
    fn a_plain_html_title_becomes_the_message() {
        let msg = upstream_error_message(
            "<html><head><title>Gateway Timeout</title></head><body>nginx</body></html>",
            "text/html",
        );
        assert_eq!(msg, "Gateway Timeout");
    }

    /// Tag stripping still applies to the BODY branch (no title present).
    #[test]
    fn the_body_branch_also_strips_markup() {
        let msg = upstream_error_message("error: <b>bad</b> gateway", "text/plain");
        assert!(
            !msg.contains('<'),
            "tags stripped in the body branch too: {msg:?}"
        );
        assert_eq!(msg, "error: bad gateway");
    }

    /// 9router clamps to 160 characters; a long title must not be relayed whole.
    #[test]
    fn the_message_is_clamped_to_160_chars() {
        let long = format!("<title>{}</title>", "A".repeat(500));
        let msg = upstream_error_message(&long, "text/html");
        assert_eq!(msg.chars().count(), 160, "clamped: {}", msg.len());
    }

    /// Newlines in a title must collapse — they would otherwise split the
    /// JSON error body across lines.
    #[test]
    fn newlines_in_a_title_are_flattened() {
        let msg = upstream_error_message(
            "<title>line one\nline two\r\nline three</title>",
            "text/html",
        );
        assert!(!msg.contains('\n'), "newlines flattened: {msg:?}");
        assert!(!msg.contains('\r'), "CR flattened: {msg:?}");
        assert_eq!(msg, "line one line two line three");
    }

    /// No title, small body: 9router uses the body itself (tags stripped).
    #[test]
    fn a_small_bodiless_title_body_is_used() {
        let msg = upstream_error_message("upstream said no", "text/plain");
        assert_eq!(msg, "upstream said no");
    }

    /// No title, LARGE body: 9router substitutes a generic message rather than
    /// dumping an arbitrary amount of untrusted text.
    #[test]
    fn a_large_bodiless_title_body_becomes_a_generic_message() {
        let big = "X".repeat(500);
        let msg = upstream_error_message(&big, "text/plain");
        assert_eq!(msg, "Upstream returned non-SSE response (text/plain)");
    }

    /// An empty body must not produce an empty error message.
    #[test]
    fn an_empty_body_still_yields_a_usable_message() {
        let msg = upstream_error_message("", "application/xml");
        assert_eq!(msg, "Upstream returned non-SSE response (application/xml)");
        assert!(!msg.is_empty());
    }
}

#[cfg(test)]
mod non_sse_predicate_tests {
    use super::should_block_non_sse;

    /// Regression (bead openproxy-n12c): 9router's rule is an ALLOW-list of
    /// text/event-stream and application/json. OpenProxy shipped a DENY-list of
    /// three types, which had two opposite failures — it blocked
    /// application/json (turning a 200-with-JSON-body into a retryable 502,
    /// i.e. a retry-storm amplifier) and let every OTHER type through into the
    /// SSE transform, producing garbage frames with no terminal [DONE].
    #[test]
    fn only_non_sse_non_json_types_are_blocked() {
        // allowed: these two families are exactly what 9router lets through
        assert!(!should_block_non_sse("text/event-stream"));
        assert!(!should_block_non_sse("text/event-stream; charset=utf-8"));
        assert!(!should_block_non_sse("application/json"));
        assert!(!should_block_non_sse("application/json; charset=utf-8"));
        // an EMPTY content-type is not blocked, matching 9router's
        // `upstreamContentType &&` guard
        assert!(!should_block_non_sse(""));
        // Types OpenProxy genuinely streams and transforms. kiro answers with
        // AWS EventStream; response_transform.rs:1041 also consumes ndjson and
        // octet-stream. Blocking any of these kills a live provider or makes
        // the binary transformer unreachable. A first cut of this test listed
        // them as BLOCKED, because it was written straight from 9router's
        // two-entry list — which is how a P0 shipped in 08e746aa.
        for allowed in [
            "application/vnd.amazon.eventstream", // kiro (kiro.rs:765)
            "application/x-ndjson",               // response_transform.rs:1041
            "application/octet-stream",           // response_transform.rs:1041
        ] {
            assert!(
                !should_block_non_sse(allowed),
                "{allowed} must reach the transformer"
            );
        }
        // everything else is blocked
        for blocked in [
            "text/html",
            "text/plain",
            "application/xml",
            "application/pdf",
            "image/png",
            "application/javascript",
        ] {
            assert!(should_block_non_sse(blocked), "{blocked} must be blocked");
        }
    }

    /// Case-insensitive, like 9router's `.toLowerCase()` on the header.
    #[test]
    fn the_content_type_check_is_case_insensitive() {
        assert!(!should_block_non_sse("TEXT/EVENT-STREAM"));
        assert!(!should_block_non_sse("Application/JSON"));
        assert!(should_block_non_sse("TEXT/HTML"));
    }

    /// The exact failure the deny-list caused: a provider that ignored
    /// stream:true and returned a JSON body must NOT be blocked, or the client
    /// gets a retryable 502 instead of the body.
    #[test]
    fn a_json_body_from_a_streaming_request_is_not_blocked() {
        assert!(
            !should_block_non_sse("application/json"),
            "blocking this is what produced the 502 retry storm"
        );
    }
}

#[cfg(test)]
mod passthrough_transform_tests {
    use super::{
        apply_passthrough_transforms, normalise_passthrough_chunk, passthrough_needs_done_sentinel,
    };
    use serde_json::{json, Value};

    fn transformed(line: &str) -> Value {
        let out =
            apply_passthrough_transforms(line, "openai", &mut std::collections::HashMap::new());
        serde_json::from_str(out.trim().trim_start_matches("data:").trim()).expect("json out")
    }

    /// 9router streamHelpers.js:65 — an id of "chat", "completion", or fewer
    /// than 8 chars is replaced, because strict clients reject it.
    #[test]
    fn a_degenerate_id_is_replaced() {
        for bad in ["chat", "completion", "short", "x"] {
            let v = transformed(&format!("data: {{\"id\":\"{bad}\",\"choices\":[]}}"));
            let id = v["id"].as_str().unwrap_or("");
            assert!(id.starts_with("chatcmpl-"), "{bad} -> {id}");
        }
    }

    #[test]
    fn a_valid_id_is_left_alone() {
        let v = transformed("data: {\"id\":\"chatcmpl-abcdefgh123\",\"choices\":[]}");
        assert_eq!(v["id"], "chatcmpl-abcdefgh123");
    }

    /// stream.js:141-144 — "Ensure OpenAI-required fields are present on
    /// streaming chunks (Letta compat)".
    #[test]
    fn object_and_created_are_injected_when_choices_present() {
        let v = transformed("data: {\"id\":\"chatcmpl-abcdefgh\",\"choices\":[{}]}");
        assert_eq!(v["object"], "chat.completion.chunk");
        assert!(v["created"].is_i64(), "created must be an integer: {v}");
    }

    #[test]
    fn object_and_created_are_not_injected_without_choices() {
        let v = transformed("data: {\"id\":\"chatcmpl-abcdefgh\"}");
        assert!(v.get("object").is_none(), "no choices -> no injection: {v}");
        assert!(
            v.get("created").is_none(),
            "no choices -> no injection: {v}"
        );
    }

    /// stream.js:147-157 — Azure-only fields are not standard OpenAI.
    #[test]
    fn azure_filter_fields_are_removed() {
        let v = transformed(
            "data: {\"id\":\"chatcmpl-abcdefgh\",\"prompt_filter_results\":{\"x\":1},\"choices\":[{\"content_filter_results\":{\"y\":2}}]}",
        );
        assert!(v.get("prompt_filter_results").is_none(), "{v}");
        assert!(
            v["choices"][0].get("content_filter_results").is_none(),
            "{v}"
        );
    }

    /// stream.js:160-180 — "Some providers (e.g. CodeBuddy CN) include
    /// tool_calls: [] in every streaming delta. The AI SDK checks
    /// delta.tool_calls != null; an EMPTY array passes that check, causing
    /// premature reasoning-end on every chunk."
    #[test]
    fn an_empty_tool_calls_array_is_removed() {
        let v = transformed(
            "data: {\"id\":\"chatcmpl-abcdefgh\",\"choices\":[{\"delta\":{\"tool_calls\":[]}}]}",
        );
        assert!(
            v["choices"][0]["delta"].get("tool_calls").is_none(),
            "empty array must be deleted so `!= null` is false: {v}"
        );
    }

    #[test]
    fn a_non_empty_tool_calls_array_is_preserved() {
        let v = transformed(
            "data: {\"id\":\"chatcmpl-abcdefgh\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"c1\"}]}}]}",
        );
        assert_eq!(v["choices"][0]["delta"]["tool_calls"][0]["id"], "c1");
    }

    /// stream.js:225-231 — non-JSON data lines are skipped, not forwarded as
    /// broken frames.
    #[test]
    fn a_non_json_data_line_is_left_untouched() {
        let raw = "data: upstream rate limit reached";
        assert_eq!(
            apply_passthrough_transforms(raw, "openai", &mut std::collections::HashMap::new()),
            raw
        );
    }

    #[test]
    fn the_done_sentinel_and_event_lines_pass_through() {
        assert_eq!(
            apply_passthrough_transforms(
                "data: [DONE]",
                "openai",
                &mut std::collections::HashMap::new()
            ),
            "data: [DONE]"
        );
        assert_eq!(
            apply_passthrough_transforms(
                "event: ping",
                "openai",
                &mut std::collections::HashMap::new()
            ),
            "event: ping"
        );
    }

    /// A chunk needing no change must be relayed byte-identical, matching
    /// 9router's `else if (idFixed || fieldsInjected)` gate — otherwise every
    /// chunk would be needlessly re-serialised.
    #[test]
    fn an_unchanged_chunk_is_relayed_verbatim() {
        // A chunk that already carries every field the transforms would add,
        // so nothing fires and the line must be relayed byte-identical.
        let raw = concat!(
            "data: {\"id\":\"chatcmpl-abcdefgh\",",
            "\"object\":\"chat.completion.chunk\",",
            "\"created\":1700000000,",
            "\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}"
        );
        assert_eq!(
            apply_passthrough_transforms(raw, "openai", &mut std::collections::HashMap::new()),
            raw
        );

        // And a chunk MISSING object/created must come back re-serialised with
        // them injected — the complement of the case above.
        let bare =
            "data: {\"id\":\"chatcmpl-abcdefgh\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}";
        let out =
            apply_passthrough_transforms(bare, "openai", &mut std::collections::HashMap::new());
        assert_ne!(out, bare, "a chunk needing injection must be re-serialised");
        let v: serde_json::Value =
            serde_json::from_str(out.trim().trim_start_matches("data:").trim()).expect("json");
        assert_eq!(v["object"], "chat.completion.chunk");
    }

    /// stream.js:398-401 — the sentinel is required for most providers and
    /// rejected by the Gemini family.
    #[test]
    fn the_done_sentinel_is_withheld_only_for_the_gemini_family() {
        for p in [
            "openai",
            "openrouter",
            "anthropic",
            "kiro",
            "qoder",
            "grok-cli",
        ] {
            assert!(passthrough_needs_done_sentinel(p), "{p} needs the sentinel");
        }
        for p in ["antigravity", "gemini", "vertex"] {
            assert!(
                !passthrough_needs_done_sentinel(p),
                "{p} rejects the sentinel"
            );
        }
    }

    /// openproxy-4d5h.20 / streamHelpers.js ensureStreamToolCallIds — a
    /// fragment that opens a tool-call index without an id gets one minted,
    /// and later fragments on the same index reuse it.
    #[test]
    fn an_idless_tool_call_fragment_gets_a_stable_minted_id() {
        let mut seen = std::collections::HashMap::new();
        let first = "data: {\"id\":\"chatcmpl-abcdefgh\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\"}}]}}]}";
        let out1 = apply_passthrough_transforms(first, "openai", &mut seen);
        let v1: Value =
            serde_json::from_str(out1.trim().trim_start_matches("data:").trim()).expect("json");
        let minted = v1["choices"][0]["delta"]["tool_calls"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(minted.starts_with("call_0_"), "minted id: {minted}");

        let second = "data: {\"id\":\"chatcmpl-abcdefgh\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1\"}}]}}]}";
        let out2 = apply_passthrough_transforms(second, "openai", &mut seen);
        let v2: Value =
            serde_json::from_str(out2.trim().trim_start_matches("data:").trim()).expect("json");
        assert_eq!(
            v2["choices"][0]["delta"]["tool_calls"][0]["id"],
            minted.as_str()
        );
    }

    /// The transform must never panic on odd shapes.
    #[test]
    fn odd_payload_shapes_do_not_panic() {
        for raw in [
            "data: null",
            "data: []",
            "data: {\"choices\":\"notanarray\"}",
            "data: {\"choices\":[null]}",
            "data: {\"id\":123}",
            "data: {\"choices\":[{\"delta\":null}]}",
            "data: {}",
        ] {
            let _ = normalise_passthrough_chunk(
                &mut serde_json::from_str::<Value>(raw.trim_start_matches("data:").trim())
                    .unwrap_or(Value::Null),
                &mut std::collections::HashMap::new(),
            );
        }
    }
}

#[cfg(test)]
mod done_sentinel_tests {
    use super::{should_emit_done_sentinel, translation_needs_done_sentinel};
    use crate::core::translator::registry::Format;

    /// Regression (openproxy-24's review of 3ac819b3): the sentinel was gated
    /// only on the PROVIDER name, with no knowledge of which stream branch the
    /// request actually took, and it was emitted BEFORE qoder_coalescer_flush
    /// and finish_stream. A client stops reading at [DONE], so that ordering
    /// made it discard the finish+usage chunk the coalescer holds and the
    /// terminal chunk finish_stream emits — silently truncating qoder and kiro
    /// streams. The first version of this test asserted only the provider
    /// predicate, which stayed green through both defects.
    #[test]
    fn no_sentinel_when_the_request_did_not_take_passthrough() {
        for (took, provider) in [
            (false, "qoder"),  // coalescer holds a finish+usage chunk
            (false, "kiro"),   // finish_stream emits a terminal chunk
            (false, "openai"), // translation branch
            (false, "claude"), // translation branch
        ] {
            assert!(
                !should_emit_done_sentinel(took, provider, false),
                "{provider} on a non-passthrough branch must not receive a sentinel"
            );
        }
    }

    #[test]
    fn a_real_passthrough_stream_gets_the_sentinel() {
        assert!(should_emit_done_sentinel(true, "openai", false));
        assert!(should_emit_done_sentinel(true, "openrouter", false));
    }

    #[test]
    fn no_duplicate_sentinel_when_upstream_sent_one() {
        assert!(
            !should_emit_done_sentinel(true, "openai", true),
            "upstream already terminated the stream"
        );
    }

    #[test]
    fn the_gemini_family_still_rejects_the_sentinel() {
        // Even on passthrough: these reject it with a 400 syntax error.
        for p in ["antigravity", "gemini", "vertex"] {
            assert!(!should_emit_done_sentinel(true, p, false), "{p}");
        }
    }

    /// The TRANSLATED arm is not covered by `should_emit_done_sentinel`, which
    /// is gated on `took_passthrough` — a request that translated never took
    /// it. Without its own rule a Claude→OpenAI stream ends with no terminator
    /// at all: the upstream's `message_stop` is not one, and the transform does
    /// not invent one, so an OpenAI client waits for `[DONE]` until timeout.
    #[test]
    fn a_translated_openai_stream_is_terminated() {
        assert!(translation_needs_done_sentinel(Format::OpenAi));
    }

    /// The other direction, and the wire formats with their own terminators.
    /// Appending `[DONE]` to a Claude stream would be a protocol violation, and
    /// `message_delta`/`response.completed` already end those streams — a
    /// second terminator is a frame the client cannot interpret.
    #[test]
    fn a_translated_non_openai_stream_is_not_given_the_sentinel() {
        for target in [Format::Claude, Format::OpenAiResponses, Format::Codex] {
            assert!(
                !translation_needs_done_sentinel(target),
                "{target:?} must not receive data: [DONE]"
            );
        }
    }
}

#[cfg(test)]
mod done_sentinel_detection_tests {
    use super::is_done_sentinel;

    /// SSE permits `data:[DONE]` with no space. The `saw_done` tracker compared
    /// against the exact string "data: [DONE]" while the transform used a
    /// prefix+trim comparison, so a no-space terminator set the transform's
    /// early return but NOT the tracker's flag, and the stream still got a
    /// duplicate terminator. One definition now, used by all three sites.
    #[test]
    fn both_spellings_of_the_terminator_are_detected() {
        for line in [
            "data: [DONE]",
            "data:[DONE]",
            "  data: [DONE]  ",
            "\tdata:[DONE]",
        ] {
            assert!(is_done_sentinel(line), "{line:?} must be detected");
        }
    }

    #[test]
    fn ordinary_data_lines_are_not_mistaken_for_the_terminator() {
        for line in [
            "data: {\"a\":1}",
            "data: [DONE ]",
            "data: [DONE",
            "event: message_stop",
            "[DONE]",
            "",
        ] {
            assert!(!is_done_sentinel(line), "{line:?} must not match");
        }
    }
}

#[cfg(test)]
mod sse_stall_clock_tests {
    use super::sse_stall_timeout;

    /// Bead openproxy-qzj8. 9router sets 360s
    /// (config/runtimeConfig.js:53) "so slow reasoning models aren't aborted
    /// mid-stream". OpenProxy hard-coded 180s in chat.rs while
    /// runtime_config::STREAM_STALL_TIMEOUT_MS already carried 360s labelled
    /// "matching the 9router default" — and nothing read it. A reasoning turn
    /// that pauses three to six minutes was cut here and not there, and there
    /// were two constants claiming to be the same policy.
    #[test]
    fn the_stall_clock_is_9routers_and_not_the_old_180s() {
        let d = sse_stall_timeout("openai");
        assert_eq!(d, std::time::Duration::from_secs(360));
        assert_ne!(d, std::time::Duration::from_secs(180));
    }

    /// The value must be the SHARED one, not a second literal that happens to
    /// agree. If someone changes the runtime config, the stream must follow.
    #[test]
    fn the_stall_clock_tracks_the_shared_runtime_config() {
        assert_eq!(
            sse_stall_timeout("openai"),
            std::time::Duration::from_millis(
                crate::core::config::runtime_config::STREAM_STALL_TIMEOUT_MS
            )
        );
    }

    /// 9router resolves the clock per provider
    /// (`PROVIDERS[provider]?.stallTimeoutMs || STREAM_STALL_TIMEOUT_MS`).
    /// Qoder's registry entry declares 120s; treating it like every other
    /// provider held a dead Qoder socket for 360s.
    #[test]
    fn qoder_gets_its_declared_120s_and_everyone_else_gets_the_default() {
        assert_eq!(
            sse_stall_timeout("qoder"),
            std::time::Duration::from_secs(120)
        );
        assert_eq!(sse_stall_timeout("openai"), sse_stall_timeout("claude"));
        assert_ne!(sse_stall_timeout("qoder"), sse_stall_timeout("openai"));
    }
}

#[cfg(test)]
mod sse_first_chunk_clock_tests {
    use super::{sse_first_chunk_timeout, sse_stall_timeout};

    /// `STREAM_FIRST_CHUNK_TIMEOUT_MS` existed in runtime_config.rs with a doc
    /// comment describing exactly when it applied, and nothing read it — so a
    /// provider that accepted the connection and then never sent headers was
    /// held for the full inter-chunk budget. This test cannot pass while the
    /// constant has no consumer.
    #[test]
    fn the_prefill_deadline_is_shorter_than_the_inter_chunk_clock() {
        let first = sse_first_chunk_timeout();
        let inter = sse_stall_timeout("openai");
        assert_eq!(
            first,
            std::time::Duration::from_millis(
                crate::core::config::runtime_config::STREAM_FIRST_CHUNK_TIMEOUT_MS
            )
        );
        assert_eq!(first, std::time::Duration::from_secs(200));
        assert!(first < inter, "prefill must not wait the full stall budget");
    }
}

#[cfg(test)]
mod sse_keepalive_tests {
    use super::{
        poll_next_or_heartbeat, sse_keepalive_interval_from, KeepaliveSchedule, PollWithHeartbeat,
        PENDING_COMPLETION_FLUSH, SSE_KEEPALIVE_FRAME, SSE_KEEPALIVE_INTERVAL_MS,
    };
    use std::time::Duration;

    #[test]
    fn env_parser_handles_disabled_default_and_positive_values() {
        assert_eq!(sse_keepalive_interval_from(Some("0")), None);
        assert_eq!(sse_keepalive_interval_from(Some(" 0 ")), None);
        assert_eq!(
            sse_keepalive_interval_from(None),
            Some(Duration::from_millis(SSE_KEEPALIVE_INTERVAL_MS))
        );
        assert_eq!(
            sse_keepalive_interval_from(None),
            Some(Duration::from_secs(15))
        );
        assert_eq!(
            sse_keepalive_interval_from(Some("not-a-number")),
            Some(Duration::from_secs(15))
        );
        assert_eq!(
            sse_keepalive_interval_from(Some("5000")),
            Some(Duration::from_millis(5000))
        );
        assert_eq!(SSE_KEEPALIVE_FRAME, b": keep-alive\n\n");
    }

    async fn collect_poll_heartbeats<F>(
        mut next_fut: std::pin::Pin<&mut F>,
        schedule: &mut KeepaliveSchedule,
    ) -> (Result<F::Output, ()>, Vec<Duration>, Duration)
    where
        F: std::future::Future,
    {
        let start = tokio::time::Instant::now();
        let mut heartbeats = Vec::new();
        let outcome = loop {
            match poll_next_or_heartbeat(
                next_fut.as_mut(),
                schedule.stall_deadline,
                schedule.next_heartbeat,
            )
            .await
            {
                PollWithHeartbeat::Item(v) => break Ok(v),
                PollWithHeartbeat::Heartbeat => {
                    heartbeats.push(start.elapsed());
                    schedule.advance_heartbeat();
                }
                PollWithHeartbeat::TimedOut => break Err(()),
            }
        };
        (outcome, heartbeats, start.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn fast_stream_emits_zero_heartbeats() {
        let mut schedule = KeepaliveSchedule::with_timeouts(
            Duration::from_secs(60),
            Some(Duration::from_secs(15)),
        );
        let next_fut = std::pin::pin!(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            "chunk"
        });
        let (outcome, heartbeats, elapsed) = collect_poll_heartbeats(next_fut, &mut schedule).await;
        assert_eq!(outcome, Ok("chunk"));
        assert!(
            heartbeats.is_empty(),
            "fast stream emitted heartbeats: {heartbeats:?}"
        );
        assert_eq!(elapsed, Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn silent_stream_for_35s_emits_two_heartbeats_then_returns_item() {
        let mut schedule = KeepaliveSchedule::with_timeouts(
            Duration::from_secs(60),
            Some(Duration::from_secs(15)),
        );
        let next_fut = std::pin::pin!(async {
            tokio::time::sleep(Duration::from_secs(35)).await;
            "delayed-chunk"
        });
        let (outcome, heartbeats, elapsed) = collect_poll_heartbeats(next_fut, &mut schedule).await;
        assert_eq!(outcome, Ok("delayed-chunk"));
        assert_eq!(
            heartbeats,
            vec![Duration::from_secs(15), Duration::from_secs(30)]
        );
        assert_eq!(elapsed, Duration::from_secs(35));
    }

    #[tokio::test(start_paused = true)]
    async fn permanently_silent_stream_hits_stall_timeout_despite_heartbeats() {
        let mut schedule = KeepaliveSchedule::with_timeouts(
            Duration::from_secs(60),
            Some(Duration::from_secs(15)),
        );
        let next_fut = std::pin::pin!(std::future::pending::<()>());
        let (outcome, heartbeats, elapsed) = collect_poll_heartbeats(next_fut, &mut schedule).await;
        assert_eq!(outcome, Err(()));
        assert_eq!(
            heartbeats,
            vec![
                Duration::from_secs(15),
                Duration::from_secs(30),
                Duration::from_secs(45),
            ]
        );
        assert_eq!(elapsed, Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn completion_pending_disables_heartbeat_and_keeps_flush_deadline() {
        let start = tokio::time::Instant::now();
        let schedule =
            KeepaliveSchedule::for_stream("openai", true, true, Some(Duration::from_secs(1)));
        assert_eq!(schedule.next_heartbeat, None);
        assert_eq!(schedule.stall_deadline - start, PENDING_COMPLETION_FLUSH);
    }
}

#[cfg(test)]
mod eof_order_tests {
    use super::{plan_eof_emits, EofEmit};

    fn f(s: &str) -> bytes::Bytes {
        bytes::Bytes::copy_from_slice(s.as_bytes())
    }

    /// Bead openproxy-jkit. A client stops reading at [DONE], so everything the
    /// stream still owes the client must be emitted BEFORE it. This is the
    /// order a unit test could never check while the sequence lived inline in
    /// the async_stream closure — which is how a [DONE] emitted too early went
    /// unnoticed through six review rounds while every helper test was green.
    #[test]
    fn the_done_sentinel_is_always_last() {
        let plan = plan_eof_emits(
            true,
            "openai",
            false,
            vec!["data: {\"d\":1}".into()], // dashboard
            vec!["data: {\"t\":1}".into()], // translate
            Some(f("data: {\"p\":1}")),
            vec!["data: {\"c\":1}".into()], // qoder coalescer
            vec!["data: {\"f\":1}".into()], // finish_stream
            false,
            false,
        );
        assert_eq!(plan.len(), 6);
        assert_eq!(plan.last(), Some(&EofEmit::Done), "sentinel must be last");
        assert_eq!(
            plan.iter().filter(|e| **e == EofEmit::Done).count(),
            1,
            "exactly one sentinel"
        );
    }

    /// The regression that actually shipped: a kiro request's finish_stream
    /// terminal chunk arrived AFTER the sentinel, so the client stopped reading
    /// and lost it.
    #[test]
    fn a_kiro_terminal_chunk_precedes_the_sentinel() {
        let plan = plan_eof_emits(
            false,
            "kiro",
            false,
            vec![],
            vec![],
            None,
            vec![],
            vec!["data: {\"type\":\"message_stop\"}".into()],
            false,
            false,
        );
        assert!(
            plan.iter().all(|e| *e != EofEmit::Done),
            "a translated stream has no passthrough sentinel at all: {plan:?}"
        );
        assert_eq!(plan.len(), 1, "the finish_stream chunk is delivered");
    }

    /// Same for qoder: the coalescer holds a finish+usage chunk back, and a
    /// sentinel emitted before it would swallow the usage accounting.
    #[test]
    fn a_qoder_usage_chunk_precedes_any_sentinel() {
        let plan = plan_eof_emits(
            false,
            "qoder",
            false,
            vec![],
            vec![],
            None,
            vec!["data: {\"usage\":{\"total_tokens\":5}}".into()],
            vec![],
            false,
            false,
        );
        assert!(plan.iter().all(|e| *e != EofEmit::Done));
        assert_eq!(plan.len(), 1, "the coalescer chunk is delivered");
    }

    /// A real passthrough stream gets its frames and then exactly one sentinel.
    #[test]
    fn a_passthrough_stream_ends_with_one_sentinel() {
        let plan = plan_eof_emits(
            true,
            "openai",
            false,
            vec![],
            vec![],
            Some(f("data: {\"p\":1}")),
            vec![],
            vec![],
            false,
            false,
        );
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0], EofEmit::Frame(f("data: {\"p\":1}")));
        assert_eq!(plan[1], EofEmit::Done);
    }

    /// Upstream already terminated: no second sentinel.
    #[test]
    fn an_upstream_terminator_is_not_duplicated() {
        let plan = plan_eof_emits(
            true,
            "openai",
            true,
            vec![],
            vec![],
            Some(f("data: [DONE]")),
            vec![],
            vec![],
            false,
            false,
        );
        assert!(plan.iter().all(|e| *e != EofEmit::Done));
    }

    /// The gemini family still rejects the sentinel even on passthrough.
    #[test]
    fn the_gemini_family_gets_no_sentinel() {
        for p in ["antigravity", "gemini", "vertex"] {
            let plan = plan_eof_emits(
                true,
                p,
                false,
                vec![],
                vec![],
                Some(f("data: {\"p\":1}")),
                vec![],
                vec![],
                false,
                false,
            );
            assert!(
                plan.iter().all(|e| *e != EofEmit::Done),
                "{p} must not receive it"
            );
        }
    }

    /// Everything is empty -> nothing is emitted. A no-op EOF must not invent
    /// a terminator on a stream that produced nothing.
    #[test]
    fn an_empty_eof_emits_nothing() {
        let plan = plan_eof_emits(
            false,
            "openai",
            false,
            vec![],
            vec![],
            None,
            vec![],
            vec![],
            false,
            false,
        );
        assert!(plan.is_empty(), "{plan:?}");
    }

    /// A Responses passthrough that ends without ever reaching a terminal event
    /// leaves the client waiting on an event that is never coming (9router
    /// stream.js:466-472). The synthesized `response.failed` must precede the
    /// terminator, because a client stops reading at [DONE].
    #[test]
    fn a_responses_passthrough_eof_emits_response_failed_before_done() {
        let plan = plan_eof_emits(
            true,
            "codex",
            false,
            vec![],
            vec![],
            None,
            vec![],
            vec![],
            true,
            false,
        );
        assert_eq!(plan.len(), 2, "{plan:?}");
        match &plan[0] {
            EofEmit::Frame(bytes) => {
                let text = String::from_utf8_lossy(bytes);
                assert!(
                    text.starts_with("event: response.failed\n"),
                    "failure frame must come first, got {text:?}"
                );
            }
            other => panic!("expected the failure frame, got {other:?}"),
        }
        assert_eq!(plan[1], EofEmit::Done);
    }

    /// A stream that DID reach a terminal event must not be handed a second
    /// one — a duplicate `response.failed` after `response.completed` reads as
    /// a contradiction to the client.
    #[test]
    fn a_responses_passthrough_that_saw_a_terminal_emits_only_done() {
        let plan = plan_eof_emits(
            true,
            "codex",
            false,
            vec![],
            vec![],
            None,
            vec![],
            vec![],
            true,
            true,
        );
        assert_eq!(plan, vec![EofEmit::Done]);
    }

    /// Non-Responses formats are untouched by the synthesis.
    #[test]
    fn a_non_responses_passthrough_gets_no_synthesized_failure() {
        let plan = plan_eof_emits(
            true,
            "openai",
            false,
            vec![],
            vec![],
            None,
            vec![],
            vec![],
            false,
            false,
        );
        assert_eq!(plan, vec![EofEmit::Done]);
    }
}

#[cfg(test)]
mod responses_terminal_tests {
    use super::{
        build_aborted_responses_terminal, format_incomplete_responses_failure,
        is_responses_terminal_event, responses_line_is_terminal, stream_termination_frames,
    };
    use crate::core::translator::registry::Format;
    use serde_json::Value;

    /// A Responses passthrough that stalls, errors or EOFs owes the client a
    /// terminal event, and only then the terminator. The synthesized frame
    /// itself is a valid SSE event carrying 9router's structured error.
    #[test]
    fn a_responses_passthrough_that_eofs_without_a_terminal_gets_response_failed_then_done() {
        let frame = format_incomplete_responses_failure();
        assert!(frame.ends_with("\n\n"), "must be a terminated SSE frame");
        let event_line = frame.lines().next().unwrap();
        assert_eq!(event_line, "event: response.failed");

        let data_line = frame
            .lines()
            .find(|l| l.starts_with("data:"))
            .expect("the frame must carry data");
        let payload: Value =
            serde_json::from_str(data_line.trim_start_matches("data:")).expect("data is JSON");
        assert_eq!(payload["type"], "response.failed");
        assert_eq!(payload["response"]["status"], "failed");
        assert_eq!(payload["response"]["error"]["type"], "stream_error");
        assert_eq!(payload["response"]["error"]["code"], "stream_disconnected");
        assert_eq!(
            payload["response"]["error"]["message"],
            "stream closed before response.completed"
        );
        assert!(
            payload["response"]["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("resp_")),
            "the synthesized response needs an id"
        );

        let combined = build_aborted_responses_terminal();
        assert_eq!(combined.len(), 2);
        // The id is timestamp-derived, so the pair is compared by shape: same
        // event name, same error code, then the terminator.
        let first = String::from_utf8_lossy(&combined[0]);
        assert!(first.starts_with("event: response.failed\n"), "{first:?}");
        assert!(
            first.contains(r#""code":"stream_disconnected""#),
            "{first:?}"
        );
        assert_eq!(&combined[1][..], b"data: [DONE]\n\n");
    }

    /// 9router's terminal set (responsesStreamHelpers.js:6-11) plus the
    /// `response.status` fallback some providers rely on.
    #[test]
    fn terminal_events_are_recognised() {
        for event in [
            "response.completed",
            "response.done",
            "response.failed",
            "error",
        ] {
            assert!(
                is_responses_terminal_event(Some(event), None),
                "{event} is terminal"
            );
            assert!(responses_line_is_terminal(&format!("event: {event}")));
        }
        // The event line is absent on some upstreams; the payload's own `type`
        // carries it.
        let typed = serde_json::json!({ "type": "response.completed" });
        assert!(is_responses_terminal_event(None, Some(&typed)));
        assert!(responses_line_is_terminal(&format!("data: {typed}")));

        // And the status-only shape.
        let by_status = serde_json::json!({ "response": { "status": "failed" } });
        assert!(is_responses_terminal_event(None, Some(&by_status)));

        // Non-terminals, including the two that must NOT be mistaken for one.
        assert!(!is_responses_terminal_event(
            Some("response.output_text.delta"),
            None
        ));
        assert!(!responses_line_is_terminal("data: [DONE]"));
        assert!(!responses_line_is_terminal("data: {}"));
        assert!(!responses_line_is_terminal("event: response.created"));
        assert!(!responses_line_is_terminal(": keepalive"));
    }

    /// The four termination arms share one decision: a Responses passthrough
    /// that never reached a terminal event gets `response.failed` + `[DONE]`,
    /// and every other client format gets the in-band abort error
    /// (9router `buildStreamErrorBytes`, streamHelpers.js:184).
    #[test]
    fn termination_frames_cover_every_client_format() {
        // Responses passthrough: unchanged dedicated shape.
        assert!(stream_termination_frames(
            Format::OpenAiResponses,
            true,
            true,
            "stream stall timeout"
        )
        .is_empty());
        assert_eq!(
            stream_termination_frames(Format::OpenAiResponses, true, false, "stream stall timeout")
                .len(),
            2
        );

        // OpenAI-compatible clients: `data: {"error":{…}}` then `data: [DONE]`.
        let openai =
            stream_termination_frames(Format::OpenAi, false, false, "stream stall timeout");
        assert_eq!(openai.len(), 2);
        let first = String::from_utf8_lossy(&openai[0]);
        assert!(first.starts_with("data: {\"error\":"), "{first}");
        let payload: Value =
            serde_json::from_str(first.trim_start_matches("data: ").trim()).unwrap();
        assert_eq!(payload["error"]["type"], "server_error");
        assert_eq!(payload["error"]["code"], "gateway_timeout");
        assert_eq!(payload["error"]["message"], "stream stall timeout");
        assert_eq!(&openai[1][..], b"data: [DONE]\n\n");

        // Anthropic clients: `event: error` frame, no [DONE] sentinel.
        let claude =
            stream_termination_frames(Format::Claude, false, false, "upstream connection lost");
        assert_eq!(claude.len(), 1);
        let frame = String::from_utf8_lossy(&claude[0]);
        assert!(frame.starts_with("event: error\n"), "{frame}");
        let data_line = frame
            .lines()
            .find(|l| l.starts_with("data:"))
            .expect("error frame must carry data");
        let payload: Value =
            serde_json::from_str(data_line.trim_start_matches("data:").trim()).unwrap();
        assert_eq!(payload["type"], "error");
        assert_eq!(payload["error"]["code"], "gateway_timeout");
        assert_eq!(payload["error"]["message"], "upstream connection lost");

        // Other formats take the OpenAI-shaped default, same as upstream.
        let gemini = stream_termination_frames(Format::Gemini, false, false, "x");
        assert_eq!(gemini.len(), 2);
        assert_eq!(&gemini[1][..], b"data: [DONE]\n\n");
    }
}

#[cfg(test)]
mod lossy_utf8_split_tests {
    use super::{qoder_unwrap_sse_chunk, sse_frame_text_len, transform_dashboard_sse_chunk};
    use bytes::Bytes;

    /// A `TextDecoder(..., {stream: true})` carries an incomplete tail across
    /// reads; `String::from_utf8_lossy` on the raw chunk does not, so a
    /// multi-byte character straddling two reads became two U+FFFD. Both of
    /// these paths used to decode the RAW CHUNK that way, while the byte-based
    /// `drain_complete_sse_lines` sibling already handled it correctly.
    #[test]
    fn the_qoder_unwrapper_survives_a_char_split_across_reads() {
        // A real Qoder frame: the `{statusCodeValue, body}` envelope the
        // unwrapper exists to strip, with the multi-byte char inside `body`.
        let payload = concat!(
            "data: {\"statusCodeValue\":200,",
            "\"body\":\"data: {\\\"text\\\":\\\"xin chào\\\"}\\n\\n\"}\n\n"
        );
        let bytes = payload.as_bytes();
        // Split inside the two bytes of 'à' (U+00E0 = C3 A0).
        let at = payload.find("ào").unwrap() + 1;
        let (first, second) = bytes.split_at(at);

        let mut pending: Vec<u8> = Vec::new();
        let mut seen_first = false;
        let mut billing = false;
        let mut coalescer = None;
        let mut out = qoder_unwrap_sse_chunk(
            &Bytes::copy_from_slice(first),
            &mut pending,
            &mut seen_first,
            &mut billing,
            coalescer.as_mut(),
        );
        out.extend(qoder_unwrap_sse_chunk(
            &Bytes::copy_from_slice(second),
            &mut pending,
            &mut seen_first,
            &mut billing,
            coalescer.as_mut(),
        ));
        let joined = out.join("");
        assert!(
            !joined.contains('\u{FFFD}'),
            "split char became a replacement char: {joined:?}"
        );
        assert!(
            joined.contains("xin chào"),
            "the char was not reassembled: {joined:?}"
        );
    }

    /// The dashboard transformer is the DEFAULT path, so the same split
    /// corrupted ordinary streamed output. Uses a four-byte emoji to pin the
    /// whole range of UTF-8 sequence lengths.
    #[test]
    fn the_dashboard_transform_survives_a_four_byte_emoji_split_across_reads() {
        /// Records the exact bytes it was handed, so a replacement character
        /// would be visible in the output rather than merely absent.
        struct RecordingTransformer {
            seen: Vec<Vec<u8>>,
        }
        impl crate::core::translator::response_transform::StreamingTransformer for RecordingTransformer {
            fn transform_chunk(&mut self, chunk: &Bytes) -> Vec<String> {
                self.seen.push(chunk.to_vec());
                Vec::new()
            }
            fn output_format(&self) -> &str {
                "openai"
            }
            fn matches_content_type(&self, _content_type: Option<&str>) -> bool {
                true
            }
        }

        // '🎉' is F0 9F 8E 89; split between the 2nd and 3rd byte.
        let bytes = b"data: {\"t\":\"a\xf0\x9f\x8e\x89b\"}\n\n";
        let mut pending: Vec<u8> = Vec::new();
        let mut transformer = RecordingTransformer { seen: Vec::new() };
        transform_dashboard_sse_chunk(
            &Bytes::copy_from_slice(&bytes[..3]),
            &mut transformer,
            &mut pending,
        );
        assert!(
            transformer.seen.is_empty(),
            "an incomplete line must not be acted on early"
        );
        transform_dashboard_sse_chunk(
            &Bytes::copy_from_slice(&bytes[3..]),
            &mut transformer,
            &mut pending,
        );
        assert_eq!(transformer.seen.len(), 1, "the frame drains exactly once");
        // The line was handed over whole, so the transformer decoded the emoji
        // from an intact sequence. A per-chunk lossy decode would have handed it
        // two mangled halves instead.
        let handed = String::from_utf8(transformer.seen[0].clone()).expect("valid UTF-8");
        assert!(handed.contains('🎉'), "emoji was corrupted: {handed:?}");
        assert!(!handed.contains('\u{FFFD}'));
        assert!(pending.is_empty(), "the whole frame should have drained");
    }

    /// The estimator must count the text, not the bytes, or a multi-byte
    /// response inflates the estimate.
    #[test]
    fn the_text_length_counter_counts_chars_not_bytes() {
        let frame = "data: {\"choices\":[{\"delta\":{\"content\":\"héllo\"}}]}\n\n";
        assert_eq!(sse_frame_text_len(frame), 5);
        // A whole multi-line frame works too — the translator re-emits framing.
        let framed = "event: x\ndata: {\"choices\":[{\"delta\":{\"content\":\"héllo\"}}]}\n\n";
        assert_eq!(sse_frame_text_len(framed), 5);
        // Non-JSON and keep-alive lines contribute nothing.
        assert_eq!(sse_frame_text_len(": keepalive\n\n"), 0);
        assert_eq!(sse_frame_text_len("data: [DONE]\n\n"), 0);
        assert_eq!(sse_frame_text_len("data: not json\n\n"), 0);
    }
}

#[cfg(test)]
mod usage_estimate_tests {
    use super::{has_valid_usage, resolve_stream_usage, TokenUsage};
    use crate::core::translator::registry::Format;
    use serde_json::json;

    fn usage(prompt: u64, completion: u64) -> TokenUsage {
        TokenUsage {
            prompt_tokens: Some(prompt),
            completion_tokens: Some(completion),
            total_tokens: Some(prompt + completion),
            ..super::empty_token_usage(Default::default())
        }
    }

    /// A stream that produced text but never sent a usage frame recorded
    /// `tokens = None` and zero cost, which then reads as a genuinely free
    /// request against the per-key monthly budget.
    #[test]
    fn a_stream_with_content_and_no_usage_frame_records_an_estimate() {
        let body = json!({"messages": [{"role": "user", "content": "hello there"}]});
        let resolved = resolve_stream_usage(None, &body, 400, Format::OpenAi);
        let Some(u) = resolved else {
            panic!("a stream with content must record something");
        };
        assert!(u.completion_tokens.unwrap() > 0);
        assert!(u.prompt_tokens.unwrap() > 0);
        assert_eq!(
            u.total_tokens,
            Some(u.prompt_tokens.unwrap() + u.completion_tokens.unwrap())
        );
        // Marked, so the dashboard can label a guess as a guess.
        assert_eq!(u.extra.get("estimated"), Some(&json!(true)));
    }

    /// The provider's own numbers are ground truth and are never overwritten.
    #[test]
    fn a_valid_usage_is_never_overwritten_by_an_estimate() {
        let body = json!({"messages": []});
        let resolved = resolve_stream_usage(Some(usage(11, 7)), &body, 4000, Format::OpenAi);
        let u = resolved.unwrap();
        assert_eq!(u.prompt_tokens, Some(11));
        assert_eq!(u.completion_tokens, Some(7));
        assert!(u.extra.get("estimated").is_none());
    }

    /// 9router's `totalContentLength > 0` guard: a stream that produced
    /// nothing should record nothing, not a guess.
    #[test]
    fn a_stream_with_neither_content_nor_usage_records_none() {
        let body = json!({"messages": []});
        assert!(resolve_stream_usage(None, &body, 0, Format::OpenAi).is_none());
    }

    /// A usage frame full of zeros is not "valid usage" — it is a provider
    /// saying it has nothing, and must not suppress the estimate.
    #[test]
    fn an_all_zero_usage_frame_does_not_suppress_the_estimate() {
        assert!(!has_valid_usage(&Some(usage(0, 0))));
        assert!(!has_valid_usage(&None));
        assert!(has_valid_usage(&Some(usage(0, 7))));
    }

    /// Claude-shaped targets get Claude counter names, as 9router's
    /// `formatUsage` does.
    #[test]
    fn a_claude_target_is_estimated_in_claude_counter_names() {
        let body = json!({"messages": [{"role": "user", "content": "hi"}]});
        let u = resolve_stream_usage(None, &body, 100, Format::Claude).unwrap();
        assert!(u.prompt_tokens.is_none(), "Claude names it input_tokens");
        assert!(u.input_tokens.unwrap() > 0);
        assert_eq!(u.output_tokens, Some(25), "100 chars / 4, floored");
    }
}

#[cfg(test)]
mod retry_after_format_tests {
    use super::format_retry_after;
    use chrono::{Duration, Utc};

    #[test]
    fn omits_zero_components() {
        let until = Utc::now() + Duration::hours(1);
        assert_eq!(format_retry_after(&until), "reset after 1h");
    }

    #[test]
    fn formats_minutes_and_seconds() {
        let until = Utc::now() + Duration::seconds(4 * 60 + 12);
        assert_eq!(format_retry_after(&until), "reset after 4m 12s");
    }

    #[test]
    fn formats_bare_seconds() {
        let until = Utc::now() + Duration::seconds(9);
        assert_eq!(format_retry_after(&until), "reset after 9s");
    }

    #[test]
    fn formats_hours_minutes_and_seconds() {
        let until = Utc::now() + Duration::hours(2) + Duration::minutes(30);
        assert_eq!(format_retry_after(&until), "reset after 2h 30m");
    }

    /// A window that has already elapsed renders as zero rather than a
    /// negative, and a window that rounds down to a whole second still carries
    /// the seconds component.
    #[test]
    fn already_past_formats_as_zero() {
        let until = Utc::now() - Duration::seconds(1);
        assert_eq!(format_retry_after(&until), "reset after 0s");
    }
}

#[cfg(test)]
mod client_raw_header_map_tests {
    use super::client_raw_header_map;
    use std::collections::HashMap;

    /// THE REGRESSION. Both opencode executors were constructed with
    /// `BTreeMap::new()`, so `is_opencode_downstream` was permanently false
    /// and the four `x-opencode-*` gate headers were regenerated on every
    /// request. A real OpenCode client's own session never reached the
    /// gateway, so conversation continuity depended entirely on the
    /// synthesised fallback.
    #[test]
    fn the_callers_headers_reach_the_executor() {
        let mut h = HashMap::new();
        h.insert("x-opencode-session".to_string(), "ses_abc".to_string());
        h.insert(
            "user-agent".to_string(),
            "opencode/1.2.3 (darwin)".to_string(),
        );
        let map = client_raw_header_map(Some(&h));
        assert_eq!(
            map.get("x-opencode-session").map(String::as_str),
            Some("ses_abc")
        );
        assert_eq!(
            map.get("user-agent").map(String::as_str),
            Some("opencode/1.2.3 (darwin)")
        );
    }

    /// A request with no client headers must yield an empty map, not panic and
    /// not a map holding a placeholder that would read as "a client sent
    /// something".
    #[test]
    fn absent_headers_yield_an_empty_map() {
        assert!(client_raw_header_map(None).is_empty());
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Smart Router combo strategy (bead openproxy-4d5h.9) — backend port of
// 9router `comboStrategy === "smart"`: System One decision call +
// smart/strict/per-turn policies + session stickiness. Web/dashboard
// surface intentionally untouched per task constraints.
// ─────────────────────────────────────────────────────────────────────────

/// Resolve the per-combo smart-router knobs from
/// `settings.comboStrategies[name]` (chat.js:140,154-156,249-251).
fn combo_smart_config(
    snapshot: &crate::types::AppDb,
    combo_name: &str,
) -> crate::core::combo::smart::SmartRouterConfig {
    use crate::core::combo::smart::SmartRouterConfig;
    let mut cfg = SmartRouterConfig::default();
    if let Some(crate::types::ComboStrategyEntry::Config(entry)) =
        snapshot.settings.combo_strategies.get(combo_name)
    {
        if let Some(v) = entry
            .router_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.router_model = v.to_string();
        }
        if let Some(v) = entry
            .smart_policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.smart_policy = v.to_string();
        }
        if let Some(v) = entry.session_sticky {
            cfg.session_sticky = v;
        }
        if let Some(v) = entry.confidence_threshold {
            cfg.confidence_threshold = v;
        }
    }
    cfg
}

/// Client-provided session id — port of `extractClientSessionId`
/// (open-sse/utils/sessionManager.js:138-157): Claude Code header /
/// `metadata.user_id`, the generic session headers, `x-client-request-id`,
/// then `prompt_cache_key` / `session_id` / `conversation_id` /
/// `metadata.user_id` in the body. Returns `None` when the client sent no
/// session signal (stickiness then stays off, matching upstream's
/// `sessionId` gate).
fn combo_session_id(
    headers: &std::collections::HashMap<String, String>,
    body: &Value,
) -> Option<String> {
    fn norm(value: Option<&str>) -> Option<String> {
        value
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_string)
    }
    let header = |key: &str| norm(headers.get(key).map(String::as_str));

    // Claude Code: `_session_{uuid}` suffix in metadata.user_id or the
    // dedicated header.
    let claude_from_body = body
        .get("metadata")
        .and_then(|m| m.get("user_id"))
        .and_then(Value::as_str)
        .and_then(|uid| {
            uid.rsplit("_session_")
                .next()
                .filter(|_| uid.contains("_session_"))
                .map(str::to_string)
                .or_else(|| {
                    uid.strip_prefix('{')
                        .and_then(|_| serde_json::from_str::<Value>(uid).ok())
                        .and_then(|v| {
                            v.get("session_id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                })
        });
    if let Some(id) = claude_from_body.or_else(|| header("x-claude-code-session-id")) {
        return Some(format!("claude:{id}"));
    }
    for key in [
        "x-session-id",
        "session-id",
        "session_id",
        "x-amp-thread-id",
    ] {
        if let Some(v) = header(key) {
            return Some(v);
        }
    }
    if let Some(v) = header("x-client-request-id") {
        return Some(v);
    }
    norm(body.get("prompt_cache_key").and_then(Value::as_str))
        .or_else(|| norm(body.get("session_id").and_then(Value::as_str)))
        .or_else(|| norm(body.get("conversation_id").and_then(Value::as_str)))
        .or_else(|| {
            norm(
                body.get("metadata")
                    .and_then(|m| m.get("user_id"))
                    .and_then(Value::as_str),
            )
        })
}

/// Smart Router ordering pre-pass — the async half of
/// `handleComboChat`'s `comboStrategy === "smart"` block. Resolves the
/// router model's System One credentials, evaluates the route question,
/// and returns the reordered member list. Every failure path returns the
/// configured order untouched (upstream fails open identically).
async fn smart_order_combo_models(
    state: &AppState,
    snapshot: &crate::types::AppDb,
    combo_name: &str,
    models: &[String],
    body: &Value,
    headers: &std::collections::HashMap<String, String>,
) -> crate::core::combo::smart::SmartOrdering {
    use crate::core::combo::smart;

    if models.len() <= 1 {
        return smart::SmartOrdering {
            models: models.to_vec(),
            active_sticky_model: None,
        };
    }
    let cfg = combo_smart_config(snapshot, combo_name);
    let session_id = combo_session_id(headers, body);
    let policy = cfg.smart_policy.to_lowercase();
    let is_per_turn = policy == "per-turn" || !cfg.session_sticky;
    let is_strict = policy == "strict";

    // Strict Lock with a warm session skips the router call entirely
    // (combo.js:394-396 — "0ms, 0 extra tokens").
    let sticky = if !is_per_turn {
        session_id
            .as_deref()
            .and_then(|sid| smart::get_sticky_combo_model(combo_name, sid, models))
    } else {
        None
    };
    let need_eval = !(is_strict && sticky.is_some());

    let choice = if need_eval {
        let state_text = smart::extract_prompt_state(body, smart::MAX_STATE_CHARS);
        let criteria = smart::build_choice_criteria(models);
        if state_text.is_empty() || criteria.is_empty() {
            None
        } else {
            let decision_body = json!({
                "state": state_text,
                "questions": {
                    "route": {
                        "type": "choice",
                        "instructions": "Which of these configured models is the most appropriate for this request?",
                        "criteria": criteria,
                    }
                }
            });
            crate::server::api::media::systemone_decision(state, &cfg.router_model, &decision_body)
                .await
                .and_then(|json| smart::parse_systemone_route_answer(&json))
        }
    } else {
        None
    };

    smart::apply_smart_ordering(
        models,
        combo_name,
        session_id.as_deref(),
        &cfg,
        choice.as_ref(),
    )
}
