//! Provider nodes + pricing + providers extras — slice 4.
//!
//! Handlers (JS oracle in parentheses):
//! - `GET/POST /api/provider-nodes`
//! - `POST /api/provider-nodes/validate`
//! - `PUT/DELETE /api/provider-nodes/{id}`
//! - `GET/PATCH/DELETE /api/pricing` (`pricing/route.js` +
//!   `lib/db/repos/pricingRepo.js`; defaults from `crates/usage`
//!   `pricing-data.json` `PROVIDER_PRICING`, byte-identical merge core)
//! - `GET/PUT /api/providers/filters` (UI contract in
//!   `web/src/shared/models/availableModels.ts:262-316` — no JS oracle
//!   route exists; persisted in settings `providerFilters`)
//! - `GET /api/providers/suggested-models` (`suggested-models/route.js`
//!   + `filters.js`, pure cores in `openproxy_core::models_suggested`)
//! - `POST /api/providers/validate`
//! - `POST /api/providers/test-batch`
//! - `GET /api/providers/{id}/models`
//! - `GET/PUT /api/providers/{id}/overrides`
//! - `POST /api/providers/{id}/test` (`providers/[id]/test/route.js` +
//!   `testUtils.js`)
//!
//! Live probes use `reqwest` (the server crate already depends on it);
//! a network failure is surfaced as `{valid:false,error}` exactly like
//! the JS catch — never a fake success. Providers whose oracle probe
//! needs transport machinery with no Rust core yet (Bedrock SigV4,
//! Qoder PAT exchange, Grok/Perplexity web cookies, OAuth token
//! refresh, media/web-search config probes) return the oracle's own
//! "Provider test not supported" / network-error path instead of
//! inventing a verdict; see the blocker list in the slice report.
//!
//! Registration (main agent wires `lib.rs`):
//! ```ignore
//! pub mod provider_extras_routes;
//! .route("/api/provider-nodes", get(provider_extras_routes::nodes_get).post(provider_extras_routes::nodes_post))
//! .route("/api/provider-nodes/validate", axum::routing::post(provider_extras_routes::node_validate))
//! .route("/api/provider-nodes/{id}", axum::routing::put(provider_extras_routes::node_put).delete(provider_extras_routes::node_delete))
//! .route("/api/pricing", get(provider_extras_routes::pricing_get).patch(provider_extras_routes::pricing_patch).delete(provider_extras_routes::pricing_delete))
//! .route("/api/providers/filters", get(provider_extras_routes::filters_get).put(provider_extras_routes::filters_put))
//! .route("/api/providers/suggested-models", get(provider_extras_routes::suggested_models_get))
//! .route("/api/providers/validate", axum::routing::post(provider_extras_routes::providers_validate))
//! .route("/api/providers/test-batch", axum::routing::post(provider_extras_routes::test_batch))
//! .route("/api/providers/{id}/models", get(provider_extras_routes::provider_models_get))
//! .route("/api/providers/{id}/overrides", get(provider_extras_routes::overrides_get).put(provider_extras_routes::overrides_put))
//! .route("/api/providers/{id}/test", axum::routing::post(provider_extras_routes::provider_test))
//! ```

use openproxy_core::upstream_body::{read_json_capped, read_text_capped, MAX_UPSTREAM_BODY_BYTES};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use openproxy_core::models_suggested;
use openproxy_core::{
    aws_credentials, aws_sigv4, constants as core_constants, models_util, nous as nous_core,
    open_sse_config,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

// ── shared helpers ─────────────────────────────────────────────────────────

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

/// JS truthiness for the plain-JSON domain (`if (!x)`), matching the
/// style used in `providers_routes.rs`.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `String(x).trim()` for string inputs; non-strings yield "" (the JS
/// `x?.trim()` on a non-string throws and lands in the route catch —
/// callers here only feed JSON strings, so "" reproduces the 400s).
fn trimmed_str(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// ISO-8601 UTC (`new Date().toISOString()`), same algorithm as
/// `proxy_pools_routes::iso_now`.
fn iso_now() -> String {
    let ms_total = now_ms();
    let secs = ms_total.div_euclid(1000);
    let ms = ms_total.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097).rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn http_client(timeout_ms: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|e| e.to_string())
}

/// JS `fetch` rejection → the validate route's catch message. Node
/// surfaces `error.message` on the outer route catch and
/// `error.cause.code` inside the provider-node validator; reqwest has
/// no cause codes, so map its kinds onto the same user strings where
/// the oracle distinguishes them (validate/route.js getErrorMessage).
fn network_error_message(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "Request timeout (>10s) - provider node not responding".to_string()
    } else if e.is_connect() {
        "Network connection failed - check URL and network connectivity".to_string()
    } else {
        e.to_string()
    }
}

// ── provider nodes ─────────────────────────────────────────────────────────

const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-"; // providers.js:88
const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-"; // providers.js:89
const CUSTOM_EMBEDDING_PREFIX: &str = "custom-embedding-"; // providers.js:90
const OPENAI_DEFAULT_BASE: &str = "https://api.openai.com/v1"; // route.js:9-10
const ANTHROPIC_DEFAULT_BASE: &str = "https://api.anthropic.com/v1"; // route.js:13
const EMBEDDING_DEFAULT_BASE: &str = "https://api.openai.com/v1"; // route.js:17

/// JS `.replace(/\/$/, "")` removes ONE trailing slash.
fn strip_one_slash(s: &str) -> &str {
    s.strip_suffix('/').unwrap_or(s)
}

/// `sanitizeBaseUrl` per node type (route.js POST + [id] PUT): anthropic
/// strips one trailing slash then a trailing `/messages`; embedding
/// strips one trailing slash then a trailing `/embeddings`; openai is
/// only trimmed (POST) — PUT openai leaves the value untouched.
fn sanitize_node_base_url(node_type: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    match node_type {
        "anthropic-compatible" => {
            let s = strip_one_slash(trimmed);
            s.strip_suffix("/messages").unwrap_or(s).to_string()
        }
        "custom-embedding" => {
            let s = strip_one_slash(trimmed);
            s.strip_suffix("/embeddings").unwrap_or(s).to_string()
        }
        _ => trimmed.to_string(),
    }
}

/// GET /api/provider-nodes — `{nodes}`.
pub async fn nodes_get(State(state): State<AppState>) -> Response {
    match state.store.get_provider_nodes(None) {
        Ok(nodes) => Json(json!({"nodes": nodes})).into_response(),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch provider nodes",
        ),
    }
}

/// POST /api/provider-nodes — create; 201 `{node}`.
pub async fn nodes_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let name = trimmed_str(body.get("name"));
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Name is required");
    }
    let prefix = trimmed_str(body.get("prefix"));
    if prefix.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Prefix is required");
    }
    // `type || "openai-compatible"` — falsy (null/""/0/false) defaults.
    let node_type = match body.get("type") {
        Some(v) if truthy(Some(v)) => v.as_str().unwrap_or_default().to_string(),
        _ => "openai-compatible".to_string(),
    };
    let base_raw = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| truthy(Some(&Value::String((*s).to_string()))));
    let node = match node_type.as_str() {
        "openai-compatible" => {
            let api_type = body
                .get("apiType")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !matches!(api_type, "chat" | "responses") {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Invalid OpenAI compatible API type",
                );
            }
            json!({
                "id": format!("{OPENAI_COMPATIBLE_PREFIX}{api_type}-{}", openproxy_db::sqlite_store::new_uuid_v4()),
                "type": "openai-compatible",
                "prefix": prefix,
                "apiType": api_type,
                "baseUrl": base_raw.unwrap_or(OPENAI_DEFAULT_BASE),
                "name": name,
            })
        }
        "custom-embedding" => {
            let raw = base_raw.unwrap_or(EMBEDDING_DEFAULT_BASE);
            json!({
                "id": format!("{CUSTOM_EMBEDDING_PREFIX}{}", openproxy_db::sqlite_store::new_uuid_v4()),
                "type": "custom-embedding",
                "prefix": prefix,
                "baseUrl": sanitize_node_base_url("custom-embedding", raw),
                "name": name,
            })
        }
        "anthropic-compatible" => {
            let raw = base_raw.unwrap_or(ANTHROPIC_DEFAULT_BASE);
            json!({
                "id": format!("{ANTHROPIC_COMPATIBLE_PREFIX}{}", openproxy_db::sqlite_store::new_uuid_v4()),
                "type": "anthropic-compatible",
                "prefix": prefix,
                "baseUrl": sanitize_node_base_url("anthropic-compatible", raw),
                "name": name,
            })
        }
        _ => return err(StatusCode::BAD_REQUEST, "Invalid provider node type"),
    };
    match state.store.create_provider_node(&node) {
        Ok(created) => (StatusCode::CREATED, Json(json!({"node": created}))).into_response(),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create provider node",
        ),
    }
}

/// PUT /api/provider-nodes/{id} — update node and fan prefix/baseUrl/
/// nodeName (and apiType for openai nodes) out to its connections.
pub async fn node_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let node = match state.store.get_provider_node_by_id(&id) {
        Ok(Some(n)) => n,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Provider node not found"),
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider node",
            );
        }
    };
    let name = trimmed_str(body.get("name"));
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Name is required");
    }
    let prefix = trimmed_str(body.get("prefix"));
    if prefix.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Prefix is required");
    }
    let node_type = node
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if node_type == "openai-compatible" {
        let api_type = body
            .get("apiType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(api_type, "chat" | "responses") {
            return err(
                StatusCode::BAD_REQUEST,
                "Invalid OpenAI compatible API type",
            );
        }
    }
    let base_url = trimmed_str(body.get("baseUrl"));
    if base_url.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Base URL is required");
    }
    let sanitized = sanitize_node_base_url(&node_type, &base_url);
    let mut updates = json!({"name": name, "prefix": prefix, "baseUrl": sanitized});
    if node_type == "openai-compatible" {
        updates["apiType"] = body.get("apiType").cloned().unwrap_or(Value::Null);
    }
    let updated = match state.store.update_provider_node(&id, &updates) {
        Ok(Some(u)) => u,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Provider node not found"),
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider node",
            );
        }
    };
    // Fan-out to connections of this provider (route.js:63-74). JS
    // writes `apiType: undefined` for non-openai nodes, which drops
    // the key's value in JSON persistence; here the key is simply
    // removed for those types (the store merges objects shallowly).
    let connections = match state.store.get_connections_by_provider(&id) {
        Ok(c) => c,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider node",
            );
        }
    };
    for conn in &connections {
        let Some(cid) = conn.get("id").and_then(Value::as_str) else {
            continue;
        };
        let mut psd: Map<String, Value> = match conn.get("providerSpecificData") {
            Some(Value::Object(o)) => o.clone(),
            _ => Map::new(),
        };
        psd.insert("prefix".into(), Value::String(prefix.clone()));
        if node_type == "openai-compatible" {
            psd.insert(
                "apiType".into(),
                body.get("apiType").cloned().unwrap_or(Value::Null),
            );
        } else {
            psd.remove("apiType");
        }
        psd.insert("baseUrl".into(), Value::String(sanitized.clone()));
        psd.insert(
            "nodeName".into(),
            updated.get("name").cloned().unwrap_or(Value::Null),
        );
        if state
            .store
            .update_provider_connection(cid, &json!({"providerSpecificData": Value::Object(psd)}))
            .is_err()
        {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider node",
            );
        }
    }
    Json(json!({"node": updated})).into_response()
}

/// DELETE /api/provider-nodes/{id} — cascades to connections; `{success:true}`.
pub async fn node_delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_provider_node_by_id(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return err(StatusCode::NOT_FOUND, "Provider node not found"),
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete provider node",
            );
        }
    }
    if state
        .store
        .delete_provider_connections_by_provider(&id)
        .is_err()
        || state.store.delete_provider_node(&id).is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete provider node",
        );
    }
    Json(json!({"success": true})).into_response()
}

// ── provider-node validate ─────────────────────────────────────────────────

/// `isValidUrl` (validate/route.js:16-23): `new URL()` acceptance.
fn is_valid_url(s: &str) -> bool {
    // Mirrors the WHATWG URL parser accept/reject for the origins this
    // route sees: absolute URL with scheme and host.
    let Some((scheme, rest)) = s.split_once("://") else {
        return false;
    };
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return false;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    !host.is_empty() && !host.chars().any(|c| c.is_whitespace())
}

/// Local-request test for the SSRF exemption, derived from the
/// socket peer (ConnectInfo) plus the guard-stamped real IP — never
/// from a bare client-supplied header. The guard strips unproven
/// `x-9r-real-ip`/`x-9r-via-proxy` and stamps the peer, so the
/// stamped value is trustworthy; without the guard (direct handler
/// tests) the socket peer decides and a spoofed via-proxy header
/// only denies the spoofer. No peer (oneshot) = loopback, matching
/// the guard.
fn request_is_local(
    peer_ext: &Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: &axum::http::HeaderMap,
) -> bool {
    let peer_ip = peer_ext
        .as_ref()
        .map(|e| e.0 .0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let stamped = headers
        .get("x-9r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or(peer_ip);
    openproxy_core::lib_auth::is_local_request(
        headers.contains_key("x-9r-via-proxy"),
        true,
        Some(&stamped),
        headers.get("host").and_then(|v| v.to_str().ok()),
        headers.get("origin").and_then(|v| v.to_str().ok()),
    )
}

/// One validate probe. Local callers keep the self-hosted-node
/// exemption (plain client, private base URLs allowed); non-local
/// callers go through the core SSRF guard's resolve-validate-pin
/// fetch (`send_pinned_public`: every redirect hop re-validated,
/// credentials dropped cross-host, DNS rebinding closed) instead
/// of a plain redirect-following client.
async fn validate_probe(
    local: bool,
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<reqwest::Response, String> {
    if local {
        let client = http_client(10_000)?;
        let mut req = if method == "GET" {
            client.get(url)
        } else {
            client.post(url)
        };
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        req.send().await.map_err(|e| network_error_message(&e))
    } else {
        openproxy_core::ssrf_guard::send_pinned_public(
            method,
            url,
            headers,
            body,
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| {
            if e.contains("timed out") || e.contains("timeout") {
                "Request timeout (>10s) - provider node not responding".to_string()
            } else {
                e
            }
        })
    }
}

fn models_error_message(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".to_string(),
        404 => "/models endpoint not found - try chat validation with model ID".to_string(),
        s if s >= 500 => "Server error - try again later".to_string(),
        s => format!("Unexpected response ({s})"),
    }
}

fn chat_error_message(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".to_string(),
        400 => "Invalid model or bad request".to_string(),
        404 => "Chat endpoint not found".to_string(),
        s if s >= 500 => "Server error - try again later".to_string(),
        s => format!("Chat request failed ({s})"),
    }
}

/// POST a ping chat completion; Ok(status) or Err(message).
async fn chat_ping(
    local: bool,
    url: &str,
    headers: &[(&str, String)],
    model: &str,
) -> Result<u16, String> {
    let header_refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 1,
    });
    let resp = validate_probe(local, "POST", url, &header_refs, Some(&body)).await?;
    Ok(resp.status().as_u16())
}

/// POST /api/provider-nodes/validate — probe `{baseUrl}/models`
/// (openai), `{baseUrl}/v1/messages` model list (anthropic falls back
/// to chat), or `{baseUrl}/embeddings` (custom-embedding).
pub async fn node_validate(
    axum::extract::State(_state): axum::extract::State<AppState>,
    peer_ext: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let node_type = body.get("type").and_then(Value::as_str).unwrap_or_default();
    let model_id = body
        .get("modelId")
        .and_then(Value::as_str)
        .unwrap_or_default();

    if base_url.is_empty() || api_key.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Base URL and API key required");
    }
    if !is_valid_url(base_url) {
        return err(StatusCode::BAD_REQUEST, "Invalid URL format");
    }
    let local = request_is_local(&peer_ext, &headers);
    if !local && openproxy_core::ssrf_guard::assert_public_url(base_url).is_err() {
        return err(StatusCode::BAD_REQUEST, "URL not allowed");
    }

    let bearer = format!("Bearer {api_key}");

    // ── custom-embedding: POST /embeddings directly ──
    if node_type == "custom-embedding" {
        if model_id.trim().is_empty() {
            return Json(
                json!({"valid": false, "error": "Model ID required for embedding validation"}),
            )
            .into_response();
        }
        let normalized = strip_one_slash(base_url.trim());
        let probe_body = json!({"model": model_id.trim(), "input": "ping"});
        let res = validate_probe(
            local,
            "POST",
            &format!("{normalized}/embeddings"),
            &[
                ("Authorization", bearer.as_str()),
                ("Content-Type", "application/json"),
            ],
            Some(&probe_body),
        )
        .await;
        return match res {
            Ok(r) => {
                let status = r.status().as_u16();
                if r.status().is_success() {
                    let data: Value = read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or(Value::Null);
                    let dims = data
                        .get("data")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|d| d.get("embedding"))
                        .and_then(Value::as_array)
                        .map(|a| a.len());
                    Json(json!({"valid": true, "method": "embeddings", "dimensions": dims}))
                        .into_response()
                } else if status == 401 || status == 403 {
                    Json(json!({"valid": false, "error": "API key unauthorized"})).into_response()
                } else {
                    let text = read_text_capped(r, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or_default();
                    let snippet: String = text.chars().take(200).collect();
                    let suffix = if snippet.is_empty() {
                        String::new()
                    } else {
                        format!(": {snippet}")
                    };
                    Json(json!({
                        "valid": false,
                        "error": format!("Embeddings request failed ({status}){suffix}"),
                        "method": "embeddings",
                    }))
                    .into_response()
                }
            }
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"valid": false, "error": e})),
            )
                .into_response(),
        };
    }

    // ── anthropic-compatible: GET /models, chat fallback ──
    if node_type == "anthropic-compatible" {
        let normalized = sanitize_node_base_url("anthropic-compatible", base_url);
        let res = validate_probe(
            local,
            "GET",
            &format!("{normalized}/models"),
            &[
                ("x-api-key", api_key),
                ("anthropic-version", "2023-06-01"),
                ("Authorization", bearer.as_str()),
            ],
            None,
        )
        .await;
        return match res {
            Ok(r) => {
                let status = r.status().as_u16();
                if r.status().is_success() {
                    return Json(json!({"valid": true})).into_response();
                }
                if status == 401 || status == 403 {
                    return Json(json!({"valid": false, "error": "API key unauthorized"}))
                        .into_response();
                }
                if !model_id.is_empty() {
                    let chat = chat_ping(
                        local,
                        &format!("{normalized}/chat/completions"),
                        &[
                            ("Authorization", bearer.clone()),
                            ("Content-Type", "application/json".to_string()),
                            ("x-api-key", api_key.to_string()),
                            ("anthropic-version", "2023-06-01".to_string()),
                        ],
                        model_id,
                    )
                    .await;
                    return match chat {
                        Ok(s) if (200..300).contains(&s) => Json(json!({"valid": true, "method": "chat"})).into_response(),
                        Ok(s) => Json(json!({"valid": false, "error": chat_error_message(s), "method": "chat"})).into_response(),
                        Err(e) => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"valid": false, "error": e})),
                        )
                            .into_response(),
                    };
                }
                Json(json!({"valid": false, "error": models_error_message(status)})).into_response()
            }
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"valid": false, "error": e})),
            )
                .into_response(),
        };
    }

    // ── openai-compatible (default): GET /models, chat fallback ──
    let normalized = strip_one_slash(base_url);
    let res = validate_probe(
        local,
        "GET",
        &format!("{normalized}/models"),
        &[("Authorization", bearer.as_str())],
        None,
    )
    .await;
    match res {
        Ok(r) => {
            let status = r.status().as_u16();
            if r.status().is_success() {
                return Json(json!({"valid": true})).into_response();
            }
            if status == 401 || status == 403 {
                return Json(json!({"valid": false, "error": "API key unauthorized"}))
                    .into_response();
            }
            if !model_id.is_empty() {
                let chat = chat_ping(
                    local,
                    &format!("{normalized}/chat/completions"),
                    &[
                        ("Authorization", bearer),
                        ("Content-Type", "application/json".to_string()),
                    ],
                    model_id,
                )
                .await;
                return match chat {
                    Ok(s) if (200..300).contains(&s) => {
                        Json(json!({"valid": true, "method": "chat"})).into_response()
                    }
                    Ok(s) => Json(
                        json!({"valid": false, "error": chat_error_message(s), "method": "chat"}),
                    )
                    .into_response(),
                    Err(e) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"valid": false, "error": e})),
                    )
                        .into_response(),
                };
            }
            Json(json!({"valid": false, "error": models_error_message(status)})).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"valid": false, "error": e})),
        )
            .into_response(),
    }
}

// ── pricing ────────────────────────────────────────────────────────────────
//
// User overrides live in kv scope "pricing" (one row per provider:
// `{model: {input,output,cached,reasoning,cache_creation}}`), exactly as
// `pricingRepo.js`. Defaults are the `PROVIDER_PRICING` table embedded in
// `crates/usage/pricing-data.json` (Rust port of
// `open-sse/providers/pricing.js`), read through the usage crate's
// single embedded copy — re-embedding the file here duplicated it in
// the binary (round 54 dedup).

const PRICING_SCOPE: &str = "pricing";

fn default_pricing() -> Value {
    openproxy_usage::pricing::table_provider_pricing()
}

fn user_pricing(state: &AppState) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (provider, models) in state.store.kv_get_all(PRICING_SCOPE)? {
        out.insert(provider, models);
    }
    Ok(out)
}

/// `getPricing()` merge (pricingRepo.js:26-45).
fn merge_pricing(defaults: &Value, user: &Map<String, Value>) -> Value {
    let mut merged: Map<String, Value> = Map::new();
    let defaults_obj = match defaults.as_object() {
        Some(o) => o.clone(),
        None => Map::new(),
    };
    for (provider, models) in &defaults_obj {
        let mut provider_models: Map<String, Value> = match models.as_object() {
            Some(o) => o.clone(),
            None => Map::new(),
        };
        if let Some(user_models) = user.get(provider).and_then(Value::as_object) {
            for (model, pricing) in user_models {
                let combined = match (provider_models.get(model).cloned(), pricing.as_object()) {
                    (Some(Value::Object(b)), Some(u)) => {
                        let mut m = b;
                        for (k, v) in u {
                            m.insert(k.clone(), v.clone());
                        }
                        Value::Object(m)
                    }
                    _ => pricing.clone(),
                };
                provider_models.insert(model.clone(), combined);
            }
        }
        merged.insert(provider.clone(), Value::Object(provider_models));
    }
    for (provider, models) in user {
        match merged.get(provider).and_then(Value::as_object) {
            None => {
                merged.insert(provider.clone(), models.clone());
            }
            Some(existing) => {
                let mut provider_models = existing.clone();
                if let Some(user_models) = models.as_object() {
                    for (model, pricing) in user_models {
                        if !provider_models.contains_key(model) {
                            provider_models.insert(model.clone(), pricing.clone());
                        }
                    }
                }
                merged.insert(provider.clone(), Value::Object(provider_models));
            }
        }
    }
    Value::Object(merged)
}

/// PATCH body validation (pricing/route.js:32-73).
fn validate_pricing_body(body: &Value) -> Option<String> {
    let Some(obj) = body.as_object() else {
        return Some("Invalid pricing data format".to_string());
    };
    const VALID_FIELDS: [&str; 5] = ["input", "output", "cached", "reasoning", "cache_creation"];
    for (provider, models) in obj {
        let Some(models_obj) = models.as_object() else {
            return Some(format!("Invalid pricing for provider: {provider}"));
        };
        for (model, pricing) in models_obj {
            let Some(pricing_obj) = pricing.as_object() else {
                return Some(format!("Invalid pricing for model: {provider}/{model}"));
            };
            for (key, value) in pricing_obj {
                if !VALID_FIELDS.contains(&key.as_str()) {
                    return Some(format!(
                        "Invalid pricing field: {key} for {provider}/{model}"
                    ));
                }
                let bad = match value.as_f64() {
                    Some(n) => n.is_nan() || n < 0.0,
                    None => true,
                };
                if bad {
                    return Some(format!(
                        "Invalid pricing value for {key} in {provider}/{model}: must be non-negative number"
                    ));
                }
            }
        }
    }
    None
}

/// GET /api/pricing — merged defaults + user overrides.
pub async fn pricing_get(State(state): State<AppState>) -> Response {
    match user_pricing(&state) {
        Ok(user) => Json(merge_pricing(&default_pricing(), &user)).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch pricing"),
    }
}

/// PATCH /api/pricing — returns the USER pricing object only.
pub async fn pricing_patch(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    if let Some(msg) = validate_pricing_body(&body) {
        return err(StatusCode::BAD_REQUEST, &msg);
    }
    if let Some(obj) = body.as_object() {
        for (provider, models) in obj {
            let current = match state.store.kv_get(PRICING_SCOPE, provider) {
                Ok(v) => v.unwrap_or_else(|| json!({})),
                Err(_) => {
                    return err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to update pricing",
                    );
                }
            };
            let mut merged: Map<String, Value> = match current.as_object() {
                Some(o) => o.clone(),
                None => Map::new(),
            };
            if let Some(models_obj) = models.as_object() {
                for (model, pricing) in models_obj {
                    merged.insert(model.clone(), pricing.clone());
                }
            }
            if state
                .store
                .kv_set(PRICING_SCOPE, provider, &Value::Object(merged))
                .is_err()
            {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to update pricing",
                );
            }
        }
    }
    match user_pricing(&state) {
        Ok(user) => Json(Value::Object(user)).into_response(),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update pricing",
        ),
    }
}

#[derive(Deserialize, Default)]
pub struct PricingDeleteQuery {
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// DELETE /api/pricing?provider=&model= — reset user pricing.
pub async fn pricing_delete(
    State(state): State<AppState>,
    Query(q): Query<PricingDeleteQuery>,
) -> Response {
    let provider = q.provider.filter(|s| !s.is_empty());
    let model = q.model.filter(|s| !s.is_empty());
    let result: Result<(), String> = match (&provider, &model) {
        (Some(p), Some(m)) => match state.store.kv_get(PRICING_SCOPE, p) {
            Err(e) => Err(e),
            Ok(Some(Value::Object(mut current))) => {
                current.remove(m);
                if current.is_empty() {
                    state.store.kv_delete(PRICING_SCOPE, p)
                } else {
                    state
                        .store
                        .kv_set(PRICING_SCOPE, p, &Value::Object(current))
                }
            }
            Ok(_) => Ok(()),
        },
        (Some(p), None) => state.store.kv_delete(PRICING_SCOPE, p),
        (None, _) => {
            let mut r: Result<(), String> = Ok(());
            match state.store.kv_get_all(PRICING_SCOPE) {
                Err(e) => r = Err(e),
                Ok(rows) => {
                    for (key, _) in rows {
                        if let Err(e) = state.store.kv_delete(PRICING_SCOPE, &key) {
                            r = Err(e);
                            break;
                        }
                    }
                }
            }
            r
        }
    };
    if result.is_err() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to reset pricing");
    }
    match user_pricing(&state) {
        Ok(user) => Json(merge_pricing(&default_pricing(), &user)).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to reset pricing"),
    }
}

// ── providers/filters (UI contract, no JS oracle route) ────────────────────

const FILTERS_SETTINGS_KEY: &str = "providerFilters";

fn read_filters(state: &AppState) -> Result<Map<String, Value>, String> {
    let settings = state.store.get_settings()?;
    Ok(match settings.get(FILTERS_SETTINGS_KEY) {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    })
}

/// GET /api/providers/filters — `{filters}`.
pub async fn filters_get(State(state): State<AppState>) -> Response {
    match read_filters(&state) {
        Ok(filters) => Json(json!({"filters": filters})).into_response(),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch provider filters",
        ),
    }
}

/// PUT /api/providers/filters — body `{alias, freeOnly}`.
pub async fn filters_put(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let alias = body
        .get("alias")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if alias.is_empty() {
        return err(StatusCode::BAD_REQUEST, "alias is required");
    }
    let free_only = body.get("freeOnly") == Some(&Value::Bool(true));
    let mut filters = match read_filters(&state) {
        Ok(f) => f,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider filters",
            );
        }
    };
    filters.insert(alias, json!({"freeOnly": free_only}));
    let update = json!({FILTERS_SETTINGS_KEY: Value::Object(filters.clone())});
    match state.store.update_settings(&update) {
        Ok(_) => Json(json!({"filters": filters})).into_response(),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update provider filters",
        ),
    }
}

// ── suggested-models ───────────────────────────────────────────────────────

#[derive(Deserialize, Default)]
pub struct SuggestedQuery {
    pub url: Option<String>,
    #[serde(rename = "type")]
    pub filter_type: Option<String>,
}

/// GET /api/providers/suggested-models?url=&type=
pub async fn suggested_models_get(Query(q): Query<SuggestedQuery>) -> Response {
    // Duplication rewire: validation + fetch + filter live in
    // core::models_suggested::get; this is the HTTP adapter.
    let request = json!({"url": q.url, "type": q.filter_type});
    let mut sink = String::new();
    let out = models_suggested::get(request, &mut sink)
        .await
        .unwrap_or_else(|_| json!({"status": 200, "body": {"data": []}}));
    let status = out.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
    let body = out
        .get("body")
        .cloned()
        .unwrap_or_else(|| json!({"data": []}));
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        Json(body),
    )
        .into_response()
}

// ── overrides (GET/PUT /api/providers/{id}/overrides) ──────────────────────
//
// Oracle: `js/9router/src/app/api/providers/[id]/overrides/route.js`.
// Validation/normalization is delegated to the ported core
// `openproxy_providers::registry_overrides::normalize_override`; the
// registry builtin headers come from
// `openproxy_providers::registry::resolve_provider` (defaults-merged
// transport headers only when that returns an object, else `{}` —
// never invented per-provider headers).

const PROVIDER_OVERRIDES_KEY: &str = "providerOverrides";

fn canonical_provider_id(id: &str) -> String {
    match models_util::resolve_provider_alias(&Value::String(id.to_string())) {
        Ok(Value::String(s)) => s,
        _ => id.to_string(),
    }
}

fn read_provider_overrides(state: &AppState) -> Result<Map<String, Value>, String> {
    let settings = state.store.get_settings()?;
    Ok(match settings.get(PROVIDER_OVERRIDES_KEY) {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    })
}

fn builtin_headers_for(canonical: &str) -> Value {
    let resolved = openproxy_providers::registry::resolve_provider(&json!(canonical));
    resolved
        .get("headers")
        .cloned()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

/// GET /api/providers/{id}/overrides — `{headers, builtinHeaders}`.
pub async fn overrides_get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let canonical = canonical_provider_id(&id);
    let overrides = match read_provider_overrides(&state) {
        Ok(o) => o,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to get overrides"),
    };
    let headers = overrides
        .get(&canonical)
        .and_then(|entry| entry.get("headers"))
        .cloned()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    Json(json!({
        "headers": headers,
        "builtinHeaders": builtin_headers_for(&canonical),
    }))
    .into_response()
}

/// PUT /api/providers/{id}/overrides — body `{headers}`; empty clears.
pub async fn overrides_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let canonical = canonical_provider_id(&id);
    let normalized = openproxy_providers::registry_overrides::normalize_override(&body);
    if let Some(message) = normalized.get("error").and_then(Value::as_str) {
        return err(StatusCode::BAD_REQUEST, message);
    }
    let override_value = normalized.get("override").cloned().unwrap_or(Value::Null);
    let mut current = match read_provider_overrides(&state) {
        Ok(o) => o,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to save overrides",
            );
        }
    };
    let saved_headers = if override_value.is_null() {
        current.remove(&canonical);
        json!({})
    } else {
        let headers = override_value
            .get("headers")
            .cloned()
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({}));
        current.insert(canonical.clone(), override_value);
        headers
    };
    let update = json!({PROVIDER_OVERRIDES_KEY: Value::Object(current)});
    if state.store.update_settings(&update).is_err() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save overrides",
        );
    }
    Json(json!({"headers": saved_headers})).into_response()
}

/// GET /api/providers/{id}/models — oracle:
/// `js/9router/src/app/api/providers/[id]/models/route.js`.
/// Implemented for the live-fetch branches that need only an API key
/// (openai/anthropic-compatible nodes, common OpenAI-style catalogs,
/// gemini `?key=`, anthropic `x-api-key`, nous normalized, ollama /
/// ollama-local tags). Providers whose oracle branch needs OAuth
/// refresh, PAT exchange, or a bespoke resolver service
/// (codex/gemini-cli/antigravity/github/muse/cline/clinepass/kimchi/
/// cursor/zed/kiro/qoder/qoder-cn/grok-cli/commandcode) return an
/// explicit 400 — never a fake/empty success list.
pub async fn provider_models_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let conn = match state.store.get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch models"),
    };
    let provider = conn
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let psd = conn
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let token = conn
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            conn.get("accessToken")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string();
    let client = match http_client(10_000) {
        Ok(c) => c,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    // openai-compatible nodes: GET {baseUrl}/models (route.js:574-605).
    if core_constants::is_openai_compatible_provider(&provider) {
        let base = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if base.is_empty() {
            return err(
                StatusCode::BAD_REQUEST,
                "No base URL configured for OpenAI compatible provider",
            );
        }
        let url = format!("{}/models", strip_one_slash(base.trim()));
        return fetch_models_json(
            &client,
            &url,
            &[
                ("Authorization", format!("Bearer {token}")),
                ("Content-Type", "application/json".to_string()),
            ],
            &provider,
            &id,
            ModelsParse::DataOrModels,
        )
        .await;
    }

    // anthropic-compatible nodes: GET {baseUrl}/models (route.js:607-646).
    if core_constants::is_anthropic_compatible_provider(&provider) {
        let base = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if base.is_empty() {
            return err(
                StatusCode::BAD_REQUEST,
                "No base URL configured for Anthropic compatible provider",
            );
        }
        let mut normalized = strip_one_slash(base.trim()).to_string();
        if normalized.ends_with("/messages") {
            normalized.truncate(normalized.len() - "/messages".len());
        }
        let url = format!("{normalized}/models");
        return fetch_models_json(
            &client,
            &url,
            &[
                ("x-api-key", token.clone()),
                ("anthropic-version", "2023-06-01".to_string()),
                ("Authorization", format!("Bearer {token}")),
                ("Content-Type", "application/json".to_string()),
            ],
            &provider,
            &id,
            ModelsParse::DataOrModels,
        )
        .await;
    }

    // ollama-local: GET {host}/api/tags, no auth (route.js:544-559).
    if provider == "ollama-local" {
        let host = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                psd.get("host")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("http://localhost:11434");
        let url = format!("{}/api/tags", strip_one_slash(host.trim()));
        return fetch_models_json(&client, &url, &[], &provider, &id, ModelsParse::OpenAiStyle)
            .await;
    }

    // nous: public catalog, normalized + routed ids (route.js:83-90,266-269).
    if provider == "nous" {
        let url = "https://inference-api.nousresearch.com/v1/models";
        let mut req = client.get(url).header("Content-Type", "application/json");
        if !token.is_empty() {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        return match req.send().await {
            Ok(r) if r.status().is_success() => {
                let data: Value = read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .unwrap_or_else(|_| json!({}));
                let models: Vec<Value> = nous_core::normalize_nous_models(&data)
                    .iter()
                    .map(|m| {
                        json!({
                            "id": format!("nous/{}", m.id),
                            "name": m.name,
                            "upstreamModelId": m.id,
                        })
                    })
                    .collect();
                Json(json!({"provider": provider, "connectionId": id, "models": models}))
                    .into_response()
            }
            Ok(r) => models_upstream_error(r.status().as_u16()),
            Err(e) => err(StatusCode::BAD_GATEWAY, &network_error_message(&e)),
        };
    }

    // gemini: auth as `?key=` query (route.js:205-211).
    if provider == "gemini" {
        if token.is_empty() {
            return err(StatusCode::UNAUTHORIZED, "No valid token found");
        }
        let url = format!("https://generativelanguage.googleapis.com/v1beta/models?key={token}");
        return fetch_models_json(
            &client,
            &url,
            &[("Content-Type", "application/json".to_string())],
            &provider,
            &id,
            ModelsParse::ModelsArray,
        )
        .await;
    }

    // anthropic (api key): x-api-key GET /v1/models (route.js:282-291).
    if provider == "anthropic" {
        if token.is_empty() {
            return err(StatusCode::UNAUTHORIZED, "No valid token found");
        }
        return fetch_models_json(
            &client,
            "https://api.anthropic.com/v1/models",
            &[
                ("x-api-key", token.clone()),
                ("Anthropic-Version", "2023-06-01".to_string()),
                ("Content-Type", "application/json".to_string()),
            ],
            &provider,
            &id,
            ModelsParse::DataOrModels,
        )
        .await;
    }

    // Known OpenAI-style catalog URLs (route.js PROVIDER_MODELS_CONFIG).
    let static_url = match provider.as_str() {
        "openai" => Some("https://api.openai.com/v1/models"),
        "openrouter" => Some("https://openrouter.ai/api/v1/models"),
        "deepseek" => Some("https://api.deepseek.com/models"),
        "groq" => Some("https://api.groq.com/openai/v1/models"),
        "xai" => Some("https://api.x.ai/v1/models"),
        "mistral" => Some("https://api.mistral.ai/v1/models"),
        "perplexity" => Some("https://api.perplexity.ai/v1/models"),
        "perplexity-agent" => Some("https://api.perplexity.ai/v1/models"),
        "together" => Some("https://api.together.xyz/v1/models"),
        "fireworks" => Some("https://api.fireworks.ai/inference/v1/models"),
        "cerebras" => Some("https://api.cerebras.ai/v1/models"),
        "cohere" => Some("https://api.cohere.com/v1/models"),
        "nebius" => Some("https://api.studio.nebius.ai/v1/models"),
        "siliconflow" => Some("https://api.siliconflow.com/v1/models"),
        "hyperbolic" => Some("https://api.hyperbolic.xyz/v1/models"),
        "ollama" => Some("https://ollama.com/api/tags"),
        "nanobanana" => Some("https://api.nanobananaapi.ai/v1/models"),
        "chutes" => Some("https://llm.chutes.ai/v1/models"),
        "nvidia" => Some("https://integrate.api.nvidia.com/v1/models"),
        "synthetic" => Some("https://api.synthetic.new/openai/v1/models"),
        "assemblyai" => Some("https://api.assemblyai.com/v1/models"),
        "vercel-ai-gateway" => Some("https://ai-gateway.vercel.sh/v1/models"),
        "tokenharbor" => Some("https://tokenharbor.ai/v1/models"),
        "dahl" => Some("https://inference.dahl.global/v1/models"),
        "atria" => Some("https://api.atria-asi.ai/v1/models"),
        "agnes" => Some("https://apihub.agnes-ai.com/v1/models"),
        "bai" => Some("https://api.b.ai/v1/models"),
        "alicode" => Some("https://coding.dashscope.aliyuncs.com/v1/models"),
        "alicode-intl" => Some("https://coding-intl.dashscope.aliyuncs.com/v1/models"),
        "alims-intl" => Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/models"),
        "volcengine-ark" => Some("https://ark.cn-beijing.volces.com/api/coding/v3/models"),
        "byteplus" => Some("https://ark.ap-southeast.bytepluses.com/api/coding/v3/models"),
        _ => None,
    };
    if let Some(url) = static_url {
        if token.is_empty() && provider != "ollama" {
            return err(StatusCode::UNAUTHORIZED, "No valid token found");
        }
        let parse = if provider == "ollama" {
            ModelsParse::OpenAiStyle
        } else {
            ModelsParse::DataOrModels
        };
        let mut headers: Vec<(&str, String)> =
            vec![("Content-Type", "application/json".to_string())];
        if !token.is_empty() {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
        return fetch_models_json(&client, url, &headers, &provider, &id, parse).await;
    }

    err(
        StatusCode::BAD_REQUEST,
        &format!("Provider {provider} does not support models listing in Rust server yet"),
    )
}

#[derive(Clone, Copy)]
enum ModelsParse {
    DataOrModels,
    ModelsArray,
    OpenAiStyle,
}

fn parse_models_payload(data: &Value, parse: ModelsParse) -> Value {
    match parse {
        ModelsParse::DataOrModels => data
            .get("data")
            .cloned()
            .or_else(|| data.get("models").cloned())
            .unwrap_or_else(|| json!([])),
        ModelsParse::ModelsArray => data.get("models").cloned().unwrap_or_else(|| json!([])),
        ModelsParse::OpenAiStyle => {
            if data.is_array() {
                data.clone()
            } else {
                data.get("data")
                    .cloned()
                    .or_else(|| data.get("models").cloned())
                    .or_else(|| data.get("results").cloned())
                    .unwrap_or_else(|| json!([]))
            }
        }
    }
}

fn models_upstream_error(status: u16) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    (
        code,
        Json(json!({"error": format!("Failed to fetch models: {status}")})),
    )
        .into_response()
}

async fn fetch_models_json(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
    provider: &str,
    connection_id: &str,
    parse: ModelsParse,
) -> Response {
    let mut req = client.get(url);
    for (key, value) in headers {
        req = req.header(*key, value.clone());
    }
    match req.send().await {
        Ok(r) if r.status().is_success() => {
            let data: Value = read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_else(|_| json!({}));
            let models = parse_models_payload(&data, parse);
            Json(json!({"provider": provider, "connectionId": connection_id, "models": models}))
                .into_response()
        }
        Ok(r) => models_upstream_error(r.status().as_u16()),
        Err(e) => err(StatusCode::BAD_GATEWAY, &network_error_message(&e)),
    }
}

// SLICE:VALIDATE
// ── providers/validate (POST /api/providers/validate) ─────────────────────
//
// Oracle: `js/9router/src/app/api/providers/validate/route.js`.
// Notes (blockers / intentional gaps, no fake-success):
// - noAuth registry nuance + apiKeyOptionalWith substitute are not modeled
//   here (no Rust AI_PROVIDERS registry in server); missing key returns 400
//   except `ollama-local`. Documented.
// - Bedrock SigV4 probe, grok-web/perplexity-web cookie probes and
//   commandcode headers/session probe are implemented below.
// - qoder(-cn) PAT job-token exchange lives in the providers slice
//   -> explicit valid:false with the reason.
// - agentrouter has no registry base URL in 9router repo; treated as
//   unsupported (400) rather than guessed.

fn normalize_provider_id_minimal(v: Option<&Value>) -> String {
    let raw = v.cloned().unwrap_or(Value::Null);
    match models_util::resolve_provider_alias(&raw) {
        Ok(Value::String(s)) => s.trim().to_string(),
        Ok(other) => other.as_str().unwrap_or_default().trim().to_string(),
        Err(_) => trimmed_str(v),
    }
}

fn provider_specific_data(body: &Value) -> Option<&Value> {
    body.get("providerSpecificData").filter(|v| !v.is_null())
}

fn psd_str(body: &Value, key: &str) -> String {
    provider_specific_data(body)
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

async fn validate_probe_get_status(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
) -> Result<u16, reqwest::Error> {
    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(*k, v.clone());
    }
    let res = req.send().await?;
    Ok(res.status().as_u16())
}

async fn validate_probe_post_status(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
) -> Result<u16, reqwest::Error> {
    let mut req = client.post(url);
    for (k, v) in headers {
        req = req.header(*k, v.clone());
    }
    let res = req.json(body).send().await?;
    Ok(res.status().as_u16())
}

fn validate_network(e: &reqwest::Error) -> Response {
    Json(json!({"valid": false, "error": network_error_message(e)})).into_response()
}

fn openai_style_default_model(provider: &str) -> &'static str {
    match provider {
        "glm" | "glm-cn" => "glm-5.3",
        "kimi" => "kimi-k3",
        "minimax" | "minimax-cn" => "MiniMax-M3",
        "alicode" | "alicode-intl" | "alims-intl" => "qwen3.5-plus",
        "volcengine-ark" => "Doubao-Seed-2.0-Code",
        "byteplus" => "seed-2-0-pro-260328",
        "opencode-go" => "deepseek-flash",
        "anthropic" => "claude-3-haiku-20240307",
        _ => "test",
    }
}

fn generic_validate_get_url(provider: &str, body: &Value) -> Option<String> {
    match provider {
        "deepseek" => Some("https://api.deepseek.com/models".to_string()),
        "groq" => Some("https://api.groq.com/openai/v1/models".to_string()),
        "xai" => Some("https://api.x.ai/v1/models".to_string()),
        "mistral" => Some("https://api.mistral.ai/v1/models".to_string()),
        "perplexity" => Some("https://api.perplexity.ai/models".to_string()),
        "together" => Some("https://api.together.xyz/v1/models".to_string()),
        "fireworks" => Some("https://api.fireworks.ai/inference/v1/models".to_string()),
        "cerebras" => Some("https://api.cerebras.ai/v1/models".to_string()),
        "cohere" => Some("https://api.cohere.ai/v1/models".to_string()),
        "nebius" => Some("https://api.studio.nebius.ai/v1/models".to_string()),
        "siliconflow" => Some("https://api.siliconflow.com/v1/models".to_string()),
        "hyperbolic" => Some("https://api.hyperbolic.xyz/v1/models".to_string()),
        "ollama" => Some("https://ollama.com/api/tags".to_string()),
        "ollama-local" => {
            let host = open_sse_config::resolve_ollama_local_host(body.clone());
            let host = host.ok()?.as_str()?.to_string();
            Some(format!("{}/api/tags", strip_one_slash(&host)))
        }
        "assemblyai" => Some("https://api.assemblyai.com/v1/account".to_string()),
        "nanobanana" => Some("https://api.nanobananaapi.ai/v1/models".to_string()),
        "chutes" => Some("https://llm.chutes.ai/v1/models".to_string()),
        "runcrate" => Some("https://www.runcrate.ai/api/v1/billing/balance".to_string()),
        "synthetic" => Some("https://api.synthetic.new/v2/quotas".to_string()),
        "xiaomi-mimo" => Some("https://api.xiaomimimo.com/v1/models".to_string()),
        "xiaomi-tokenplan" => {
            let base = open_sse_config::resolve_xiaomi_tokenplan_base_url(body.clone());
            let base = base.ok()?.as_str()?.to_string();
            // base is "<region-base>/v1" from resolver; oracle probes <region-base>/v1/models.
            Some(format!("{}/models", strip_one_slash(&base)))
        }
        "nvidia" => Some("https://integrate.api.nvidia.com/v1/models".to_string()),
        _ => None,
    }
}

fn is_generic_get_validate_provider(provider: &str) -> bool {
    matches!(
        provider,
        "deepseek"
            | "groq"
            | "xai"
            | "mistral"
            | "perplexity"
            | "together"
            | "fireworks"
            | "cerebras"
            | "cohere"
            | "nebius"
            | "siliconflow"
            | "hyperbolic"
            | "ollama"
            | "ollama-local"
            | "assemblyai"
            | "nanobanana"
            | "chutes"
            | "runcrate"
            | "synthetic"
            | "xiaomi-mimo"
            | "xiaomi-tokenplan"
            | "nvidia"
    )
}

fn anthropic_compatible_probe_url(provider: &str) -> Option<(&'static str, &'static str)> {
    // (baseUrl, default model) for oracle POST group (claude-format flow).
    match provider {
        "glm" => Some(("https://api.z.ai/api/anthropic/v1/messages", "glm-5.3")),
        "kimi" => Some(("https://api.kimi.com/coding/v1/messages", "kimi-k3")),
        "minimax" => Some(("https://api.minimax.io/anthropic/v1/messages", "MiniMax-M3")),
        "minimax-cn" => Some((
            "https://api.minimaxi.com/anthropic/v1/messages",
            "MiniMax-M3",
        )),
        _ => None,
    }
}

fn openai_format_probe_url(provider: &str) -> Option<(&'static str, &'static str)> {
    // (baseUrl, default model) for oracle POST group (openai-format flow).
    match provider {
        "glm-cn" => Some((
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            "glm-5.3",
        )),
        "alicode" => Some((
            "https://coding.dashscope.aliyuncs.com/v1/chat/completions",
            "qwen3.5-plus",
        )),
        "alicode-intl" => Some((
            "https://coding-intl.dashscope.aliyuncs.com/v1/chat/completions",
            "qwen3.5-plus",
        )),
        "alims-intl" => Some((
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions",
            "qwen3.5-plus",
        )),
        "volcengine-ark" => Some((
            "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions",
            "Doubao-Seed-2.0-Code",
        )),
        "byteplus" => Some((
            "https://ark.ap-southeast.bytepluses.com/api/coding/v3/chat/completions",
            "seed-2-0-pro-260328",
        )),
        _ => None,
    }
}

/// POST /api/providers/validate — oracle-shaped provider credential probe.
pub async fn providers_validate(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let provider = normalize_provider_id_minimal(body.get("provider"));
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    // Oracle: missing provider or missing key (except ollama-local) => 400.
    // NOTE: oracle also allows noAuth/apiKeyOptionalWith substitutes; not
    // modeled here (no Rust AI_PROVIDERS registry). Documented blocker.
    if provider.is_empty() || (api_key.is_empty() && provider != "ollama-local") {
        return err(StatusCode::BAD_REQUEST, "Provider and API key required");
    }

    let client = match http_client(10_000) {
        Ok(c) => c,
        Err(e) => return Json(json!({"valid": false, "error": e.to_string()})).into_response(),
    };
    let bearer = format!("Bearer {api_key}");

    // ── openai-compatible node ──
    if core_constants::is_openai_compatible_provider(&provider) {
        let node = match state.store.get_provider_node_by_id(&provider) {
            Ok(Some(n)) => n,
            Ok(None) => return err(StatusCode::NOT_FOUND, "OpenAI Compatible node not found"),
            Err(_) => {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to validate API key",
                );
            }
        };
        let base = node
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let models_url = format!("{}/models", strip_one_slash(base.trim()));
        return match validate_probe_get_status(&client, &models_url, &[("Authorization", bearer.clone())]).await {
            Ok(status) => Json(json!({
                "valid": (200..300).contains(&status),
                "error": if (200..300).contains(&status) { Value::Null } else { Value::String("Invalid API key".to_string()) }
            }))
            .into_response(),
            Err(e) => validate_network(&e),
        };
    }

    // ── custom-embedding node ──
    if core_constants::is_custom_embedding_provider(&provider) {
        let node = match state.store.get_provider_node_by_id(&provider) {
            Ok(Some(n)) => n,
            Ok(None) => return err(StatusCode::NOT_FOUND, "Custom Embedding node not found"),
            Err(_) => {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to validate API key",
                );
            }
        };
        let base = strip_one_slash(
            node.get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim(),
        )
        .to_string();
        let models_url = format!("{base}/models");
        match validate_probe_get_status(&client, &models_url, &[("Authorization", bearer.clone())])
            .await
        {
            Ok(status) if (200..300).contains(&status) => {
                return Json(json!({"valid": true})).into_response();
            }
            Ok(status) if status == 401 || status == 403 => {
                return Json(json!({"valid": false, "error": "Invalid API key"})).into_response();
            }
            Ok(_) => {
                // fallback: POST /embeddings
                let embed_url = format!("{base}/embeddings");
                return match validate_probe_post_status(
                    &client,
                    &embed_url,
                    &[
                        ("Authorization", bearer.clone()),
                        ("Content-Type", "application/json".to_string()),
                    ],
                    &json!({"model": "test", "input": "ping"}),
                )
                .await
                {
                    Ok(s) => {
                        let valid = s != 401 && s != 403;
                        Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response()
                    }
                    Err(e) => validate_network(&e),
                };
            }
            Err(e) => return validate_network(&e),
        }
    }

    // ── anthropic-compatible node ──
    if core_constants::is_anthropic_compatible_provider(&provider) {
        let node = match state.store.get_provider_node_by_id(&provider) {
            Ok(Some(n)) => n,
            Ok(None) => return err(StatusCode::NOT_FOUND, "Anthropic Compatible node not found"),
            Err(_) => {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to validate API key",
                );
            }
        };
        let mut normalized_base = strip_one_slash(
            node.get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim(),
        )
        .to_string();
        if normalized_base.ends_with("/messages") {
            normalized_base = normalized_base.trim_end_matches("/messages").to_string();
        }
        let messages_url = format!("{normalized_base}/v1/messages");
        let model = node
            .get("defaultModel")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("claude-3-haiku-20240307");
        let status = match validate_probe_post_status(
            &client,
            &messages_url,
            &[
                ("x-api-key", api_key.clone()),
                ("anthropic-version", "2023-06-01".to_string()),
                ("content-type", "application/json".to_string()),
                ("Authorization", bearer.clone()),
            ],
            &json!({"model": model, "max_tokens": 1, "messages": [{"role":"user","content":"test"}]}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── cloudflare-ai ──
    if provider == "cloudflare-ai" {
        let account_id = psd_str(&body, "accountId");
        if account_id.is_empty() {
            return Json(json!({"valid": false, "error": "Missing Account ID"})).into_response();
        }
        let url = format!(
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1/chat/completions"
        );
        let status = match validate_probe_post_status(
            &client,
            &url,
            &[
                ("Authorization", bearer.clone()),
                ("Content-Type", "application/json".to_string()),
            ],
            &json!({
                "model": "@cf/meta/llama-3.1-8b-instruct",
                "messages": [{"role":"user","content":"test"}],
                "max_tokens": 1
            }),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403 && status != 404;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API token or Account ID".to_string()) }})).into_response();
    }

    // ── azure ──
    if provider == "azure" {
        let endpoint = strip_one_slash(&psd_str(&body, "azureEndpoint")).to_string();
        let deployment = {
            let d = psd_str(&body, "deployment");
            if d.is_empty() {
                "gpt-4".to_string()
            } else {
                d
            }
        };
        let api_version = {
            let v = psd_str(&body, "apiVersion");
            if v.is_empty() {
                "2024-10-01-preview".to_string()
            } else {
                v
            }
        };
        let organization = psd_str(&body, "organization");
        let url = format!(
            "{endpoint}/openai/deployments/{deployment}/chat/completions?api-version={api_version}"
        );
        let mut headers: Vec<(&str, String)> = vec![
            ("api-key", api_key.clone()),
            ("Content-Type", "application/json".to_string()),
        ];
        if !organization.is_empty() {
            headers.push(("OpenAI-Organization", organization));
        }
        let status = match validate_probe_post_status(
            &client,
            &url,
            &headers,
            &json!({"messages":[{"role":"user","content":"test"}], "max_tokens": 1}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key or Azure configuration".to_string()) }})).into_response();
    }

    // ── bedrock / aws credential providers ──
    // Oracle probeBedrockCredentials (bedrock.js:437): resolve creds,
    // SigV4 GET https://bedrock.{region}.amazonaws.com/foundation-models,
    // ok or AccessDeniedException -> valid.
    if matches!(provider.as_str(), "bedrock" | "bedrock-xai") {
        let creds = json!({
            "apiKey": api_key,
            "providerSpecificData": body.get("providerSpecificData").cloned().unwrap_or(json!({})),
        });
        let resolved = match aws_credentials::resolve_aws_credentials(&creds) {
            Ok(r) => r,
            Err(e) => {
                return Json(json!({"valid": false, "error": e})).into_response();
            }
        };
        let url = format!(
            "https://bedrock.{}.amazonaws.com/foundation-models",
            resolved.region
        );
        let signed = aws_sigv4::sign_aws_request(&aws_sigv4::SignRequest {
            method: "GET".to_string(),
            url: url.clone(),
            headers: vec![(
                "Accept".to_string(),
                aws_sigv4::HeaderValue::Text("application/json".to_string()),
            )],
            body: aws_sigv4::Body::Bytes(vec![]),
            region: resolved.region.clone(),
            service: "bedrock".to_string(),
            credentials: aws_sigv4::Credentials {
                access_key_id: resolved.access_key_id.clone(),
                secret_access_key: resolved.secret_access_key.clone(),
                session_token: resolved.session_token.clone(),
            },
            double_encode_path: true,
            date: aws_sigv4::SigningTime::Now,
        });
        let signed = match signed {
            Ok(s) => s,
            Err(e) => {
                return Json(json!({"valid": false, "error": e.message()})).into_response();
            }
        };
        let mut req = client.get(&url);
        for (k, v) in &signed.pairs {
            if let aws_sigv4::HeaderValue::Text(text) = v {
                req = req.header(k.as_str(), text.as_str());
            }
        }
        return match req.send().await {
            Ok(res) if res.status().is_success() => {
                Json(json!({"valid": true, "error": Value::Null})).into_response()
            }
            Ok(res) => {
                let status = res.status().as_u16();
                let error_type = res
                    .headers()
                    .get("x-amzn-errortype")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                if error_type == "AccessDeniedException" {
                    return Json(json!({"valid": true, "error": Value::Null})).into_response();
                }
                let message = read_json_capped::<Value>(res, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .ok()
                    .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string));
                Json(json!({
                    "valid": false,
                    "error": format!(
                        "AWS rejected the credentials ({}){}",
                        if error_type.is_empty() {
                            format!("HTTP {status}")
                        } else {
                            error_type
                        },
                        message.map(|m| format!(": {m}")).unwrap_or_default()
                    ),
                }))
                .into_response()
            }
            Err(e) if e.is_timeout() => {
                Json(json!({"valid": false, "error": "AWS credential probe timed out"}))
                    .into_response()
            }
            Err(e) => validate_network(&e),
        };
    }

    // ── grok-web (oracle validate route.js grok-web case) ──
    if provider == "grok-web" {
        let token = api_key.strip_prefix("sso=").unwrap_or(&api_key);
        let statsig = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .encode("e:TypeError: Cannot read properties of null (reading 'children')")
        };
        let trace_id = openproxy_db::sqlite_store::new_uuid_v4().replace('-', "");
        let span_id = &trace_id[..16];
        // grok.com rejects non-browser TLS fingerprints (oracle
        // grokTlsClient.js): route through the grok TLS client
        // (Chrome-ordered rustls profile + header set).
        let grok_headers: Vec<(String, String)> = vec![
                ("Accept".to_string(), "*/*".to_string()),
                ("Accept-Language".to_string(), "en-US,en;q=0.9".to_string()),
                ("Cache-Control".to_string(), "no-cache".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
                ("Cookie".to_string(), format!("sso={token}")),
                ("Origin".to_string(), "https://grok.com".to_string()),
                ("Pragma".to_string(), "no-cache".to_string()),
                ("Referer".to_string(), "https://grok.com/".to_string()),
                (
                    "User-Agent".to_string(),
                    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36".to_string(),
                ),
                ("x-statsig-id".to_string(), statsig),
                (
                    "x-xai-request-id".to_string(),
                    openproxy_db::sqlite_store::new_uuid_v4(),
                ),
                ("traceparent".to_string(), format!("00-{trace_id}-{span_id}-00")),
            ];
        let grok_body = json!({
            "temporary": true, "modelName": "grok-4", "modelMode": "MODEL_MODE_GROK_4",
            "message": "ping", "fileAttachments": [], "imageAttachments": [],
            "disableSearch": false, "enableImageGeneration": false,
            "returnImageBytes": false, "returnRawGrokInXaiRequest": false,
            "enableImageStreaming": false, "imageGenerationCount": 0,
            "forceConcise": false, "toolOverrides": {}, "enableSideBySide": true,
            "sendFinalMetadata": true, "isReasoning": false,
            "disableTextFollowUps": true, "disableMemory": true,
            "forceSideBySide": false, "isAsyncChat": false,
            "disableSelfHarmShortCircuit": false,
        });
        let status = match openproxy_providers::grok_tls_client::grok_tls_fetch(
            "https://grok.com/rest/app-chat/conversations/new",
            "POST",
            &grok_headers,
            Some(grok_body.to_string().into_bytes()),
            std::time::Duration::from_millis(10_000),
        )
        .await
        {
            Ok(r) => r.status,
            Err(e) => return Json(json!({"valid": false, "error": e.to_string()})).into_response(),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({
            "valid": valid,
            "error": if valid { Value::Null } else {
                json!("Invalid SSO cookie — re-paste from grok.com DevTools → Cookies → sso")
            },
        }))
        .into_response();
    }

    // ── perplexity-web (oracle validate route.js perplexity-web case) ──
    if provider == "perplexity-web" {
        let token = api_key
            .strip_prefix("__Secure-next-auth.session-token=")
            .unwrap_or(&api_key);
        let status = match validate_probe_post_status(
            &client,
            "https://www.perplexity.ai/rest/sse/perplexity_ask",
            &[
                ("Content-Type", "application/json".to_string()),
                ("Accept", "text/event-stream".to_string()),
                ("Origin", "https://www.perplexity.ai".to_string()),
                ("Referer", "https://www.perplexity.ai/".to_string()),
                (
                    "User-Agent",
                    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36".to_string(),
                ),
                ("X-App-ApiClient", "default".to_string()),
                ("X-App-ApiVersion", "2.18".to_string()),
                (
                    "Cookie",
                    format!("__Secure-next-auth.session-token={token}"),
                ),
            ],
            &json!({
                "query_str": "ping",
                "params": {
                    "query_str": "ping", "search_focus": "internet", "mode": "concise",
                    "model_preference": "pplx_pro", "sources": ["web"], "attachments": [],
                    "frontend_uuid": openproxy_db::sqlite_store::new_uuid_v4(),
                    "frontend_context_uuid": openproxy_db::sqlite_store::new_uuid_v4(),
                    "version": "2.18", "language": "en-US", "timezone": "UTC",
                    "search_recency_filter": Value::Null, "is_incognito": true,
                    "use_schematized_api": true, "last_backend_uuid": Value::Null,
                },
            }),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({
            "valid": valid,
            "error": if valid { Value::Null } else {
                json!("Invalid session cookie — re-paste __Secure-next-auth.session-token from perplexity.ai")
            },
        }))
        .into_response();
    }

    // ── qoder / qoder-cn: PAT exchange lives in providers slice;
    // honest explicit failure (no fake verdict) ──
    if matches!(provider.as_str(), "qoder" | "qoder-cn") {
        return Json(json!({
            "valid": false,
            "error": "Qoder PAT validation requires the job-token exchange (providers qoder_models); use provider test after saving the connection",
        }))
        .into_response();
    }

    // ── commandcode (oracle validate route.js commandcode case) ──
    if provider == "commandcode" {
        let model = "deepseek/deepseek-v4-pro";
        let payload =
            openproxy_translate::openai::openai_to_commandcode::openai_to_command_code_request(
                &json!(model),
                &json!({
                    "messages": [{"role": "user", "content": "ping"}],
                    "max_tokens": 1,
                    "stream": false,
                }),
                &json!(false),
                &json!({}),
                &json!({
                    "now": std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    "uuid": openproxy_db::sqlite_store::new_uuid_v4(),
                    "cwd": std::env::current_dir()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    "platform": std::env::consts::OS,
                }),
            );
        let payload = match payload {
            Ok(p) => p,
            Err(e) => {
                return Json(json!({"valid": false, "error": e})).into_response();
            }
        };
        let thread_id = payload
            .get("threadId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let headers = openproxy_core::commandcode_headers::build_command_code_headers(
            Some(&api_key),
            thread_id.as_deref(),
            None,
        );
        let header_refs: Vec<(&str, String)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        let status = match validate_probe_post_status(
            &client,
            "https://api.commandcode.ai/alpha/generate",
            &header_refs,
            &payload,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({
            "valid": valid,
            "error": if valid { Value::Null } else { json!("Invalid API key") },
        }))
        .into_response();
    }

    // ── fal-ai ──
    if provider == "fal-ai" {
        let status = match validate_probe_get_status(
            &client,
            "https://api.fal.ai/v1/models?limit=1",
            &[("Authorization", format!("Key {api_key}"))],
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = (200..300).contains(&status);
        let error = if valid {
            Value::Null
        } else if status == 401 || status == 403 {
            Value::String("Invalid API key".to_string())
        } else {
            Value::String(format!("Unable to verify API key (Fal returned {status})"))
        };
        return Json(json!({"valid": valid, "error": error})).into_response();
    }

    // ── openai / vercel-ai-gateway ──
    if provider == "openai" {
        return match validate_probe_get_status(&client, "https://api.openai.com/v1/models", &[("Authorization", bearer.clone())]).await {
            Ok(status) => Json(json!({"valid": (200..300).contains(&status), "error": if (200..300).contains(&status) { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response(),
            Err(e) => validate_network(&e),
        };
    }
    if provider == "vercel-ai-gateway" {
        return match validate_probe_get_status(&client, "https://ai-gateway.vercel.sh/v1/models", &[("Authorization", bearer.clone())]).await {
            Ok(status) => Json(json!({"valid": (200..300).contains(&status), "error": if (200..300).contains(&status) { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response(),
            Err(e) => validate_network(&e),
        };
    }

    // ── anthropic ──
    if provider == "anthropic" {
        let status = match validate_probe_post_status(
            &client,
            "https://api.anthropic.com/v1/messages",
            &[
                ("x-api-key", api_key.clone()),
                ("anthropic-version", "2023-06-01".to_string()),
                ("content-type", "application/json".to_string()),
            ],
            &json!({"model":"claude-3-haiku-20240307","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── gemini ──
    if provider == "gemini" {
        let url = format!("https://generativelanguage.googleapis.com/v1/models?key={api_key}");
        return match validate_probe_get_status(&client, &url, &[]).await {
            Ok(status) => Json(json!({"valid": (200..300).contains(&status), "error": if (200..300).contains(&status) { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response(),
            Err(e) => validate_network(&e),
        };
    }

    // ── openrouter ──
    if provider == "openrouter" {
        return match validate_probe_get_status(&client, "https://openrouter.ai/api/v1/models", &[("Authorization", bearer.clone())]).await {
            Ok(status) => Json(json!({"valid": (200..300).contains(&status), "error": if (200..300).contains(&status) { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response(),
            Err(e) => validate_network(&e),
        };
    }

    // ── nous ──
    if provider == "nous" {
        let probe = nous_core::create_nous_api_key_probe(&Value::String(api_key.clone()));
        let status = match validate_probe_post_status(
            &client,
            probe.url,
            &[
                ("Authorization", probe.authorization.clone()),
                ("Content-Type", probe.content_type.to_string()),
            ],
            &serde_json::from_str::<Value>(probe.body).unwrap_or_else(|_| json!({})),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let status_v = Value::Number(serde_json::Number::from(status as i64));
        let valid = nous_core::is_nous_api_key_accepted(&status_v);
        let error = if valid {
            Value::Null
        } else {
            Value::String(nous_core::get_nous_api_key_validation_error(&status_v))
        };
        return Json(json!({"valid": valid, "error": error})).into_response();
    }

    // ── oracle POST probe group (glm/kimi/minimax/alicode*/volcengine/byteplus) ──
    if let Some((url, model)) = openai_format_probe_url(&provider) {
        let status = match validate_probe_post_status(
            &client,
            url,
            &[("Authorization", bearer.clone()), ("content-type", "application/json".to_string())],
            &json!({"model": model, "max_tokens": 1, "messages":[{"role":"user","content":"test"}]}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }
    if let Some((url, model)) = anthropic_compatible_probe_url(&provider) {
        let status = match validate_probe_post_status(
            &client,
            url,
            &[
                ("x-api-key", api_key.clone()),
                ("anthropic-version", "2023-06-01".to_string()),
                ("content-type", "application/json".to_string()),
            ],
            &json!({"model": model, "max_tokens": 1, "messages":[{"role":"user","content":"test"}]}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── opencode-go ──
    if provider == "opencode-go" {
        let status = match validate_probe_post_status(
            &client,
            "https://opencode.ai/inference/go/openai/v1/chat/completions",
            &[("Content-Type", "application/json".to_string()), ("Authorization", bearer.clone())],
            &json!({"model": openai_style_default_model("opencode-go"), "messages":[{"role":"user","content":"ping"}], "max_tokens": 1, "stream": false}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── deepgram ──
    if provider == "deepgram" {
        let status = match validate_probe_get_status(
            &client,
            "https://api.deepgram.com/v1/projects",
            &[("Authorization", format!("Token {api_key}"))],
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = (200..300).contains(&status);
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── blackbox ──
    if provider == "blackbox" {
        let status = match validate_probe_post_status(
            &client,
            "https://api.blackbox.ai/chat/completions",
            &[("Authorization", bearer.clone()), ("Content-Type", "application/json".to_string())],
            &json!({"model":"gpt-4o","messages":[{"role":"user","content":"test"}],"max_tokens":10}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status == 200 || status == 400;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── vertex / vertex-partner ──
    if provider == "vertex" || provider == "vertex-partner" {
        let sa_json = serde_json::from_str::<Value>(&api_key)
            .ok()
            .filter(|v| v.get("type").and_then(Value::as_str) == Some("service_account"));
        if let Some(sa) = sa_json {
            let valid = sa
                .get("client_email")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                && sa
                    .get("private_key")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                && sa
                    .get("project_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
            return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
        }
        let url = format!(
            "https://aiplatform.googleapis.com/v1/publishers/google/models/__probe__:generateContent?key={api_key}"
        );
        let status = match validate_probe_post_status(
            &client,
            &url,
            &[("Content-Type", "application/json".to_string())],
            &json!({}),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = status != 401 && status != 403;
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── generic GET validateUrl group (oracle endpoints map) ──
    if is_generic_get_validate_provider(&provider) {
        let Some(url) = generic_validate_get_url(&provider, &body) else {
            return err(StatusCode::BAD_REQUEST, "Provider validation not supported");
        };
        let mut headers: Vec<(&str, String)> = Vec::new();
        if !api_key.is_empty() {
            headers.push(("Authorization", bearer.clone()));
        }
        let status = match validate_probe_get_status(&client, &url, &headers).await {
            Ok(s) => s,
            Err(e) => return validate_network(&e),
        };
        let valid = if provider == "xai" {
            status == 200 || status == 403
        } else if provider == "xiaomi-tokenplan" {
            status != 401
        } else {
            (200..300).contains(&status)
        };
        return Json(json!({"valid": valid, "error": if valid { Value::Null } else { Value::String("Invalid API key".to_string()) }})).into_response();
    }

    // ── default: unsupported / no sourced probe ──
    // Oracle default tries PROVIDERS registry probe when config exists; we do
    // not have that registry here, so return explicit 400 rather than guess.
    let _ = api_key;
    err(StatusCode::BAD_REQUEST, "Provider validation not supported")
}

// SLICE:TEST
// ── provider test / test-batch ─────────────────────────────────────────────

#[derive(Deserialize, Default)]
pub struct TestBatchBody {
    mode: Option<String>,
    #[serde(rename = "providerId")]
    provider_id: Option<String>,
}

fn probe_psd(conn: &Value) -> &Value {
    conn.get("providerSpecificData").unwrap_or(&Value::Null)
}

fn probe_connection_name(conn: &Value) -> String {
    for k in ["name", "email", "provider"] {
        if let Some(s) = conn.get(k).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    "unknown".to_string()
}

fn probe_invalid(msg: impl Into<String>) -> (bool, Option<String>) {
    (false, Some(msg.into()))
}

fn probe_valid() -> (bool, Option<String>) {
    (true, None)
}

async fn probe_get_status(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
) -> Result<u16, String> {
    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(*k, v.clone());
    }
    req.send()
        .await
        .map(|r| r.status().as_u16())
        .map_err(|e| network_error_message(&e))
}

async fn probe_post_status(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
    body: Value,
) -> Result<u16, String> {
    let mut req = client.post(url);
    for (k, v) in headers {
        req = req.header(*k, v.clone());
    }
    req.json(&body)
        .send()
        .await
        .map(|r| r.status().as_u16())
        .map_err(|e| network_error_message(&e))
}

fn probe_models_ok(status: u16) -> (bool, Option<String>) {
    if (200..300).contains(&status) {
        probe_valid()
    } else {
        probe_invalid("Invalid API key")
    }
}

fn probe_api_key_non_401_403(status: u16, invalid_msg: &str) -> (bool, Option<String>) {
    if status != 401 && status != 403 {
        probe_valid()
    } else {
        probe_invalid(invalid_msg)
    }
}

async fn probe_api_key_connection(conn: &Value) -> (bool, Option<String>, u32) {
    let start = Instant::now();
    let provider = conn
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let api_key = conn
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Web-cookie providers (oracle testUtils.js:585-590): identity
    // probe is the only meaningful test; inconclusive (Unknown)
    // keeps the connection valid so a network hiccup cannot mark a
    // healthy session broken.
    if openproxy_auth::web_identity::has_web_identity_probe(provider) {
        let identity = crate::web_login_routes::probe_identity(provider, api_key).await;
        let latency_ms = start.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
        return match identity.status {
            openproxy_auth::web_identity::IdentityStatus::Valid => (true, None, latency_ms),
            openproxy_auth::web_identity::IdentityStatus::Invalid => {
                (false, identity.error, latency_ms)
            }
            openproxy_auth::web_identity::IdentityStatus::Unknown => (
                true,
                Some(format!(
                    "Could not verify the session: {}",
                    identity.error.unwrap_or_default()
                )),
                latency_ms,
            ),
        };
    }
    let psd = probe_psd(conn);
    let client = match http_client(10_000) {
        Ok(c) => c,
        Err(e) => return (false, Some(e), 0),
    };
    let bearer = format!("Bearer {api_key}");

    let (valid, error) = if core_constants::is_openai_compatible_provider(provider) {
        let models_base = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if models_base.trim().is_empty() {
            probe_invalid("Missing base URL")
        } else {
            let url = format!("{}/models", strip_one_slash(models_base.trim()));
            match probe_get_status(&client, &url, &[("Authorization", bearer.clone())]).await {
                Ok(status) if (200..300).contains(&status) => probe_valid(),
                Ok(_) => probe_invalid("Invalid API key or base URL"),
                Err(e) => probe_invalid(e),
            }
        }
    } else if core_constants::is_anthropic_compatible_provider(provider) {
        let models_base = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if models_base.trim().is_empty() {
            probe_invalid("Missing base URL")
        } else {
            let mut base = strip_one_slash(models_base.trim()).to_string();
            if base.ends_with("/messages") {
                base.truncate(base.len().saturating_sub(9));
            }
            let url = format!("{base}/v1/messages");
            let model = conn
                .get("defaultModel")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("claude-3-haiku-20240307");
            let body = json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{"role":"user","content":"test"}]
            });
            match probe_post_status(
                &client,
                &url,
                &[
                    ("x-api-key", api_key.to_string()),
                    ("anthropic-version", "2023-06-01".to_string()),
                    ("content-type", "application/json".to_string()),
                    ("Authorization", bearer.clone()),
                ],
                body,
            )
            .await
            {
                Ok(status) => probe_api_key_non_401_403(status, "Invalid API key or base URL"),
                Err(e) => probe_invalid(e),
            }
        }
    } else {
        match provider {
            "openai" => match probe_get_status(&client, "https://api.openai.com/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "anthropic" => match probe_post_status(
                &client,
                "https://api.anthropic.com/v1/messages",
                &[
                    ("x-api-key", api_key.to_string()),
                    ("anthropic-version", "2023-06-01".to_string()),
                    ("content-type", "application/json".to_string()),
                ],
                json!({"model":"claude-3-haiku-20240307","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
            )
            .await
            {
                Ok(status) => if status != 401 { probe_valid() } else { probe_invalid("Invalid API key") },
                Err(e) => probe_invalid(e),
            },
            "gemini" => {
                let url = format!("https://generativelanguage.googleapis.com/v1/models?key={api_key}");
                match probe_get_status(&client, &url, &[]).await {
                    Ok(status) => probe_models_ok(status),
                    Err(e) => probe_invalid(e),
                }
            }
            "openrouter" => match probe_get_status(&client, "https://openrouter.ai/api/v1/auth/key", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "nous" => {
                let probe = nous_core::create_nous_api_key_probe(&Value::String(api_key.to_string()));
                let status_res = client
                    .post(probe.url)
                    .header("Authorization", probe.authorization)
                    .header("Content-Type", probe.content_type)
                    .body(probe.body)
                    .send()
                    .await;
                match status_res {
                    Ok(r) => {
                        let status = r.status().as_u16() as i64;
                        let status_v = Value::from(status);
                        if nous_core::is_nous_api_key_accepted(&status_v) {
                            probe_valid()
                        } else {
                            probe_invalid(nous_core::get_nous_api_key_validation_error(&status_v))
                        }
                    }
                    Err(e) => probe_invalid(network_error_message(&e)),
                }
            }
            "deepseek" => match probe_get_status(&client, "https://api.deepseek.com/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "groq" => match probe_get_status(&client, "https://api.groq.com/openai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "mistral" => match probe_get_status(&client, "https://api.mistral.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "xai" => match probe_get_status(&client, "https://api.x.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "perplexity" => match probe_get_status(&client, "https://api.perplexity.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "together" => match probe_get_status(&client, "https://api.together.xyz/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "fireworks" => match probe_get_status(&client, "https://api.fireworks.ai/inference/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "cerebras" => match probe_get_status(&client, "https://api.cerebras.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "cohere" => match probe_get_status(&client, "https://api.cohere.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "nebius" => match probe_get_status(&client, "https://api.studio.nebius.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "siliconflow" => match probe_get_status(&client, "https://api.siliconflow.com/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "hyperbolic" => match probe_get_status(&client, "https://api.hyperbolic.xyz/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "nvidia" => match probe_get_status(&client, "https://integrate.api.nvidia.com/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "ollama" => match probe_get_status(&client, "https://ollama.com/api/tags", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "ollama-local" => {
                let host = psd
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("http://localhost:11434");
                let host = strip_one_slash(host);
                let url = format!("{host}/api/tags");
                match probe_get_status(&client, &url, &[]).await {
                    Ok(status) if (200..300).contains(&status) => probe_valid(),
                    Ok(_) => probe_invalid(format!("Ollama not reachable at {host}")),
                    Err(e) => probe_invalid(e),
                }
            }
            "cloudflare-ai" => {
                let account_id = psd.get("accountId").and_then(Value::as_str).unwrap_or_default();
                if account_id.trim().is_empty() {
                    probe_invalid("Missing Account ID")
                } else {
                    let url = format!("https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1/chat/completions");
                    match probe_post_status(
                        &client,
                        &url,
                        &[("Authorization", bearer.clone()), ("Content-Type", "application/json".to_string())],
                        json!({"model":"@cf/meta/llama-3.1-8b-instruct","messages":[{"role":"user","content":"test"}],"max_tokens":1}),
                    )
                    .await
                    {
                        Ok(status) => if status != 401 && status != 403 && status != 404 { probe_valid() } else { probe_invalid("Invalid API token or Account ID") },
                        Err(e) => probe_invalid(e),
                    }
                }
            }
            "azure" => {
                let endpoint = psd.get("azureEndpoint").and_then(Value::as_str).unwrap_or_default().trim().trim_end_matches('/').to_string();
                let deployment = psd.get("deployment").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).unwrap_or("gpt-4");
                let api_version = psd.get("apiVersion").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).unwrap_or("2024-10-01-preview");
                if endpoint.is_empty() {
                    probe_invalid("Missing Azure endpoint")
                } else {
                    let url = format!("{endpoint}/openai/deployments/{deployment}/chat/completions?api-version={api_version}");
                    let mut headers = vec![
                        ("api-key", api_key.to_string()),
                        ("Content-Type", "application/json".to_string()),
                    ];
                    if let Some(org) = psd.get("organization").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        headers.push(("OpenAI-Organization", org.to_string()));
                    }
                    match probe_post_status(&client, &url, &headers, json!({"messages":[{"role":"user","content":"test"}],"max_completion_tokens":1})).await {
                        Ok(status) => probe_api_key_non_401_403(status, "Invalid API key or Azure configuration"),
                        Err(e) => probe_invalid(e),
                    }
                }
            }
            "glm" => match probe_post_status(
                &client,
                "https://api.z.ai/api/anthropic/v1/messages",
                &[
                    ("x-api-key", api_key.to_string()),
                    ("anthropic-version", "2023-06-01".to_string()),
                    ("content-type", "application/json".to_string()),
                ],
                json!({"model":"glm-4.7","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
            )
            .await
            {
                Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                Err(e) => probe_invalid(e),
            },
            "glm-cn" => match probe_post_status(
                &client,
                "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
                &[("Authorization", bearer.clone()), ("content-type", "application/json".to_string())],
                json!({"model":"glm-4.7","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
            )
            .await
            {
                Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                Err(e) => probe_invalid(e),
            },
            "minimax" | "minimax-cn" => {
                let url = if provider == "minimax" {
                    "https://api.minimax.io/anthropic/v1/messages"
                } else {
                    "https://api.minimaxi.com/anthropic/v1/messages"
                };
                match probe_post_status(
                    &client,
                    url,
                    &[
                        ("x-api-key", api_key.to_string()),
                        ("anthropic-version", "2023-06-01".to_string()),
                        ("content-type", "application/json".to_string()),
                    ],
                    json!({"model":"minimax-m2","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
                )
                .await
                {
                    Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                    Err(e) => probe_invalid(e),
                }
            }
            "kimi" => match probe_post_status(
                &client,
                "https://api.kimi.com/coding/v1/messages",
                &[
                    ("x-api-key", api_key.to_string()),
                    ("anthropic-version", "2023-06-01".to_string()),
                    ("content-type", "application/json".to_string()),
                ],
                json!({"model":"kimi-latest","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
            )
            .await
            {
                Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                Err(e) => probe_invalid(e),
            },
            "volcengine-ark" | "byteplus" => {
                let url = if provider == "volcengine-ark" {
                    "https://ark.cn-beijing.volces.com/api/v3/chat/completions"
                } else {
                    "https://ark.ap-southeast.bytepluses.com/api/v3/chat/completions"
                };
                match probe_post_status(
                    &client,
                    url,
                    &[("Authorization", bearer.clone()), ("content-type", "application/json".to_string())],
                    json!({"model":"doubao-seed-1-6-250615","max_tokens":1,"messages":[{"role":"user","content":"test"}]}),
                )
                .await
                {
                    Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                    Err(e) => probe_invalid(e),
                }
            }
            "fal-ai" => match probe_get_status(&client, "https://api.fal.ai/v1/models?limit=1", &[("Authorization", format!("Key {api_key}"))]).await {
                Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                Err(e) => probe_invalid(e),
            },
            "deepgram" => match probe_get_status(&client, "https://api.deepgram.com/v1/projects", &[("Authorization", format!("Token {api_key}"))]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "assemblyai" => match probe_get_status(&client, "https://api.assemblyai.com/v1/account", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "nanobanana" => match probe_get_status(&client, "https://api.nanobananaapi.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "chutes" => match probe_get_status(&client, "https://llm.chutes.ai/v1/models", &[("Authorization", bearer.clone())]).await {
                Ok(status) => probe_models_ok(status),
                Err(e) => probe_invalid(e),
            },
            "opencode-go" => match probe_post_status(
                &client,
                "https://opencode.ai/inference/go/openai/v1/chat/completions",
                &[("Authorization", bearer.clone()), ("Content-Type", "application/json".to_string())],
                json!({"model":"kimi-k2.5","messages":[{"role":"user","content":"ping"}],"max_tokens":1,"stream":false}),
            )
            .await
            {
                Ok(status) => probe_api_key_non_401_403(status, "Invalid API key"),
                Err(e) => probe_invalid(e),
            },
            _ => probe_invalid("Provider test not supported"),
        }
    };

    let latency_ms = start.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
    (valid, error, latency_ms)
}

fn probe_update_payload(valid: bool, error: Option<&str>) -> Value {
    json!({
        "testStatus": if valid { "active" } else { "error" },
        "lastError": if valid { Value::Null } else { Value::String(error.unwrap_or("Unknown error").to_string()) },
        "lastErrorAt": if valid { Value::Null } else { Value::String(iso_now()) },
    })
}

async fn probe_test_connection_core(
    state: &AppState,
    id: &str,
) -> Result<Value, (StatusCode, String)> {
    let conn = state
        .store
        .get_provider_connection_by_id(id)
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to test connection".to_string(),
            )
        })?
        .ok_or((StatusCode::NOT_FOUND, "Connection not found".to_string()))?;

    let auth_type = conn
        .get("authType")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (valid, error, latency_ms, refreshed, should_update) =
        if auth_type == "apikey" || auth_type == "cookie" {
            let (v, e, ms) = probe_api_key_connection(&conn).await;
            (v, e, ms, false, true)
        } else {
            (
                false,
                Some("Provider test not supported for OAuth in Rust server yet".to_string()),
                0,
                false,
                true,
            )
        };

    if should_update {
        let payload = probe_update_payload(valid, error.as_deref());
        state
            .store
            .update_provider_connection(id, &payload)
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to test connection".to_string(),
                )
            })?;
    }

    Ok(json!({
        "valid": valid,
        "error": error,
        "refreshed": refreshed,
        "latencyMs": latency_ms,
        "testedAt": iso_now(),
    }))
}

/// POST /api/providers/{id}/test
pub async fn provider_test(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match probe_test_connection_core(&state, &id).await {
        Ok(v) => {
            // oracle single route returns only valid/error/refreshed
            Json(json!({
                "valid": v.get("valid").cloned().unwrap_or(Value::Bool(false)),
                "error": v.get("error").cloned().unwrap_or(Value::Null),
                "refreshed": v.get("refreshed").cloned().unwrap_or(Value::Bool(false)),
            }))
            .into_response()
        }
        Err((status, msg)) => err(status, &msg),
    }
}

/// POST /api/providers/test-batch
pub async fn test_batch(
    State(state): State<AppState>,
    Json(body): Json<TestBatchBody>,
) -> Response {
    let Some(mode) = body.mode.as_deref().filter(|s| !s.is_empty()) else {
        return err(StatusCode::BAD_REQUEST, "mode is required");
    };
    let valid_mode = matches!(
        mode,
        "provider" | "oauth" | "free" | "apikey" | "compatible" | "all"
    );
    if !valid_mode {
        return err(
            StatusCode::BAD_REQUEST,
            "Invalid mode. Use: provider, oauth, free, apikey, compatible, all",
        );
    }
    let provider_id = body.provider_id.clone();

    let all_connections = match state.store.get_provider_connections(None, Some(true)) {
        Ok(v) => v,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Batch test failed"),
    };

    let connections_to_test: Vec<Value> = all_connections
        .into_iter()
        .filter(|c| {
            let pid = c
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let pid_v = c.get("provider").cloned().unwrap_or(Value::Null);
            let auth_group = openproxy_providers::providers_test_batch::get_auth_group(
                &pid_v,
                Some(c),
                &[],
                &[],
                &[],
            );
            match mode {
                "provider" => provider_id.as_deref().is_some_and(|wanted| wanted == pid),
                "oauth" => auth_group == "oauth",
                "free" => auth_group == "free",
                "apikey" => auth_group == "apikey",
                "compatible" => {
                    openproxy_providers::providers_test_batch::is_compatible_provider(&pid_v)
                }
                "all" => true,
                _ => false,
            }
        })
        .collect();

    if connections_to_test.is_empty() {
        return Json(json!({
            "mode": mode,
            "providerId": provider_id,
            "results": [],
            "summary": {"total": 0, "passed": 0, "failed": 0},
            "testedAt": iso_now(),
        }))
        .into_response();
    }

    let mut results: Vec<Value> = Vec::with_capacity(connections_to_test.len());
    for conn in &connections_to_test {
        let conn_id = conn
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let provider = conn
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let pid_v = conn.get("provider").cloned().unwrap_or(Value::Null);
        let auth_group = openproxy_providers::providers_test_batch::get_auth_group(
            &pid_v,
            Some(conn),
            &[],
            &[],
            &[],
        );
        let auth_type = conn
            .get("authType")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .unwrap_or_else(|| auth_group.clone());
        let connection_name = probe_connection_name(conn);

        match probe_test_connection_core(&state, &conn_id).await {
            Ok(data) => {
                let valid = data.get("valid").and_then(Value::as_bool).unwrap_or(false);
                let error = data.get("error").cloned().unwrap_or(Value::Null);
                let tested_at = data
                    .get("testedAt")
                    .cloned()
                    .unwrap_or_else(|| Value::String(iso_now()));
                let diagnosis = if valid {
                    Value::Null
                } else {
                    let msg = error.as_str().unwrap_or("").to_string();
                    let is_network = msg.contains("timeout")
                        || msg.to_ascii_lowercase().contains("network")
                        || msg.to_ascii_lowercase().contains("connection")
                        || msg.to_ascii_lowercase().contains("dns");
                    if is_network {
                        json!({"type":"network_error","source":"local","code":Value::Null,"message":msg})
                    } else {
                        Value::Null
                    }
                };
                results.push(json!({
                    "provider": provider,
                    "connectionId": conn_id,
                    "connectionName": connection_name,
                    "authType": auth_type,
                    "valid": valid,
                    "latencyMs": data.get("latencyMs").cloned().unwrap_or(Value::from(0)),
                    "error": error,
                    "diagnosis": diagnosis,
                    "statusCode": Value::Null,
                    "testedAt": tested_at,
                }));
            }
            Err((status, msg)) if status == StatusCode::NOT_FOUND => {
                // should not happen (we listed active connections), but keep oracle-ish shape
                results.push(json!({
                    "provider": provider,
                    "connectionId": conn_id,
                    "connectionName": connection_name,
                    "authType": auth_type,
                    "valid": false,
                    "latencyMs": 0,
                    "error": msg,
                    "diagnosis": {"type":"network_error","source":"local","code":Value::Null,"message":"Connection not found"},
                    "statusCode": Value::Null,
                    "testedAt": iso_now(),
                }));
            }
            Err((_status, msg)) => {
                results.push(json!({
                    "provider": provider,
                    "connectionId": conn_id,
                    "connectionName": connection_name,
                    "authType": auth_type,
                    "valid": false,
                    "latencyMs": 0,
                    "error": msg,
                    "diagnosis": {"type":"network_error","source":"local","code":Value::Null,"message":"Batch test failed"},
                    "statusCode": Value::Null,
                    "testedAt": iso_now(),
                }));
            }
        }
    }

    let passed = results
        .iter()
        .filter(|r| r.get("valid").and_then(Value::as_bool).unwrap_or(false))
        .count();
    let total = results.len();
    let failed = total.saturating_sub(passed);

    Json(json!({
        "mode": mode,
        "providerId": provider_id,
        "results": results,
        "testedAt": iso_now(),
        "summary": {"total": total, "passed": passed, "failed": failed},
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_update_payload_shapes_match_oracle() {
        let ok = probe_update_payload(true, None);
        assert_eq!(ok["testStatus"], "active");
        assert!(ok["lastError"].is_null());
        assert!(ok["lastErrorAt"].is_null());

        let err = probe_update_payload(false, Some("boom"));
        assert_eq!(err["testStatus"], "error");
        assert_eq!(err["lastError"], "boom");
        assert!(err["lastErrorAt"].as_str().is_some());
    }

    #[test]
    fn default_pricing_comes_from_usage_single_copy() {
        // Round 54 dedup: defaults used to re-embed usage's
        // pricing-data.json. Output must stay byte-identical to the
        // usage crate's PROVIDER_PRICING table.
        let defaults = default_pricing();
        assert!(defaults.as_object().is_some_and(|o| !o.is_empty()));
        assert_eq!(
            serde_json::to_string(&defaults).unwrap(),
            serde_json::to_string(&openproxy_usage::pricing::table_provider_pricing()).unwrap()
        );
        // Merge with no user overrides is the identity on defaults.
        assert_eq!(merge_pricing(&defaults, &Map::new()), defaults);
    }

    #[test]
    fn probe_connection_name_falls_back() {
        let conn = json!({"provider":"openai"});
        assert_eq!(probe_connection_name(&conn), "openai");
        let conn2 = json!({"name":"My Conn","provider":"openai"});
        assert_eq!(probe_connection_name(&conn2), "My Conn");
    }
}
