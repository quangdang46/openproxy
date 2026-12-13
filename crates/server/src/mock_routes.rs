//! Simulation ("mock") mode routes + chat seam — OpenProxy extra,
//! no 9Router oracle. Engine/semantics live in
//! `openproxy_gateway::simulation` (see its module docs for the web
//! contract evidence). This module owns persistence (settings keys
//! `devMockAll` + `providerModes`) and HTTP shapes.
//!
//! ## Coordinator wiring (exact snippets)
//!
//! 1. Register the module and swap the status route (replacing the
//!    honest-but-inert `misc2_routes::mock_status_get`, which can
//!    then be deleted):
//! ```rust,ignore
//! pub mod mock_routes;
//! // in router():
//! .route("/api/mock/status", get(mock_routes::mock_status_get))
//! ```
//!
//! 2. Mode-only provider writes. `SimulationModeToggle` writes
//!    `PUT /api/providers/<connectionId|providerId> {mode}` and a
//!    mode-only write must not need a connection row, but
//!    `providers_routes::provider_put` 404s without one and ignores
//!    `mode`. Delegate at the top of `provider_put`, right after
//!    `let store = &state.store;`:
//! ```rust,ignore
//! if let Some(resp) = crate::mock_routes::mode_only_put(&state, &id, &body).await {
//!     return resp;
//! }
//! ```
//!    (`PATCH /api/settings {devMockAll}` from the providers page
//!    already persists through the generic settings handler — no
//!    change needed there.)
//!
//! 3. Chat seam. In `v1_post_chat` (lib.rs), after key-access
//!    enforcement and the `messages` shape check, BEFORE
//!    `resolve_chat_target` (mock must work with no credentials, so
//!    it cannot wait for credential resolution; key access still
//!    applies first):
//! ```rust,ignore
//! if let Some(resp) = mock_routes::simulated_chat_response(&state, &requested, &body) {
//!     return resp;
//! }
//! ```
//!    Returns `None` whenever the effective mode is `real`, so the
//!    disabled path is byte-for-byte the current behavior.
//!
//! 4. Messages/responses seams (round 5 worker J): the same gate in
//!    native shapes — `simulated_messages_response` in
//!    `v1_extra_routes::messages_post` (after key-access, before the
//!    chat pipeline) and `simulated_responses_response` in
//!    `lib.rs::v1_post_responses` (after key-access, before target
//!    resolution).
//!
//! Persistence: per-provider modes in settings `providerModes`
//! (`{providerId: "real"|"mock"}`), force-all in settings
//! `devMockAll` (web-written) or env `OPENPROXY_DEV_MOCK`.

use axum::{
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
};
use openproxy_gateway::simulation::{self, Mode, SimulationConfig};
use serde_json::{json, Map, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn load_config(state: &AppState) -> Result<SimulationConfig, Response> {
    let settings = state
        .store
        .get_settings()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    Ok(SimulationConfig::from_settings(
        &settings,
        simulation::env_force_all(),
    ))
}

/// `(id, alias)` pairs for every LLM provider in the embedded
/// catalog, plus any provider that has a connection row (custom
/// nodes etc.) so their toggle/badge has a status entry.
fn provider_universe(state: &AppState) -> Vec<(String, String)> {
    let mut universe: Vec<(String, String)> = Vec::new();
    if let Ok(Value::Array(entries)) =
        openproxy_core::constants::get_providers_by_kind_value(json!("llm"))
    {
        for entry in entries {
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                let alias = entry
                    .get("alias")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_string();
                universe.push((id.to_string(), alias));
            }
        }
    }
    if let Ok(connections) = state.store.get_provider_connections(None, None) {
        for conn in connections {
            if let Some(provider) = conn.get("provider").and_then(Value::as_str) {
                if !universe.iter().any(|(id, _)| id == provider) {
                    universe.push((provider.to_string(), provider.to_string()));
                }
            }
        }
    }
    universe
}

fn status_body(state: &AppState, config: &SimulationConfig) -> Value {
    simulation::status_json(&provider_universe(state), config)
}

/// GET /api/mock/status — real simulation status:
/// `{simulationEnabled: true, forcedAll, providers: {id:
/// {configured, effective, reason, simulationSupported}}}`.
/// `simulationEnabled` is true because the engine is compiled in
/// now; the web UI shows the Mock toggles and badges from
/// `effective`.
pub async fn mock_status_get(State(state): State<AppState>) -> Response {
    let config = match load_config(&state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let mut resp = Json(status_body(&state, &config)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Resolve a mode-write target to a provider id: an existing
/// connection id maps to its provider; otherwise the target is a
/// provider id/alias (no connection row required — the point of
/// mock mode is testing without credentials), or a provider that
/// already has connections / a configured mode. Unknown names are
/// rejected so a typo cannot create a phantom status entry.
fn resolve_mode_target(state: &AppState, target: &str) -> Result<String, Response> {
    if let Ok(Some(conn)) = state.store.get_provider_connection_by_id(target) {
        if let Some(provider) = conn.get("provider").and_then(Value::as_str) {
            return Ok(provider.to_string());
        }
    }
    let resolved = openproxy_core::constants::resolve_provider_id_value(json!(target))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| target.to_string());
    let known = provider_universe(state)
        .iter()
        .any(|(id, alias)| id == &resolved || alias == target);
    if known {
        return Ok(resolved);
    }
    // Already-configured providers stay writable (e.g. catalog
    // removal) so their mode can always be turned back off.
    if let Ok(settings) = state.store.get_settings() {
        let config = SimulationConfig::from_settings(&settings, false);
        if config.provider_modes.contains_key(&resolved)
            || config.provider_modes.contains_key(target)
        {
            return Ok(resolved);
        }
    }
    Err(err(
        StatusCode::NOT_FOUND,
        &format!("Unknown provider: {target}"),
    ))
}

/// Persist `providerModes[provider] = mode` (read-merge-write of
/// the map; `update_settings` merges top-level keys only).
fn persist_mode(state: &AppState, provider: &str, mode: Mode) -> Result<(), Response> {
    let settings = state
        .store
        .get_settings()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let mut modes: Map<String, Value> = settings
        .get(simulation::PROVIDER_MODES_KEY)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    modes.insert(provider.to_string(), json!(mode.as_str()));
    state
        .store
        .update_settings(&json!({ simulation::PROVIDER_MODES_KEY: Value::Object(modes) }))
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    Ok(())
}

/// Core of the mode-only `PUT /api/providers/<id> {mode}` write,
/// shared by [`provider_mode_put`] and [`mode_only_put`].
async fn apply_mode_write(state: &AppState, target: &str, body: &Value) -> Response {
    let Some(mode) = body
        .get("mode")
        .and_then(Value::as_str)
        .and_then(Mode::parse)
    else {
        return err(StatusCode::BAD_REQUEST, "mode must be \"real\" or \"mock\"");
    };
    let provider = match resolve_mode_target(state, target) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = persist_mode(state, &provider, mode) {
        return resp;
    }
    let config = match load_config(state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    Json(json!({
        "success": true,
        "provider": provider,
        "mode": mode.as_str(),
        "simulation": config.effective(&provider).to_json(),
        "forcedAll": config.forced_all(),
    }))
    .into_response()
}

/// PUT handler for a mode write (see module docs for registration;
/// normally reached via [`mode_only_put`] delegation from
/// `providers_routes::provider_put`).
pub async fn provider_mode_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    apply_mode_write(&state, &id, &body).await
}

/// Delegation hook for `providers_routes::provider_put`: handles
/// the body iff it is a mode-only write (`{mode}` and nothing
/// else, which is exactly what `SimulationModeToggle` sends);
/// returns `None` for ordinary connection updates so existing
/// behavior is unchanged.
pub async fn mode_only_put(state: &AppState, id: &str, body: &Value) -> Option<Response> {
    let obj = body.as_object()?;
    if obj.len() == 1 && obj.contains_key("mode") {
        Some(apply_mode_write(state, id, body).await)
    } else {
        None
    }
}

/// Which native wire shape a simulated response takes.
#[derive(Clone, Copy)]
enum SimulatedShape {
    Chat,
    Messages,
    Responses,
}

/// Shared simulation gate: `Some((provider, model))` iff the
/// requested model's provider is effectively in mock mode.
/// Provider resolution: the `provider/model` prefix, alias-resolved
/// to the catalog id modes are keyed by. A bare model/combo name
/// (no `/`) only simulates under force-all, where the whole name is
/// reported as the provider — force-all is the explicit dev switch
/// for "everything executes locally".
fn simulated_target(state: &AppState, requested: &str) -> Option<(String, String)> {
    let settings = state.store.get_settings().ok()?;
    let config = SimulationConfig::from_settings(&settings, simulation::env_force_all());
    // Fast path: nothing configured or forced -> real pipeline.
    if !config.forced_all() && config.provider_modes.is_empty() {
        return None;
    }
    let (prefix, model) = match requested.split_once('/') {
        Some((prefix, model)) if !prefix.is_empty() && !model.is_empty() => {
            (prefix.to_string(), model.to_string())
        }
        _ if config.forced_all() => (requested.to_string(), requested.to_string()),
        _ => return None,
    };
    let provider = openproxy_core::constants::resolve_provider_id_value(json!(prefix))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or(prefix);
    config.is_mock(&provider).then_some((provider, model))
}

fn simulated_response(
    state: &AppState,
    requested: &str,
    body: &Value,
    shape: SimulatedShape,
) -> Option<Response> {
    let (provider, model) = simulated_target(state, requested)?;
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let mut resp = if is_stream {
        let sse = match shape {
            SimulatedShape::Chat => simulation::simulate_chat_sse(&provider, &model, body, created),
            SimulatedShape::Messages => {
                simulation::simulate_anthropic_message_sse(&provider, &model, body, created)
            }
            SimulatedShape::Responses => {
                simulation::simulate_responses_sse(&provider, &model, body, created)
            }
        };
        let mut resp = (StatusCode::OK, sse).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        resp
    } else {
        Json(match shape {
            SimulatedShape::Chat => {
                simulation::simulate_chat_completion(&provider, &model, body, created)
            }
            SimulatedShape::Messages => {
                simulation::simulate_anthropic_message(&provider, &model, body, created)
            }
            SimulatedShape::Responses => {
                simulation::simulate_responses_object(&provider, &model, body, created)
            }
        })
        .into_response()
    };
    for (name, value) in simulation::simulated_headers(&provider) {
        if let Ok(value) = HeaderValue::from_str(&value) {
            resp.headers_mut().insert(name, value);
        }
    }
    Some(resp)
}

/// Chat pipeline seam: if the requested model's provider is
/// effectively in mock mode, return a deterministic simulated
/// completion (streaming SSE when `stream: true`) without touching
/// credentials or any upstream; otherwise `None` (zero behavior
/// change). Simulated responses carry `x-openproxy-simulated: true`
/// and the body's `simulated`/`simulation` markers.
pub fn simulated_chat_response(
    state: &AppState,
    requested: &str,
    body: &Value,
) -> Option<Response> {
    simulated_response(state, requested, body, SimulatedShape::Chat)
}

/// `/v1/messages` seam: same gate as [`simulated_chat_response`],
/// Anthropic Messages shape (message object / Messages SSE events).
/// Callers enforce key access first, exactly as chat does.
pub fn simulated_messages_response(
    state: &AppState,
    requested: &str,
    body: &Value,
) -> Option<Response> {
    simulated_response(state, requested, body, SimulatedShape::Messages)
}

/// `/v1/responses` seam: same gate as [`simulated_chat_response`],
/// OpenAI Responses shape (response object / Responses SSE events).
/// Callers enforce key access first, exactly as chat does.
pub fn simulated_responses_response(
    state: &AppState,
    requested: &str,
    body: &Value,
) -> Option<Response> {
    simulated_response(state, requested, body, SimulatedShape::Responses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn test_state() -> AppState {
        AppState {
            store: std::sync::Arc::new(
                openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap(),
            ),
            data_dir: None,
        }
    }

    async fn body_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn status_default_real_but_engine_enabled() {
        let state = test_state();
        let (status, v) = body_json(mock_status_get(State(state)).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["simulationEnabled"], json!(true));
        assert_eq!(v["forcedAll"], json!(false));
        // Catalog providers are present without any connection, so
        // the detail-page toggle renders pre-credentials.
        let openai = &v["providers"]["openai"];
        assert_eq!(openai["configured"], json!("real"));
        assert_eq!(openai["effective"], json!("real"));
        assert_eq!(openai["reason"], json!("default"));
        assert_eq!(openai["simulationSupported"], json!(true));
        // Alias entry mirrors claude.
        assert_eq!(v["providers"]["cc"], v["providers"]["claude"]);
    }

    #[tokio::test]
    async fn mode_write_by_provider_name_without_connection() {
        let state = test_state();
        let (status, v) = body_json(
            provider_mode_put(
                State(state.clone()),
                Path("claude".to_string()),
                Json(json!({"mode": "mock"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["success"], json!(true));
        assert_eq!(v["provider"], json!("claude"));
        assert_eq!(v["simulation"]["effective"], json!("mock"));
        assert_eq!(v["simulation"]["reason"], json!("provider-mode"));

        // Persisted in settings and reflected in status.
        let settings = state.store.get_settings().unwrap();
        assert_eq!(settings["providerModes"]["claude"], json!("mock"));
        let (_, v) = body_json(mock_status_get(State(state.clone())).await).await;
        assert_eq!(v["providers"]["claude"]["configured"], json!("mock"));
        assert_eq!(v["providers"]["claude"]["effective"], json!("mock"));
        assert_eq!(v["providers"]["openai"]["effective"], json!("real"));

        // Alias target resolves to the catalog id.
        let (status, v) = body_json(
            provider_mode_put(
                State(state.clone()),
                Path("cc".to_string()),
                Json(json!({"mode": "real"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["provider"], json!("claude"));
        let (_, v) = body_json(mock_status_get(State(state)).await).await;
        assert_eq!(v["providers"]["claude"]["effective"], json!("real"));
        assert_eq!(v["providers"]["claude"]["reason"], json!("provider-mode"));
    }

    #[tokio::test]
    async fn mode_write_by_connection_id_and_validation() {
        let state = test_state();
        let conn = state
            .store
            .create_provider_connection(&json!({
                "provider": "openai", "authType": "apikey", "name": "k1",
                "apiKey": "sk-test", "isActive": true,
            }))
            .unwrap();
        let conn_id = conn["id"].as_str().unwrap().to_string();

        let (status, v) = body_json(
            provider_mode_put(
                State(state.clone()),
                Path(conn_id),
                Json(json!({"mode": "mock"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["provider"], json!("openai"));

        // Invalid mode -> 400 with error field (toggle renders it).
        let (status, v) = body_json(
            provider_mode_put(
                State(state.clone()),
                Path("openai".to_string()),
                Json(json!({"mode": "bogus"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(v["error"].as_str().unwrap().contains("mode"));

        // Unknown provider -> 404, no phantom entry persisted.
        let (status, _) = body_json(
            provider_mode_put(
                State(state.clone()),
                Path("no-such-provider-xyz".to_string()),
                Json(json!({"mode": "mock"})),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let settings = state.store.get_settings().unwrap();
        assert!(settings["providerModes"]
            .get("no-such-provider-xyz")
            .is_none());
    }

    #[tokio::test]
    async fn mode_only_put_delegation_gate() {
        let state = test_state();
        // Ordinary connection update: not handled here.
        assert!(mode_only_put(&state, "openai", &json!({"name": "x"}))
            .await
            .is_none());
        // Mixed body: not mode-only, existing handler keeps it.
        assert!(
            mode_only_put(&state, "openai", &json!({"mode": "mock", "name": "x"}))
                .await
                .is_none()
        );
        // Mode-only: handled.
        let resp = mode_only_put(&state, "openai", &json!({"mode": "mock"}))
            .await
            .expect("mode-only handled");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn settings_force_all_reflected_in_status() {
        let state = test_state();
        // What ProvidersPageClient PATCHes (generic settings handler
        // persists it; here via the store directly).
        state
            .store
            .update_settings(&json!({"devMockAll": true}))
            .unwrap();
        let (_, v) = body_json(mock_status_get(State(state)).await).await;
        assert_eq!(v["forcedAll"], json!(true));
        assert_eq!(v["providers"]["openai"]["configured"], json!("real"));
        assert_eq!(v["providers"]["openai"]["effective"], json!("mock"));
        assert_eq!(v["providers"]["openai"]["reason"], json!("settings-force"));
    }

    fn chat_body(stream: bool) -> Value {
        json!({
            "model": "claude/sonnet",
            "stream": stream,
            "messages": [{"role": "user", "content": "ping"}],
        })
    }

    #[tokio::test]
    async fn seam_none_when_real_some_when_mock() {
        let state = test_state();
        // Disabled: zero behavior change.
        assert!(simulated_chat_response(&state, "claude/sonnet", &chat_body(false)).is_none());
        assert!(simulated_chat_response(&state, "combo-name", &chat_body(false)).is_none());

        state
            .store
            .update_settings(&json!({"providerModes": {"claude": "mock"}}))
            .unwrap();
        // Other providers still real; bare names still real.
        assert!(simulated_chat_response(&state, "openai/gpt-4o", &chat_body(false)).is_none());
        assert!(simulated_chat_response(&state, "combo-name", &chat_body(false)).is_none());

        // Mock provider, no connection/credentials anywhere.
        let resp =
            simulated_chat_response(&state, "claude/sonnet", &chat_body(false)).expect("simulated");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()[simulation::SIMULATED_HEADER],
            HeaderValue::from_static("true")
        );
        assert_eq!(
            resp.headers()[simulation::SIMULATION_PROVIDER_HEADER],
            HeaderValue::from_static("claude")
        );
        let (_, v) = body_json(resp).await;
        assert_eq!(v["simulated"], json!(true));
        assert_eq!(v["model"], json!("sonnet"));
        assert_eq!(v["simulation"]["upstreamCalled"], json!(false));
        assert!(v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap()
            .contains("ping"));

        // Alias prefix resolves to the configured provider id.
        assert!(simulated_chat_response(&state, "cc/sonnet", &chat_body(false)).is_some());

        // Streaming shape.
        let resp = simulated_chat_response(&state, "claude/sonnet", &chat_body(true)).expect("sse");
        assert_eq!(
            resp.headers()[header::CONTENT_TYPE],
            HeaderValue::from_static("text/event-stream")
        );
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("chat.completion.chunk"));
        assert!(text.trim_end().ends_with("data: [DONE]"));
    }

    #[tokio::test]
    async fn seam_force_all_covers_bare_names() {
        let state = test_state();
        state
            .store
            .update_settings(&json!({"devMockAll": true}))
            .unwrap();
        assert!(simulated_chat_response(&state, "anything/model", &chat_body(false)).is_some());
        assert!(simulated_chat_response(&state, "combo-name", &chat_body(false)).is_some());
    }

    #[tokio::test]
    async fn messages_and_responses_seams_native_shapes() {
        let state = test_state();
        let messages_body = json!({
            "model": "claude/sonnet", "max_tokens": 64,
            "messages": [{"role": "user", "content": "ping messages"}],
        });
        let responses_body = json!({"model": "openai/gpt-4o", "input": "ping responses"});
        // Real mode: both seams inert.
        assert!(simulated_messages_response(&state, "claude/sonnet", &messages_body).is_none());
        assert!(simulated_responses_response(&state, "openai/gpt-4o", &responses_body).is_none());

        state
            .store
            .update_settings(&json!({"providerModes": {"claude": "mock", "openai": "mock"}}))
            .unwrap();

        // Messages: Anthropic shape, marked, no credentials needed.
        let resp = simulated_messages_response(&state, "claude/sonnet", &messages_body)
            .expect("simulated message");
        assert_eq!(
            resp.headers()[simulation::SIMULATED_HEADER],
            HeaderValue::from_static("true")
        );
        let (_, v) = body_json(resp).await;
        assert_eq!(v["type"], json!("message"));
        assert_eq!(v["simulated"], json!(true));
        assert_eq!(v["simulation"]["upstreamCalled"], json!(false));
        assert!(v["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("ping messages"));

        // Messages streaming: Messages SSE events.
        let mut stream_body = messages_body.clone();
        stream_body["stream"] = json!(true);
        let resp = simulated_messages_response(&state, "claude/sonnet", &stream_body)
            .expect("simulated message sse");
        assert_eq!(
            resp.headers()[header::CONTENT_TYPE],
            HeaderValue::from_static("text/event-stream")
        );
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("event: message_start"), "{text}");
        assert!(text.contains("event: content_block_delta"), "{text}");
        assert!(text.contains("event: message_stop"), "{text}");

        // Responses: Responses object, marked.
        let resp = simulated_responses_response(&state, "openai/gpt-4o", &responses_body)
            .expect("simulated response");
        assert_eq!(
            resp.headers()[simulation::SIMULATION_PROVIDER_HEADER],
            HeaderValue::from_static("openai")
        );
        let (_, v) = body_json(resp).await;
        assert_eq!(v["object"], json!("response"));
        assert_eq!(v["status"], json!("completed"));
        assert_eq!(v["simulated"], json!(true));
        assert!(v["output_text"]
            .as_str()
            .unwrap()
            .contains("ping responses"));

        // Responses streaming: Responses SSE events, no [DONE].
        let mut stream_body = responses_body.clone();
        stream_body["stream"] = json!(true);
        let resp = simulated_responses_response(&state, "openai/gpt-4o", &stream_body)
            .expect("simulated responses sse");
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("event: response.created"), "{text}");
        assert!(text.contains("event: response.output_text.delta"), "{text}");
        assert!(text.contains("event: response.completed"), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");

        // A real provider stays real on both seams.
        assert!(simulated_messages_response(&state, "deepseek/chat", &messages_body).is_none());
        assert!(simulated_responses_response(&state, "deepseek/chat", &responses_body).is_none());
    }
}
