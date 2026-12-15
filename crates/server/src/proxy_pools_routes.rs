//! `/api/proxy-pools` and `/api/proxy-pools/{id}` route handlers —
//! mirrors `js/9router/src/app/api/proxy-pools/route.js` and
//! `proxy-pools/[id]/route.js`. Persistence goes through
//! `openproxy_db::SqliteStore`'s `proxyPools` repo
//! (`get_proxy_pools` / `get_proxy_pool_by_id` / `create_proxy_pool` /
//! `update_proxy_pool` / `delete_proxy_pool`).
//! The deploy subroutes (`vercel-deploy`, `cloudflare-deploy`,
//! `deno-deploy`, `netlify-deploy`) and `[id]/test` live below the
//! CRUD handlers in this module.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use openproxy_core::upstream_body::{read_body_capped, read_json_capped, MAX_UPSTREAM_BODY_BYTES};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

const VALID_PROXY_TYPES: [&str; 5] = ["http", "vercel", "cloudflare", "deno", "netlify"];

fn err(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn err_msg(status: StatusCode, msg: &str) -> Response {
    err(status, json!({"error": msg}))
}

/// `toBoolean` in the JS route: only the exact strings "true"/"false"
/// map to a boolean; anything else (including missing) is `undefined`.
fn to_boolean(value: Option<&str>) -> Option<bool> {
    match value {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

fn as_trimmed_string(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// `normalizeProxyPoolInput` — create path. Returns Err with the
/// `{error}` body the JS route sends as 400.
fn normalize_proxy_pool_input(body: &Value) -> Result<Value, Value> {
    let name = as_trimmed_string(body.get("name"));
    let proxy_url = as_trimmed_string(body.get("proxyUrl"));
    let no_proxy = as_trimmed_string(body.get("noProxy"));
    // JS: `body?.isActive === undefined ? true : body.isActive === true`
    // — absent (or a non-object body) defaults to active; any present
    // non-`true` value (null, false, "yes", 1) is inactive.
    let is_active = match body.get("isActive") {
        None => true,
        Some(v) => v == &Value::Bool(true),
    };
    let strict_proxy = body.get("strictProxy") == Some(&Value::Bool(true));
    let ty = body
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| VALID_PROXY_TYPES.contains(t))
        .unwrap_or("http");

    if name.is_empty() {
        return Err(json!({"error": "Name is required"}));
    }
    if proxy_url.is_empty() {
        return Err(json!({"error": "Proxy URL is required"}));
    }
    Ok(json!({
        "name": name,
        "proxyUrl": proxy_url,
        "noProxy": no_proxy,
        "isActive": is_active,
        "strictProxy": strict_proxy,
        "type": ty,
    }))
}

/// `normalizeProxyPoolUpdate` — update path. Only keys present on the
/// body are applied (`hasOwnProperty` semantics). Returns Err with the
/// `{error}` body for 400.
fn normalize_proxy_pool_update(body: &Value) -> Result<Value, Value> {
    let mut updates = Map::new();
    let Some(obj) = body.as_object() else {
        // JS: `hasOwnProperty` on a non-object body is false for every
        // key -> empty updates; still an object body is expected by
        // callers, mirror by treating missing keys as absent.
        return Ok(Value::Object(updates));
    };
    if obj.contains_key("name") {
        let name = as_trimmed_string(body.get("name"));
        if name.is_empty() {
            return Err(json!({"error": "Name is required"}));
        }
        updates.insert("name".into(), Value::String(name));
    }
    if obj.contains_key("proxyUrl") {
        let proxy_url = as_trimmed_string(body.get("proxyUrl"));
        if proxy_url.is_empty() {
            return Err(json!({"error": "Proxy URL is required"}));
        }
        updates.insert("proxyUrl".into(), Value::String(proxy_url));
    }
    if obj.contains_key("noProxy") {
        updates.insert(
            "noProxy".into(),
            Value::String(as_trimmed_string(body.get("noProxy"))),
        );
    }
    if obj.contains_key("isActive") {
        updates.insert(
            "isActive".into(),
            Value::Bool(body.get("isActive") == Some(&Value::Bool(true))),
        );
    }
    if obj.contains_key("strictProxy") {
        updates.insert(
            "strictProxy".into(),
            Value::Bool(body.get("strictProxy") == Some(&Value::Bool(true))),
        );
    }
    if obj.contains_key("type") {
        let ty = body
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| VALID_PROXY_TYPES.contains(t))
            .unwrap_or("http");
        updates.insert("type".into(), Value::String(ty.to_string()));
    }
    Ok(Value::Object(updates))
}

/// `buildUsageMap`: count provider connections per `proxyPoolId`.
fn bound_connection_counts(connections: &[Value]) -> std::collections::HashMap<String, usize> {
    let mut map = std::collections::HashMap::new();
    for c in connections {
        let Some(id) = c
            .get("providerSpecificData")
            .and_then(|psd| psd.get("proxyPoolId"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        *map.entry(id.to_string()).or_insert(0) += 1;
    }
    map
}

#[derive(Deserialize)]
pub struct PoolsQuery {
    #[serde(rename = "isActive")]
    pub is_active: Option<String>,
    #[serde(rename = "includeUsage")]
    pub include_usage: Option<String>,
}

// GET /api/proxy-pools — `?isActive=true|false` filter,
// `?includeUsage=true` enriches each pool with `boundConnectionCount`.
pub async fn pools_get(State(state): State<AppState>, Query(q): Query<PoolsQuery>) -> Response {
    let is_active = to_boolean(q.is_active.as_deref());
    let include_usage = q.include_usage.as_deref() == Some("true");

    let pools = match state.store.get_proxy_pools(is_active, None) {
        Ok(p) => p,
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch proxy pools",
            );
        }
    };

    if !include_usage {
        return Json(json!({"proxyPools": pools})).into_response();
    }

    let connections = match state.store.get_provider_connections(None, None) {
        Ok(c) => c,
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch proxy pools",
            );
        }
    };
    let usage = bound_connection_counts(&connections);
    let enriched: Vec<Value> = pools
        .iter()
        .map(|pool| {
            let mut obj = pool.as_object().cloned().unwrap_or_default();
            let count = pool
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| usage.get(id).copied())
                .unwrap_or(0);
            obj.insert("boundConnectionCount".into(), Value::from(count as u64));
            Value::Object(obj)
        })
        .collect();
    Json(json!({"proxyPools": enriched})).into_response()
}

// POST /api/proxy-pools — validate + create -> 201 {proxyPool}.
pub async fn pools_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let normalized = match normalize_proxy_pool_input(&body) {
        Ok(n) => n,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    match state.store.create_proxy_pool(&normalized) {
        Ok(pool) => (StatusCode::CREATED, Json(json!({"proxyPool": pool}))).into_response(),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create proxy pool",
        ),
    }
}

// GET /api/proxy-pools/{id}
pub async fn pool_get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_proxy_pool_by_id(&id) {
        Ok(Some(pool)) => Json(json!({"proxyPool": pool})).into_response(),
        Ok(None) => err_msg(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch proxy pool",
        ),
    }
}

// PUT /api/proxy-pools/{id} — partial update of present keys only.
pub async fn pool_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    match state.store.get_proxy_pool_by_id(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_msg(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update proxy pool",
            );
        }
    }
    let updates = match normalize_proxy_pool_update(&body) {
        Ok(u) => u,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    match state.store.update_proxy_pool(&id, &updates) {
        Ok(Some(pool)) => Json(json!({"proxyPool": pool})).into_response(),
        Ok(None) => err_msg(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update proxy pool",
        ),
    }
}

// DELETE /api/proxy-pools/{id} — 409 while provider connections are
// bound to the pool.
pub async fn pool_delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_proxy_pool_by_id(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_msg(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete proxy pool",
            );
        }
    }
    let connections = match state.store.get_provider_connections(None, None) {
        Ok(c) => c,
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete proxy pool",
            );
        }
    };
    let bound = connections
        .iter()
        .filter(|c| {
            c.get("providerSpecificData")
                .and_then(|psd| psd.get("proxyPoolId"))
                .and_then(Value::as_str)
                == Some(id.as_str())
        })
        .count();
    if bound > 0 {
        return err(
            StatusCode::CONFLICT,
            json!({"error": "Proxy pool is currently in use", "boundConnectionCount": bound}),
        );
    }
    match state.store.delete_proxy_pool(&id) {
        Ok(_) => Json(json!({"success": true})).into_response(),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete proxy pool",
        ),
    }
}

// ── Deploy + test subroutes ────────────────────────────────────────────────
//
// Ports of `js/9router/src/app/api/proxy-pools/{vercel,cloudflare,deno,
// netlify}-deploy/route.js` and `[id]/test/route.js` (+ `lib/network/
// proxyTest.js`). Live provider calls go through `reqwest` (real calls,
// real upstream errors surfaced — no fake success). Pure payload/error
// shaping reuses `openproxy_gateway::{vercel,netlify}_deploy` and
// `openproxy_core::network` (Netlify zip/sha helpers) where the JS does.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERCEL_API: &str = "https://api.vercel.com"; // vercel-deploy/route.js:4
const DENO_V2_API: &str = "https://api.deno.com/v2"; // deno-deploy/route.js:4
const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";
const NETLIFY_API: &str = "https://api.netlify.com/api/v1"; // netlifyRelay.js:18
const NETLIFY_FUNCTION_NAME: &str = "relay"; // netlifyRelay.js:19

/// `RELAY_WORKER_CODE` (cloudflare-deploy/route.js:5-47), verbatim.
const CLOUDFLARE_RELAY_WORKER_CODE: &str = r#"
export default {
  async fetch(request, env, ctx) {
    const target = request.headers.get("x-relay-target");
    const relayPath = request.headers.get("x-relay-path") || "/";

    if (!target) {
      return new Response(JSON.stringify({ error: "Missing x-relay-target header" }), {
        status: 400,
        headers: { "content-type": "application/json" },
      });
    }

    const targetUrl = target.replace(/\/$/, "") + relayPath;
    const newRequestInit = {
      method: request.method,
      headers: new Headers(request.headers),
    };

    if (request.method !== "GET" && request.method !== "HEAD") {
      newRequestInit.body = request.body;
      newRequestInit.duplex = "half";
    }

    newRequestInit.headers.delete("x-relay-target");
    newRequestInit.headers.delete("x-relay-path");
    newRequestInit.headers.delete("host");

    try {
      const response = await fetch(targetUrl, newRequestInit);
      return new Response(response.body, {
        status: response.status,
        headers: response.headers,
      });
    } catch (error) {
      return new Response(JSON.stringify({ error: error.message }), {
        status: 502,
        headers: { "content-type": "application/json" },
      });
    }
  },
};
"#;

/// `DENO_RELAY_CODE` (deno-deploy/route.js:6-45), verbatim.
const DENO_RELAY_CODE: &str = r#"Deno.serve(async (request) => {
  const target = request.headers.get("x-relay-target");
  const relayPath = request.headers.get("x-relay-path") || "/";

  if (!target) {
    return new Response(JSON.stringify({ error: "Missing x-relay-target header" }), {
      status: 400,
      headers: { "content-type": "application/json" },
    });
  }

  const targetUrl = target.replace(/\/$/, "") + relayPath;
  const newHeaders = new Headers(request.headers);
  newHeaders.delete("x-relay-target");
  newHeaders.delete("x-relay-path");
  newHeaders.delete("host");

  const init = {
    method: request.method,
    headers: newHeaders,
  };

  if (request.method !== "GET" && request.method !== "HEAD") {
    init.body = request.body;
    init.duplex = "half";
  }

  try {
    const response = await fetch(targetUrl, init);
    return new Response(response.body, {
      status: response.status,
      headers: response.headers,
    });
  } catch (error) {
    return new Response(JSON.stringify({ error: error.message }), {
      status: 502,
      headers: { "content-type": "application/json" },
    });
  }
});"#;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `Date.now().toString(36)` fallback stamp (JS routes).
fn base36_stamp(ms: i64) -> String {
    if ms == 0 {
        return "0".to_string();
    }
    let mut n = ms.unsigned_abs();
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize] as char);
        n /= 36;
    }
    if ms < 0 {
        out.push('-');
    }
    out.iter().rev().collect()
}

/// `relay-${Date.now().toString(36)}` (vercel:64, cloudflare:55, deno:52).
fn fallback_relay_name() -> String {
    format!("relay-{}", base36_stamp(now_ms()))
}

/// `body.projectName?.trim() || fallback` — non-strings and blank → fallback.
fn project_name_or(body: &Value, fallback: &str) -> String {
    let raw = body
        .get("projectName")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() {
        fallback.to_string()
    } else {
        raw.to_string()
    }
}

/// `body.<key>?.trim()` — missing/non-string → "".
fn trimmed_field(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

fn status_code(n: u16) -> StatusCode {
    StatusCode::from_u16(n).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Catch-all 500 body: `{error: error.message || "Deploy failed"}`
/// (each deploy route's final catch).
fn catch500(msg: &str) -> Response {
    err_msg(
        StatusCode::INTERNAL_SERVER_ERROR,
        if msg.is_empty() { "Deploy failed" } else { msg },
    )
}

/// `readError(res, fallback)` (netlify-deploy/route.js:21-24):
/// `data.message || data.error || fallback` over a JSON body.
fn read_error(data: &Value, fallback: &str) -> String {
    for key in ["message", "error"] {
        if let Some(s) = data.get(key).and_then(Value::as_str) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    fallback.to_string()
}

/// Parse an upstream body as JSON, `{}` on failure (JS `.catch(() => ({}))`).
fn json_or_empty(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|_| json!({}))
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .build()
        .map_err(|e| e.to_string())
}

fn persist_deploy(
    state: &AppState,
    name: &str,
    deploy_url: &str,
    ty: &str,
) -> Result<Value, String> {
    // JS `createProxyPool({name, proxyUrl, type, noProxy:"", isActive:true,
    // strictProxy:false})` in all four deploy routes.
    state.store.create_proxy_pool(&json!({
        "name": name,
        "proxyUrl": deploy_url,
        "type": ty,
        "noProxy": "",
        "isActive": true,
        "strictProxy": false,
    }))
}

fn created_deploy(pool: Value, deploy_url: &str) -> Response {
    (
        StatusCode::CREATED,
        Json(json!({"proxyPool": pool, "deployUrl": deploy_url})),
    )
        .into_response()
}

/// POST /api/proxy-pools/vercel-deploy — vercel-deploy/route.js:60-143.
pub async fn vercel_deploy(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    // Validation + payload reuse the gateway pure core (route.js:56-88).
    let (token, project_name) =
        match openproxy_gateway::vercel_deploy::validate_input(&body, now_ms()) {
            Ok(v) => v,
            Err((code, b)) => return err(status_code(code), b),
        };
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return catch500(&e),
    };
    let payload = openproxy_gateway::vercel_deploy::deploy_payload(&project_name);
    let res = client
        .post(format!("{VERCEL_API}/v13/deployments"))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return catch500(&e.to_string()),
    };
    let status = res.status().as_u16();
    let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return catch500(&e.to_string()),
    };
    if !(200..300).contains(&status) {
        // route.js:102-108 — `err.error?.message` via gateway upstream_error_body.
        return err(
            status_code(status),
            openproxy_gateway::vercel_deploy::upstream_error_body(&json_or_empty(&bytes)),
        );
    }
    let deployment = json_or_empty(&bytes);
    let deployment_id = deployment
        .get("id")
        .or_else(|| deployment.get("uid"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let project_id = deployment
        .get("projectId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&project_name)
        .to_string();
    // Disable deployment protection — fire-and-forget as in JS (route.js:115-122).
    let _ = client
        .patch(format!("{VERCEL_API}/v9/projects/{project_id}"))
        .bearer_auth(&token)
        .json(&json!({"ssoProtection": Value::Null}))
        .send()
        .await;
    // pollDeployment (route.js:43-57): 3s interval, 120s budget.
    let started = Instant::now();
    let ready_url = loop {
        let r = client
            .get(format!("{VERCEL_API}/v13/deployments/{deployment_id}"))
            .bearer_auth(&token)
            .send()
            .await;
        let r = match r {
            Ok(r) => r,
            Err(e) => return catch500(&e.to_string()),
        };
        let data = match read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES).await {
            Ok(d) => d,
            Err(e) => return catch500(&e.to_string()),
        };
        let ready_state = data.get("readyState").and_then(Value::as_str).unwrap_or("");
        match openproxy_gateway::vercel_deploy::poll_verdict(Some(ready_state)) {
            openproxy_gateway::vercel_deploy::PollVerdict::Ready => {
                break data
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
            }
            openproxy_gateway::vercel_deploy::PollVerdict::Failed => {
                return catch500(&openproxy_gateway::vercel_deploy::poll_failed_message(
                    ready_state,
                ));
            }
            openproxy_gateway::vercel_deploy::PollVerdict::Pending => {}
        }
        if started.elapsed() >= Duration::from_millis(120_000) {
            return catch500("Deployment timed out");
        }
        tokio::time::sleep(Duration::from_millis(3000)).await;
    };
    let deploy_url = openproxy_gateway::vercel_deploy::deploy_url(&ready_url);
    match persist_deploy(&state, &project_name, &deploy_url, "vercel") {
        Ok(pool) => created_deploy(pool, &deploy_url),
        Err(_) => catch500("Deploy failed"),
    }
}

/// POST /api/proxy-pools/cloudflare-deploy — cloudflare-deploy/route.js:50-145.
pub async fn cloudflare_deploy(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let account_id = trimmed_field(&body, "accountId");
    let api_token = trimmed_field(&body, "apiToken");
    if account_id.is_empty() || api_token.is_empty() {
        return err_msg(
            StatusCode::BAD_REQUEST,
            "Cloudflare Account ID and API Token are required",
        ); // route.js:57-59
    }
    let project_name = project_name_or(&body, &fallback_relay_name()); // route.js:55
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return catch500(&e),
    };
    let worker_url =
        format!("{CLOUDFLARE_API}/accounts/{account_id}/workers/scripts/{project_name}"); // route.js:62
    let form = reqwest::multipart::Form::new()
        .part(
            "index.js",
            reqwest::multipart::Part::bytes(CLOUDFLARE_RELAY_WORKER_CODE.as_bytes().to_vec())
                .file_name("index.js")
                .mime_str("application/javascript+module")
                .unwrap_or_else(|_| reqwest::multipart::Part::bytes(Vec::new())),
        )
        .part(
            "metadata",
            reqwest::multipart::Part::bytes(
                json!({"main_module": "index.js", "compatibility_date": "2024-03-20", "observability": {"enabled": true}})
                    .to_string()
                    .into_bytes(),
            )
            .file_name("metadata.json")
            .mime_str("application/json")
            .unwrap_or_else(|_| reqwest::multipart::Part::bytes(Vec::new())),
        );
    let res = match client
        .post(&worker_url)
        .bearer_auth(&api_token)
        .multipart(form)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return catch500(&e.to_string()),
    };
    let status = res.status().as_u16();
    let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return catch500(&e.to_string()),
    };
    if !(200..300).contains(&status) {
        // route.js:81-88 — `err.errors?.[0]?.message` or fallback.
        let e = json_or_empty(&bytes);
        let msg = e
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|x| x.get("message"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Failed to upload Worker to Cloudflare");
        return err_msg(status_code(status), msg);
    }
    // Enable workers.dev subdomain — failure is logged and ignored (route.js:100-104).
    let _ = client
        .post(format!("{worker_url}/subdomain"))
        .bearer_auth(&api_token)
        .json(&json!({"enabled": true}))
        .send()
        .await;
    // Resolve the workers.dev subdomain (route.js:108-121).
    let mut deploy_url = String::new();
    if let Ok(r) = client
        .get(format!(
            "{CLOUDFLARE_API}/accounts/{account_id}/workers/subdomain"
        ))
        .bearer_auth(&api_token)
        .send()
        .await
    {
        if r.status().is_success() {
            if let Ok(data) = read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES).await {
                if let Some(sub) = data
                    .get("result")
                    .and_then(|x| x.get("subdomain"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    deploy_url = format!("https://{project_name}.{sub}.workers.dev");
                }
            }
        }
    }
    if deploy_url.is_empty() {
        return err_msg(
            StatusCode::BAD_REQUEST,
            "Worker deployed but failed to retrieve workers.dev subdomain. Make sure you have setup a workers.dev subdomain in Cloudflare Dashboard.",
        ); // route.js:123-128
    }
    match persist_deploy(&state, &project_name, &deploy_url, "cloudflare") {
        Ok(pool) => created_deploy(pool, &deploy_url),
        Err(_) => catch500("Deploy failed"),
    }
}

/// POST /api/proxy-pools/deno-deploy — deno-deploy/route.js:47-175.
pub async fn deno_deploy(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let deno_token = trimmed_field(&body, "denoToken");
    let org_domain = trimmed_field(&body, "orgDomain");
    if org_domain.is_empty() {
        return err_msg(StatusCode::BAD_REQUEST, "Organization domain is required");
        // route.js:54-56
    }
    if deno_token.is_empty() {
        return err_msg(StatusCode::BAD_REQUEST, "Deno Deploy API token is required");
        // route.js:58-60
    }
    let project_name = project_name_or(&body, &fallback_relay_name()); // route.js:52
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return catch500(&e),
    };
    let res = match client
        .post(format!("{DENO_V2_API}/apps"))
        .bearer_auth(&deno_token)
        .json(&json!({
            "slug": project_name,
            "labels": {"custom.kind": "9router-relay"},
            "config": {
                "install": "deno install",
                "runtime": {"type": "dynamic", "entrypoint": "main.ts"},
            },
        }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return catch500(&e.to_string()),
    };
    let status = res.status().as_u16();
    let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return catch500(&e.to_string()),
    };
    if !(200..300).contains(&status) {
        let text = String::from_utf8_lossy(&bytes).to_string();
        if status == 409 {
            return err_msg(
                StatusCode::CONFLICT,
                &format!("App \"{project_name}\" already exists. Choose a different name."),
            ); // route.js:85-90
        }
        return err_msg(
            status_code(status),
            &format!("Failed to create app ({status}): {text}"),
        ); // route.js:91-94
    }
    let app = json_or_empty(&bytes);
    let app_id = app
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let res = match client
        .post(format!("{DENO_V2_API}/apps/{app_id}/deploy"))
        .bearer_auth(&deno_token)
        .json(&json!({
            "assets": {"main.ts": {"kind": "file", "content": DENO_RELAY_CODE, "encoding": "utf-8"}},
        }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return catch500(&e.to_string()),
    };
    let status = res.status().as_u16();
    let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return catch500(&e.to_string()),
    };
    if !(200..300).contains(&status) {
        let text = String::from_utf8_lossy(&bytes).to_string();
        // route.js:116-119 — best-effort cleanup of the orphaned app.
        let _ = client
            .delete(format!("{DENO_V2_API}/apps/{app_id}"))
            .bearer_auth(&deno_token)
            .send()
            .await;
        return err_msg(
            status_code(status),
            &format!("Deploy failed ({status}): {text}"),
        ); // route.js:120-123
    }
    let revision = json_or_empty(&bytes);
    let revision_id = revision
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut status_str = revision
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // Poll queued/building every 2s, max 30 attempts (route.js:129-144).
    let mut attempts = 0u32;
    while status_str == "queued" || status_str == "building" {
        if attempts >= 30 {
            return catch500("Deploy timed out after 60 seconds");
        }
        tokio::time::sleep(Duration::from_millis(2000)).await;
        match client
            .get(format!("{DENO_V2_API}/revisions/{revision_id}"))
            .bearer_auth(&deno_token)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                match read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES).await {
                    Ok(d) => {
                        status_str = d
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                    }
                    Err(_) => break,
                }
            }
            _ => break, // route.js:140 `if (!statusRes.ok) break`
        }
        attempts += 1;
    }
    if status_str != "succeeded" {
        let _ = client
            .delete(format!("{DENO_V2_API}/apps/{app_id}"))
            .bearer_auth(&deno_token)
            .send()
            .await;
        return err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Deploy failed with status: {status_str}"),
        ); // route.js:146-155
    }
    let org_slug = org_domain.split('.').next().unwrap_or_default(); // route.js:157
    let deploy_url = format!("https://{project_name}.{org_slug}.deno.net"); // route.js:158
    match persist_deploy(&state, &project_name, &deploy_url, "deno") {
        Ok(pool) => created_deploy(pool, &deploy_url),
        Err(_) => catch500("Deploy failed"),
    }
}

/// POST /api/proxy-pools/netlify-deploy — netlify-deploy/route.js:27-146.
pub async fn netlify_deploy(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    // route.js:30 — `body.netlifyToken?.trim?.() ?? body.netlifyToken`.
    let netlify_token = match body.get("netlifyToken") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    if netlify_token.is_empty() {
        return err_msg(StatusCode::BAD_REQUEST, "Netlify API token is required");
        // route.js:33-35
    }
    // route.js:31 — `sanitizeSiteName(body.projectName ?? body.siteName)`.
    let raw_name = body
        .get("projectName")
        .filter(|v| !v.is_null())
        .or_else(|| body.get("siteName"));
    let site_name = openproxy_gateway::netlify_deploy::sanitize_site_name(
        raw_name.unwrap_or(&Value::Null),
        &base36_stamp(now_ms()),
    );
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return catch500(&e),
    };
    let bearer = format!("Bearer {netlify_token}");
    // 1. Create site (route.js:43-57); 422 (name taken) -> 409 + hint.
    let res = match client
        .post(format!("{NETLIFY_API}/sites"))
        .header("Authorization", &bearer)
        .header("User-Agent", "9Router")
        .header("Content-Type", "application/json")
        .json(&json!({"name": site_name}))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return catch500(&e.to_string()),
    };
    let status = res.status().as_u16();
    let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return catch500(&e.to_string()),
    };
    if !(200..300).contains(&status) {
        let message = read_error(&json_or_empty(&bytes), "Failed to create Netlify site");
        if status == 422 {
            return err_msg(
                StatusCode::CONFLICT,
                &format!(
                    "{message}. Site name \"{site_name}\" is taken — choose a different name."
                ),
            );
        }
        return err_msg(status_code(status), &format!("{message}."));
    }
    let site = json_or_empty(&bytes);
    let site_id = site
        .get("id")
        .or_else(|| site.get("site_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let site_url = site
        .get("ssl_url")
        .or_else(|| site.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if site_id.is_empty() || site_url.is_empty() {
        return err_msg(
            StatusCode::BAD_GATEWAY,
            "Netlify site created but no site URL returned",
        ); // route.js:62-64
    }
    // 2. Digest deploy (route.js:67-77) via core::network bundle builders.
    let bundle = openproxy_core::network::build_relay_function_zip();
    let index = openproxy_core::network::build_index_file();
    let res = match client
        .post(format!("{NETLIFY_API}/sites/{site_id}/deploys"))
        .header("Authorization", &bearer)
        .header("User-Agent", "9Router")
        .header("Content-Type", "application/json")
        .json(&json!({
            "files": {"/index.html": index.sha1},
            "functions": {NETLIFY_FUNCTION_NAME: bundle.sha256},
        }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return catch500(&e.to_string()),
    };
    let status = res.status().as_u16();
    let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return catch500(&e.to_string()),
    };
    if !(200..300).contains(&status) {
        return err_msg(
            status_code(status),
            &read_error(&json_or_empty(&bytes), "Failed to create Netlify deploy"),
        ); // route.js:79-84
    }
    let deploy = json_or_empty(&bytes);
    let deploy_id = deploy
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if deploy_id.is_empty() {
        return err_msg(
            StatusCode::BAD_GATEWAY,
            "Netlify deploy created but no deploy ID returned",
        ); // route.js:88-90
    }
    // 3. Upload only what Netlify asks for (route.js:93-125).
    let contains = |arr: Option<&Value>, needle: &str| -> bool {
        arr.and_then(Value::as_array)
            .map(|a| a.iter().any(|x| x.as_str() == Some(needle)))
            .unwrap_or(false)
    };
    if contains(deploy.get("required"), &index.sha1) {
        let res = match client
            .put(format!(
                "{NETLIFY_API}/deploys/{deploy_id}/files/index.html"
            ))
            .header("Authorization", &bearer)
            .header("User-Agent", "9Router")
            .header("Content-Type", "application/octet-stream")
            .body(index.content.clone())
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return catch500(&e.to_string()),
        };
        let status = res.status().as_u16();
        let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
            Ok(b) => b,
            Err(e) => return catch500(&e.to_string()),
        };
        if !(200..300).contains(&status) {
            return err_msg(
                status_code(status),
                &read_error(
                    &json_or_empty(&bytes),
                    "Failed to upload site file to Netlify",
                ),
            );
        }
    }
    if contains(deploy.get("required_functions"), &bundle.sha256) {
        let res = match client
            .put(format!(
                "{NETLIFY_API}/deploys/{deploy_id}/functions/{NETLIFY_FUNCTION_NAME}?runtime=js"
            ))
            .header("Authorization", &bearer)
            .header("User-Agent", "9Router")
            .header("Content-Type", "application/octet-stream")
            .body(bundle.zip.clone())
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return catch500(&e.to_string()),
        };
        let status = res.status().as_u16();
        let bytes = match read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await {
            Ok(b) => b,
            Err(e) => return catch500(&e.to_string()),
        };
        if !(200..300).contains(&status) {
            return err_msg(
                status_code(status),
                &read_error(
                    &json_or_empty(&bytes),
                    "Failed to upload relay function to Netlify",
                ),
            );
        }
    }
    // 4. Poll until ready (netlifyRelay.js:181-195): 3s interval, 120s budget.
    let started = Instant::now();
    loop {
        let r = match client
            .get(format!("{NETLIFY_API}/deploys/{deploy_id}"))
            .header("Authorization", &bearer)
            .header("User-Agent", "9Router")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return catch500(&e.to_string()),
        };
        let data = match read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES).await {
            Ok(d) => d,
            Err(_) => json!({}),
        };
        let state_str = data
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if state_str == "ready" {
            break;
        }
        if state_str == "error" {
            let m = data
                .get("error_message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Netlify deploy failed");
            return catch500(m);
        }
        if started.elapsed() > Duration::from_millis(120_000) {
            return catch500("Netlify deploy timed out");
        }
        tokio::time::sleep(Duration::from_millis(3000)).await;
    }
    let relay_url = openproxy_core::network::build_relay_url(&site_url); // route.js:129
    match persist_deploy(&state, &site_name, &relay_url, "netlify") {
        Ok(pool) => created_deploy(pool, &relay_url),
        Err(_) => catch500("Deploy failed"),
    }
}

/// Test result mirroring `testProxyUrl` / `testVercelRelay` return shapes.
#[derive(Debug, Clone, PartialEq)]
struct ProxyTestResult {
    ok: bool,
    status: u16,
    status_text: Option<String>,
    error: Option<String>,
    elapsed_ms: u64,
}

/// POST /api/proxy-pools/{id}/test — [id]/test/route.js:37-70.
pub async fn pool_test(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let pool = match state.store.get_proxy_pool_by_id(&id) {
        Ok(Some(p)) => p,
        Ok(None) => return err_msg(StatusCode::NOT_FOUND, "Proxy pool not found"), // route.js:42-44
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to test proxy pool",
            );
        }
    };
    let proxy_url = pool
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ty = pool
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let result = if matches!(ty.as_str(), "vercel" | "cloudflare" | "deno" | "netlify") {
        test_relay_url(&proxy_url).await // route.js:46-47
    } else {
        test_proxy_url(&proxy_url).await // route.js:48
    };
    let now = iso_now();
    // route.js:51-56 — persist outcome; failure marks the pool inactive.
    let last_error: Value = if result.ok {
        Value::Null
    } else {
        match &result.error {
            Some(e) if !e.is_empty() => Value::String(e.clone()),
            _ => Value::String(format!("Proxy test failed with status {}", result.status)),
        }
    };
    if state
        .store
        .update_proxy_pool(
            &id,
            &json!({
                "testStatus": if result.ok { "active" } else { "error" },
                "lastTestedAt": now,
                "lastError": last_error,
                "isActive": result.ok,
            }),
        )
        .is_err()
    {
        return err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to test proxy pool",
        );
    }
    // route.js:58-65 — the body the UI reads (`data.ok`).
    Json(json!({
        "ok": result.ok,
        "status": result.status,
        "statusText": result.status_text,
        "error": result.error,
        "elapsedMs": result.elapsed_ms,
        "testedAt": now,
    }))
    .into_response()
}

/// ISO-8601 UTC timestamp (`new Date().toISOString()`, route.js:49).
fn iso_now() -> String {
    let secs = now_ms().div_euclid(1000);
    let ms = now_ms().rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Days → (year, month, day), Howard Hinnant's civil_from_days algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // Hinnant: doe - (365*yoe + yoe/4 - yoe/100)
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Relay probe (`testVercelRelay`, [id]/test/route.js:6-34): GET the relay
/// with `x-relay-target: https://httpbin.org`, `x-relay-path: /get`, 10s.
async fn test_relay_url(relay_url: &str) -> ProxyTestResult {
    let started = Instant::now();
    let client = match build_client(None, Duration::from_millis(10_000)) {
        Ok(c) => c,
        Err(e) => {
            return ProxyTestResult {
                ok: false,
                status: 500,
                status_text: None,
                error: Some(e),
                elapsed_ms: 0,
            };
        }
    };
    match client
        .get(relay_url)
        .header("x-relay-target", "https://httpbin.org")
        .header("x-relay-path", "/get")
        .send()
        .await
    {
        Ok(res) => ProxyTestResult {
            ok: res.status().is_success(),
            status: res.status().as_u16(),
            status_text: Some(status_text(res.status().as_u16())),
            error: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
        Err(e) => ProxyTestResult {
            ok: false,
            status: 500,
            status_text: None,
            error: Some(if e.is_timeout() {
                "Relay test timed out".to_string()
            } else {
                e.to_string()
            }),
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
    }
}

/// HTTP proxy probe (`testProxyUrl`, proxyTest.js:28-91): HEAD
/// `https://google.com/` (8s default) through the pool's proxy; invalid
/// proxy URL → status 400 `Invalid proxy URL: …` (proxyTest.js:46-51).
async fn test_proxy_url(proxy_url: &str) -> ProxyTestResult {
    let normalized = proxy_url.trim();
    if normalized.is_empty() {
        return ProxyTestResult {
            ok: false,
            status: 400,
            status_text: None,
            error: Some("proxyUrl is required".to_string()),
            elapsed_ms: 0,
        }; // proxyTest.js:30-32
    }
    let proxy = match reqwest::Proxy::all(normalized) {
        Ok(p) => p,
        Err(e) => {
            return ProxyTestResult {
                ok: false,
                status: 400,
                status_text: None,
                error: Some(format!("Invalid proxy URL: {e}")),
                elapsed_ms: 0,
            };
        }
    };
    let started = Instant::now();
    let client = match build_client(Some(proxy), Duration::from_millis(8000)) {
        Ok(c) => c,
        Err(e) => {
            return ProxyTestResult {
                ok: false,
                status: 500,
                status_text: None,
                error: Some(e),
                elapsed_ms: 0,
            };
        }
    };
    match client
        .head("https://google.com/")
        .header("User-Agent", "9Router")
        .send()
        .await
    {
        Ok(res) => ProxyTestResult {
            ok: res.status().is_success(),
            status: res.status().as_u16(),
            status_text: Some(status_text(res.status().as_u16())),
            error: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
        Err(e) => ProxyTestResult {
            ok: false,
            status: 500,
            status_text: None,
            error: Some(if e.is_timeout() {
                "Proxy test timed out".to_string()
            } else {
                e.to_string()
            }),
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
    }
}

fn build_client(
    proxy: Option<reqwest::Proxy>,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder().timeout(timeout).no_proxy();
    if let Some(p) = proxy {
        b = b.proxy(p);
    }
    b.build().map_err(|e| e.to_string())
}

/// Minimal reason-phrase table for the statuses proxies/relays return.
fn status_text(code: u16) -> String {
    let text = match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => return String::new(),
    };
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_requires_name_and_proxy_url() {
        let e = normalize_proxy_pool_input(&json!({})).unwrap_err();
        assert_eq!(e, json!({"error": "Name is required"}));
        let e = normalize_proxy_pool_input(&json!({"name": "  "})).unwrap_err();
        assert_eq!(e, json!({"error": "Name is required"}));
        let e = normalize_proxy_pool_input(&json!({"name": "p"})).unwrap_err();
        assert_eq!(e, json!({"error": "Proxy URL is required"}));
        let e = normalize_proxy_pool_input(&json!({"name": "p", "proxyUrl": "  "})).unwrap_err();
        assert_eq!(e, json!({"error": "Proxy URL is required"}));
    }

    #[test]
    fn create_normalizes_defaults() {
        let n = normalize_proxy_pool_input(&json!({
            "name": "  pool  ",
            "proxyUrl": " http://p:8080 ",
            "type": "bogus",
            "isActive": "yes",
        }))
        .unwrap();
        assert_eq!(n["name"], "pool");
        assert_eq!(n["proxyUrl"], "http://p:8080");
        assert_eq!(n["type"], "http");
        assert_eq!(n["isActive"], false); // JS: body.isActive === true only
        assert_eq!(n["strictProxy"], false);
        assert_eq!(n["noProxy"], "");

        // Absent isActive defaults to true (JS `=== undefined` branch).
        let n = normalize_proxy_pool_input(&json!({"name": "p", "proxyUrl": "u"})).unwrap();
        assert_eq!(n["isActive"], true);
        // Present-but-not-true (null) is inactive.
        let n =
            normalize_proxy_pool_input(&json!({"name": "p", "proxyUrl": "u", "isActive": null}))
                .unwrap();
        assert_eq!(n["isActive"], false);

        let n = normalize_proxy_pool_input(&json!({
            "name": "p",
            "proxyUrl": "u",
            "type": "vercel",
            "isActive": true,
            "strictProxy": true,
        }))
        .unwrap();
        assert_eq!(n["type"], "vercel");
        assert_eq!(n["isActive"], true);
        assert_eq!(n["strictProxy"], true);
    }

    #[test]
    fn update_only_touches_present_keys() {
        let u = normalize_proxy_pool_update(&json!({"name": "  new  "})).unwrap();
        assert_eq!(u, json!({"name": "new"}));
        // Absent keys are not added; empty name is a 400 error body.
        let e = normalize_proxy_pool_update(&json!({"name": ""})).unwrap_err();
        assert_eq!(e, json!({"error": "Name is required"}));
        let e = normalize_proxy_pool_update(&json!({"proxyUrl": null})).unwrap_err();
        assert_eq!(e, json!({"error": "Proxy URL is required"}));
        let u = normalize_proxy_pool_update(&json!({
            "isActive": 1, // JS: `=== true` -> false for non-boolean true
            "strictProxy": true,
            "type": "deno",
            "noProxy": " localhost ",
        }))
        .unwrap();
        assert_eq!(u["isActive"], false);
        assert_eq!(u["strictProxy"], true);
        assert_eq!(u["type"], "deno");
        assert_eq!(u["noProxy"], "localhost");
        assert!(u.get("name").is_none());
        assert!(u.get("proxyUrl").is_none());
    }

    #[test]
    fn usage_map_counts_bound_connections() {
        let conns = vec![
            json!({"providerSpecificData": {"proxyPoolId": "a"}}),
            json!({"providerSpecificData": {"proxyPoolId": "a"}}),
            json!({"providerSpecificData": {"proxyPoolId": "b"}}),
            json!({"providerSpecificData": {}}),
            json!({}),
        ];
        let m = bound_connection_counts(&conns);
        assert_eq!(m.get("a"), Some(&2));
        assert_eq!(m.get("b"), Some(&1));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn query_is_active_parsing() {
        assert_eq!(to_boolean(Some("true")), Some(true));
        assert_eq!(to_boolean(Some("false")), Some(false));
        assert_eq!(to_boolean(Some("1")), None);
        assert_eq!(to_boolean(Some("TRUE")), None);
        assert_eq!(to_boolean(None), None);
    }

    #[test]
    fn deploy_error_mapping() {
        // netlify readError: message wins over error, then fallback.
        assert_eq!(
            read_error(&json!({"message": "m", "error": "e"}), "fb"),
            "m"
        );
        assert_eq!(read_error(&json!({"error": "e"}), "fb"), "e");
        assert_eq!(read_error(&json!({}), "fb"), "fb");
        assert_eq!(read_error(&json!({"message": ""}), "fb"), "fb");
        // catch500: empty message -> "Deploy failed".
        assert_eq!(catch500("").status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(catch500("boom").status(), StatusCode::INTERNAL_SERVER_ERROR);
        // Non-JSON upstream bodies degrade to {}.
        assert_eq!(json_or_empty(b"not json"), json!({}));
        assert_eq!(json_or_empty(br#"{"a":1}"#), json!({"a": 1}));
        assert_eq!(status_code(418), StatusCode::from_u16(418).unwrap());
        assert_eq!(status_text(200), "OK");
        assert_eq!(status_text(599), "");
    }

    #[test]
    fn deploy_input_shaping() {
        // projectName trim / fallback (route.js `?.trim() || relay-<base36>`).
        assert_eq!(project_name_or(&json!({"projectName": "  x  "}), "fb"), "x");
        assert_eq!(project_name_or(&json!({"projectName": "  "}), "fb"), "fb");
        assert_eq!(project_name_or(&json!({"projectName": 7}), "fb"), "fb");
        assert_eq!(project_name_or(&json!({}), "fb"), "fb");
        assert_eq!(base36_stamp(0), "0");
        assert_eq!(base36_stamp(35), "z");
        assert_eq!(base36_stamp(36), "10");
        assert!(fallback_relay_name().starts_with("relay-"));
        // trimmed_field mirrors `body.x?.trim() ?? ""`.
        assert_eq!(trimmed_field(&json!({"a": "  v "}), "a"), "v");
        assert_eq!(trimmed_field(&json!({"a": 1}), "a"), "");
        assert_eq!(trimmed_field(&json!({}), "a"), "");
        // Gateway vercel core: validation + payload + poll verdicts.
        let (tok, name) =
            openproxy_gateway::vercel_deploy::validate_input(&json!({"vercelToken": "t"}), 1000)
                .unwrap();
        assert_eq!(tok, "t");
        assert_eq!(
            name,
            openproxy_gateway::vercel_deploy::fallback_project_name(1000)
        );
        assert!(openproxy_gateway::vercel_deploy::validate_input(&json!({}), 0).is_err());
        let payload = openproxy_gateway::vercel_deploy::deploy_payload("p");
        assert_eq!(payload["name"], "p");
        assert_eq!(payload["files"][0]["file"], "api/relay.js");
        assert_eq!(
            openproxy_gateway::vercel_deploy::poll_verdict(Some("READY")),
            openproxy_gateway::vercel_deploy::PollVerdict::Ready
        );
        assert_eq!(
            openproxy_gateway::vercel_deploy::poll_verdict(Some("ERROR")),
            openproxy_gateway::vercel_deploy::PollVerdict::Failed
        );
        assert_eq!(
            openproxy_gateway::vercel_deploy::poll_verdict(None),
            openproxy_gateway::vercel_deploy::PollVerdict::Pending
        );
        assert_eq!(
            openproxy_gateway::vercel_deploy::error_body(Some("")),
            (500, json!({"error": "Deploy failed"}))
        );
        // Gateway netlify core: sanitizeSiteName keeps valid chars, falls back.
        assert_eq!(
            openproxy_gateway::netlify_deploy::sanitize_site_name(&json!("My Site!"), "x1"),
            "my-site"
        );
        assert_eq!(
            openproxy_gateway::netlify_deploy::sanitize_site_name(&json!("!!!"), "x1"),
            "relay-x1"
        );
        // Core network: relay URL + bundle digests are consistent.
        assert_eq!(
            openproxy_core::network::build_relay_url("https://s.netlify.app/"),
            "https://s.netlify.app/.netlify/functions/relay"
        );
        let idx = openproxy_core::network::build_index_file();
        assert_eq!(idx.sha1.len(), 40);
        let zip = openproxy_core::network::build_relay_function_zip();
        assert_eq!(zip.sha256.len(), 64);
        assert!(!zip.zip.is_empty());
    }

    #[test]
    fn iso_now_shape() {
        // `new Date().toISOString()` shape: YYYY-MM-DDTHH:MM:SS.mmmZ.
        let s = iso_now();
        assert_eq!(s.len(), 24, "got {s}");
        assert!(s.ends_with('Z'));
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[10..11], "T");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29)); // leap day
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
    }
}
