//! `/api/models/custom`, `/api/models/availability`,
//! `/api/models/catalog-sync`, `/api/models/test`,
//! `/api/models/favorites`, and `/api/catalog` handlers.
//!
//! Registration (to be wired in `lib.rs` by the owner of that file —
//! this module is intentionally not referenced there yet):
//!
//! ```rust,ignore
//! pub mod models_extra_routes;
//! .route("/api/models/custom",
//!     get(models_extra_routes::custom_get)
//!         .post(models_extra_routes::custom_post)
//!         .delete(models_extra_routes::custom_delete))
//! .route("/api/models/availability",
//!     get(models_extra_routes::availability_get)
//!         .post(models_extra_routes::availability_post))
//! .route("/api/models/catalog-sync",
//!     get(models_extra_routes::catalog_sync_get)
//!         .post(models_extra_routes::catalog_sync_post))
//! .route("/api/models/test",
//!     post(models_extra_routes::model_test_post))
//! .route("/api/models/favorites",
//!     get(models_extra_routes::favorites_get)
//!         .put(models_extra_routes::favorites_put))
//! .route("/api/catalog", get(models_extra_routes::catalog_get))
//! ```
//!
//! Oracles:
//! - custom: `js/9router/src/app/api/models/custom/route.js:27-71` +
//!   merge semantics in `js/9router/src/lib/db/repos/aliasRepo.js:22-55`
//!   (key `` `${providerAlias}|${id}|${type}` ``, in-tx upsert,
//!   `added` false on update). Sanitizers are the
//!   `openproxy_providers::models_custom` port of `route.js:8-25`.
//! - availability: `js/9router/src/app/api/models/availability/route.js:9-103`
//!   (`modelLock_` prefix scan, active-only entries, `testStatus ===
//!   "unavailable"` fallback entry, `clearCooldown` POST).
//! - catalog-sync: `js/9router/src/app/api/models/catalog-sync/route.js:6-31`
//!   + `getSyncState` / `restoreEtag` in
//!     `js/9router/src/lib/modelCatalog/sync.js:18,42-47,165-175`.
//!     Summary/busy shaping via `openproxy_providers::catalog_sync`.
//! - model test: `js/9router/src/app/api/models/test/route.js:5-14` +
//!   `ping.js` `pingModelByKind`. `llm` pings in-process via
//!   `crate::v1_post_chat`; other kinds return honest 500s (see
//!   [`model_test_post`]).
//! - favorites: **NO_ORACLE** — no JS route exists. OpenProxy UI-only
//!   contract: `web/src/shared/models/availableModels.ts:318-374`
//!   (GET `{favorites}`, PUT `{alias, favorites}`, keyed by provider
//!   alias). Persisted here under the settings key `modelFavorites`
//!   as `{[alias]: string[]}`.
//! - catalog: **NO_ORACLE** — no JS route exists. OpenProxy UI-only
//!   contract (`web/src/store/catalogStore.ts:15-58`,
//!   `web/src/shared/constants/models.ts:1-3`): GET returns
//!   `{providerIdToAlias, providerModels: [{alias, models: [{id, name,
//!   kind}]}]}` built from `openproxy_http_api::catalog::ai_models()`.
//!
//! Documented divergences:
//! - catalog-sync POST runs the models.dev fetch/build/write
//!   pipeline (see `catalog_sync_post`); the written
//!   `model-catalog.json` feeds the capabilities refine overlay in
//!   `models_routes::full_capabilities`.
//! - model-test ping: `llm` wired in-process via `v1_post_chat`;
//!   embedding/image/stt/systemone kinds return honest 500
//!   `{ok: false, ...}` (no pub `/v1` handler for those kinds).
//! - catalog `kind`: exact registry kind from the embedded table
//!   in `v1_models_subroutes` (non-LLM entries), else the
//!   `get_model_kind_value` seam / `"llm"`.
//! - catalog-sync has a sync singleton + periodic auto-sync timer
//!   (`spawn_catalog_auto_sync`, started by `main`): the timer wakes
//!   every `OPENPROXY_CATALOG_SYNC_INTERVAL_SECS` (default 3600) and
//!   re-syncs when the catalog is missing/corrupt or older than
//!   `OPENPROXY_CATALOG_MAX_AGE_SECS` (default 86400, the oracle
//!   daily period; `0` = never expires), unless
//!   `OPENPROXY_CATALOG_AUTO_SYNC=0` (or interval `0`) disables it.
//!   GET state restores `etag`/`fileVersion`/`lastSync` from
//!   `DATA_DIR/model-catalog.json` the same way `restoreEtag` does
//!   at JS startup, overlaid with the singleton's
//!   `running`/`lastError`/`lastResult`/`nextSync` and the policy's
//!   `autoSync`/`intervalMs`/`maxAgeMs`/`stale`. Manual POST and
//!   the timer serialize on one lock; a POST during a sync is a
//!   409 busy body instead of a second concurrent fetch.

use openproxy_core::upstream_body::{read_json_capped, MAX_UPSTREAM_BODY_BYTES};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use axum::{
    body::to_bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use openproxy_core::constants::{
    get_model_kind_value, get_provider_alias_value, resolve_provider_id_value,
};
use openproxy_providers::models_custom::{sanitize_caps, sanitize_transport};
use serde_json::{json, Map, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

/// JS truthiness for JSON values (`!v` checks in the oracle routes):
/// `null`, `false`, `0`, and `""` are falsy; everything else is truthy.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// JS `String(v)` for the scalar truthy values the custom-model route
/// interpolates into the kv key (`` `${providerAlias}` ``).
fn truthy_scalar_string(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) if js_truthy(&Value::Number(n.clone())) => Some(n.to_string()),
        Some(Value::Bool(true)) => Some("true".to_string()),
        _ => None,
    }
}

// ---- /api/models/custom -------------------------------------------------------

const CUSTOM_SCOPE: &str = "customModels";

/// `customKey(providerAlias, id, type)`.
fn custom_key(provider_alias: &str, id: &str, ty: &str) -> String {
    format!("{provider_alias}|{id}|{ty}")
}

/// POST body shaping: require
/// `providerAlias`/`id`, default `type` to `"llm"`, sanitize
/// `caps`/`transport`. Returns the `addCustomModel` input object
/// (without the sanitized-out fields, as in JS spread conditionals).
fn custom_post_shape(body: &Value) -> Result<Value, String> {
    let provider_alias =
        truthy_scalar_string(body.get("providerAlias")).ok_or("providerAlias and id required")?;
    let id = truthy_scalar_string(body.get("id")).ok_or("providerAlias and id required")?;
    let ty = truthy_scalar_string(body.get("type")).unwrap_or_else(|| "llm".to_string());
    let mut out = Map::new();
    out.insert("providerAlias".into(), Value::String(provider_alias));
    out.insert("id".into(), Value::String(id));
    out.insert("type".into(), Value::String(ty.clone()));
    if let Some(name) = body.get("name") {
        if !name.is_null() {
            out.insert("name".into(), name.clone());
        }
    }
    let caps = sanitize_caps(body.get("caps").unwrap_or(&Value::Null));
    if !caps.is_null() {
        out.insert("caps".into(), caps);
    }
    let transport = sanitize_transport(body.get("transport").unwrap_or(&Value::Null), &ty);
    if !transport.is_null() {
        out.insert("transport".into(), transport);
    }
    Ok(Value::Object(out))
}

/// `addCustomModel` merge: existing row keeps
/// fields the caller omitted (falsy `name`, absent `caps`/`transport`)
/// and `added` is false; a fresh row defaults `name` to `id`.
/// Returns `(stored value, added)`.
fn merge_custom(prev: Option<&Value>, incoming: &Value) -> (Value, bool) {
    let get = |k: &str| incoming.get(k).cloned();
    match prev {
        Some(prev) => {
            let mut next = prev.as_object().cloned().unwrap_or_default();
            if let Some(name) = get("name").filter(js_truthy) {
                next.insert("name".into(), name);
            }
            if let Some(caps) = get("caps") {
                next.insert("caps".into(), caps);
            }
            if let Some(transport) = get("transport") {
                next.insert("transport".into(), transport);
            }
            (Value::Object(next), false)
        }
        None => {
            let mut next = Map::new();
            next.insert(
                "providerAlias".into(),
                get("providerAlias").unwrap_or(Value::Null),
            );
            next.insert("id".into(), get("id").unwrap_or(Value::Null));
            next.insert("type".into(), get("type").unwrap_or(Value::Null));
            let name = get("name")
                .filter(js_truthy)
                .unwrap_or_else(|| get("id").unwrap_or(Value::Null));
            next.insert("name".into(), name);
            if let Some(caps) = get("caps") {
                next.insert("caps".into(), caps);
            }
            if let Some(transport) = get("transport") {
                next.insert("transport".into(), transport);
            }
            (Value::Object(next), true)
        }
    }
}

/// GET /api/models/custom.
pub async fn custom_get(State(state): State<AppState>) -> Response {
    match state.store.get_custom_models() {
        Ok(models) => Json(json!({"models": models})).into_response(),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch custom models",
        ),
    }
}

/// POST /api/models/custom: returns
/// `{success: true, added}` with `added: false` when the
/// `{providerAlias}|{id}|{type}` key already existed.
pub async fn custom_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let incoming = match custom_post_shape(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, &e),
    };
    let key = custom_key(
        incoming["providerAlias"].as_str().unwrap_or_default(),
        incoming["id"].as_str().unwrap_or_default(),
        incoming["type"].as_str().unwrap_or_default(),
    );
    // JS wraps read+write in one transaction; the
    // store exposes per-call kv ops, so existence check + set are two
    // calls (same pattern as the other route modules).
    let rows = match state.store.kv_get_all(CUSTOM_SCOPE) {
        Ok(r) => r,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to add custom model",
            );
        }
    };
    let prev = rows.iter().find(|(k, _)| k == &key).map(|(_, v)| v);
    let (value, added) = merge_custom(prev, &incoming);
    if state.store.kv_set(CUSTOM_SCOPE, &key, &value).is_err() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to add custom model",
        );
    }
    Json(json!({"success": true, "added": added})).into_response()
}

#[derive(serde::Deserialize, Default)]
pub struct CustomDeleteQuery {
    #[serde(rename = "providerAlias")]
    pub provider_alias: Option<String>,
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub ty: Option<String>,
}

/// DELETE /api/models/custom?providerAlias=&id=&type=
/// (`custom/route.js:56-71`; `type` defaults to `"llm"`).
pub async fn custom_delete(
    State(state): State<AppState>,
    Query(q): Query<CustomDeleteQuery>,
) -> Response {
    let provider_alias = q.provider_alias.clone().unwrap_or_default();
    let id = q.id.clone().unwrap_or_default();
    if provider_alias.is_empty() || id.is_empty() {
        return err(StatusCode::BAD_REQUEST, "providerAlias and id required");
    }
    let ty =
        q.ty.clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "llm".to_string());
    if state
        .store
        .kv_delete(CUSTOM_SCOPE, &custom_key(&provider_alias, &id, &ty))
        .is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete custom model",
        );
    }
    Json(json!({"success": true})).into_response()
}

// ---- /api/models/availability -------------------------------------------------

const MODEL_LOCK_PREFIX: &str = "modelLock_";

/// Days-from-civil (Howard Hinnant), inverse of the formatter in
/// `crates/db/src/sqlite_store.rs` (`civil_from_days`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let mp: i64 = if m > 2 {
        (m - 3) as i64
    } else {
        (m + 9) as i64
    };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse an ISO-8601 UTC timestamp (`...Z`) to epoch milliseconds.
/// Offsets (`+hh:mm`) are not supported (returns `None`) — lock fields
/// are written by `getUnavailableUntil`
/// which emits `.toISOString()` `Z` form.
fn iso_to_epoch_ms(s: &str) -> Option<f64> {
    let (date, time) = s.split_once('T')?;
    let mut dparts = date.split('-');
    let year: i64 = dparts.next()?.parse().ok()?;
    let month: u32 = dparts.next()?.parse().ok()?;
    let day: u32 = dparts.next()?.parse().ok()?;
    if dparts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time = time.strip_suffix('Z')?;
    let (hms, frac_ms) = match time.split_once('.') {
        Some((hms, frac)) => {
            let mut digits = String::new();
            for c in frac.chars() {
                if c.is_ascii_digit() && digits.len() < 3 {
                    digits.push(c);
                } else {
                    break;
                }
            }
            while digits.len() < 3 {
                digits.push('0');
            }
            (hms, digits.parse::<f64>().ok()?)
        }
        None => (time, 0.0),
    };
    let mut tparts = hms.split(':');
    let h: i64 = tparts.next()?.parse().ok()?;
    let mi: i64 = tparts.next()?.parse().ok()?;
    let sec: i64 = tparts.next()?.parse().ok()?;
    if tparts.next().is_some()
        || !(0..24).contains(&h)
        || !(0..60).contains(&mi)
        || !(0..60).contains(&sec)
    {
        return None;
    }
    let ms =
        days_from_civil(year, month, day) * 86_400_000 + h * 3_600_000 + mi * 60_000 + sec * 1_000;
    Some(ms as f64 + frac_ms)
}

/// Lock timestamp to epoch ms, mirroring `new Date(value).getTime()`
/// numeric values are epoch ms, strings
/// are ISO timestamps (numeric strings also accepted, as in the
/// dispatcher's coercion). Unparseable values yield `None` (JS `NaN`
/// compares false against `now`, i.e. inactive — same outcome).
fn lock_time_ms(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => iso_to_epoch_ms(s).or_else(|| s.trim().parse::<f64>().ok()),
        Value::Number(n) => n.as_f64(),
        Value::Bool(true) => Some(1.0),
        _ => None,
    }
}

fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `connection.name || connection.email || connection.id`
/// (`availability/route.js:36,47`).
fn connection_name(conn: &Value) -> Value {
    conn.get("name")
        .filter(|v| js_truthy(v))
        .or_else(|| conn.get("email").filter(|v| js_truthy(v)))
        .or_else(|| conn.get("id").filter(|v| js_truthy(v)))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `connection.lastError || null` (`availability/route.js:37,48`).
fn connection_last_error(conn: &Value) -> Value {
    conn.get("lastError")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `getActiveModelLocks`: truthy
/// `modelLock_*` fields whose timestamp is in the future. An empty
/// suffix (`modelLock_` itself) reports model `"__all"`.
fn active_model_locks(conn: &Value, now_ms: f64) -> Vec<(String, Value)> {
    let Some(obj) = conn.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in obj {
        let Some(suffix) = key.strip_prefix(MODEL_LOCK_PREFIX) else {
            continue;
        };
        if !js_truthy(value) {
            continue;
        }
        if lock_time_ms(value).is_some_and(|until| until > now_ms) {
            let model = if suffix.is_empty() {
                "__all".to_string()
            } else {
                suffix.to_string()
            };
            out.push((model, value.clone()));
        }
    }
    out
}

/// GET body model list: one
/// `cooldown` entry per active lock, plus a single `unavailable`
/// `__all` entry per connection with no active locks and
/// `testStatus === "unavailable"`. Legacy-only view; see
/// [`availability_models_with_table`] for the merged table view.
#[cfg(test)]
fn availability_models(connections: &[Value], now_ms: f64) -> Vec<Value> {
    availability_models_with_table(connections, &[], now_ms)
}

/// Availability merging `accountLocks` table rows with legacy
/// `modelLock_*` fields: one entry per
/// (connection, model), latest expiry wins (`until` keeps the
/// legacy stored form when that is later, else ISO from the table
/// row), table-only locks report their `reason` as `lastError`
/// when the connection carries none.
fn availability_models_with_table(
    connections: &[Value],
    table_locks: &[openproxy_db::account_locks::AccountLock],
    now_ms: f64,
) -> Vec<Value> {
    let mut models = Vec::new();
    for conn in connections {
        let provider = conn.get("provider").cloned().unwrap_or(Value::Null);
        let connection_id = conn.get("id").cloned().unwrap_or(Value::Null);
        let name = connection_name(conn);
        let last_error = connection_last_error(conn);
        // (model, until value, until ms, reason)
        let mut locks: Vec<(String, Value, f64, Option<String>)> = active_model_locks(conn, now_ms)
            .into_iter()
            .map(|(model, until)| {
                let until_ms = lock_time_ms(&until).unwrap_or(0.0);
                (model, until, until_ms, None)
            })
            .collect();
        if let Some(conn_id) = conn.get("id").and_then(Value::as_str) {
            for row in table_locks
                .iter()
                .filter(|l| l.connection_id == conn_id && (l.locked_until_ms as f64) > now_ms)
            {
                match locks.iter_mut().find(|(m, _, _, _)| *m == row.model) {
                    Some(existing) => {
                        if (row.locked_until_ms as f64) > existing.2 {
                            existing.1 = json!(crate::iso_now_ms(row.locked_until_ms));
                            existing.2 = row.locked_until_ms as f64;
                        }
                        if existing.3.is_none() {
                            existing.3 = row.reason.clone();
                        }
                    }
                    None => locks.push((
                        row.model.clone(),
                        json!(crate::iso_now_ms(row.locked_until_ms)),
                        row.locked_until_ms as f64,
                        row.reason.clone(),
                    )),
                }
            }
        }
        for (model, until, _, reason) in &locks {
            let entry_last_error = if last_error.is_null() {
                reason.clone().map(Value::String).unwrap_or(Value::Null)
            } else {
                last_error.clone()
            };
            models.push(json!({
                "provider": provider.clone(),
                "model": model,
                "status": "cooldown",
                "until": until,
                "connectionId": connection_id.clone(),
                "connectionName": name.clone(),
                "lastError": entry_last_error,
            }));
        }
        if locks.is_empty() && conn.get("testStatus").and_then(Value::as_str) == Some("unavailable")
        {
            models.push(json!({
                "provider": provider,
                "model": "__all",
                "status": "unavailable",
                "connectionId": connection_id,
                "connectionName": name,
                "lastError": last_error,
            }));
        }
    }
    models
}

/// GET /api/models/availability.
pub async fn availability_get(State(state): State<AppState>) -> Response {
    let connections = match state.store.get_provider_connections(None, None) {
        Ok(c) => c,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch model availability",
            );
        }
    };
    let table_locks = match state.store.list_account_locks(None) {
        Ok(l) => l,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch model availability",
            );
        }
    };
    let models = availability_models_with_table(&connections, &table_locks, now_epoch_ms());
    Json(json!({"models": models, "unavailableCount": models.len()})).into_response()
}

/// POST validation: only
/// `{action: "clearCooldown", provider, model}` with truthy
/// provider/model is accepted.
fn parse_clear_cooldown(body: &Value) -> Option<(String, String)> {
    if body.get("action").and_then(Value::as_str) != Some("clearCooldown") {
        return None;
    }
    let provider = truthy_scalar_string(body.get("provider"))?;
    let model = truthy_scalar_string(body.get("model"))?;
    Some((provider, model))
}

/// POST /api/models/availability:
/// clear `modelLock_<model>` on every connection of `provider`
/// carrying that lock; connections marked `unavailable` also reset
/// `testStatus`/`lastError`/`lastErrorAt`/`backoffLevel` (the store's
/// `update_provider_connection` additionally applies its
/// health-reset-on-activation rule, as the JS repo update does).
/// The `accountLocks` table row is cleared too (both the
/// exact model key and its bare form — table locks are keyed by
/// bare model, legacy/UI entries may carry `alias/model`), and a
/// table-only lock still resets the connection when no active
/// table locks remain for it.
pub async fn availability_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let Some((provider, model)) = parse_clear_cooldown(&body) else {
        return err(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let connections = match state.store.get_provider_connections(Some(&provider), None) {
        Ok(c) => c,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to clear cooldown",
            );
        }
    };
    let lock_key = format!("{MODEL_LOCK_PREFIX}{model}");
    let bare_model = model
        .split_once('/')
        .map(|(_, rest)| rest.to_string())
        .filter(|rest| !rest.is_empty());
    let bare_lock_key = bare_model
        .as_ref()
        .map(|m| format!("{MODEL_LOCK_PREFIX}{m}"));
    for conn in &connections {
        let Some(conn_id) = conn.get("id").and_then(Value::as_str) else {
            continue;
        };
        // Table rows first: exact model, then bare model.
        let mut cleared_table = 0usize;
        for key in std::iter::once(model.as_str()).chain(bare_model.as_deref()) {
            match state.store.clear_account_lock(conn_id, Some(key)) {
                Ok(n) => cleared_table += n,
                Err(_) => {
                    return err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to clear cooldown",
                    );
                }
            }
        }
        let has_legacy = conn.get(&lock_key).is_some_and(js_truthy)
            || bare_lock_key
                .as_ref()
                .is_some_and(|k| conn.get(k).is_some_and(js_truthy));
        if !has_legacy && cleared_table == 0 {
            continue;
        }
        let mut patch = Map::new();
        if conn.get(&lock_key).is_some_and(js_truthy) {
            patch.insert(lock_key.clone(), Value::Null);
        }
        if let Some(k) = &bare_lock_key {
            if conn.get(k).is_some_and(js_truthy) {
                patch.insert(k.clone(), Value::Null);
            }
        }
        let remaining_table = state
            .store
            .account_locks_for(conn_id)
            .map(|rows| {
                rows.iter()
                    .filter(|r| r.locked_until_ms > crate::now_epoch_ms())
                    .count()
            })
            .unwrap_or(0);
        if conn.get("testStatus").and_then(Value::as_str) == Some("unavailable")
            || (cleared_table > 0 && remaining_table == 0)
        {
            patch.insert("testStatus".into(), json!("active"));
            patch.insert("lastError".into(), Value::Null);
            patch.insert("lastErrorAt".into(), Value::Null);
            patch.insert("backoffLevel".into(), json!(0));
        }
        if !patch.is_empty()
            && state
                .store
                .update_provider_connection(conn_id, &Value::Object(patch))
                .is_err()
        {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to clear cooldown",
            );
        }
    }
    Json(json!({"ok": true})).into_response()
}

// ---- /api/models/catalog-sync -------------------------------------------------
// Duplication rewire: state/summary/GET shaping and the auto-sync
// policy (env config, staleness, next-wake) live in
// openproxy_providers::catalog_sync; the fetch/build/write pipeline,
// the sync singleton, and the periodic timer stay here (server IO).

use openproxy_providers::catalog_sync::{
    catalog_age, default_catalog_file as catalog_file, get_from_with_config, is_stale,
    next_auto_sync_delay, post_busy_body, post_success_body, sync_state_for, CatalogAutoSyncConfig,
    CATALOG_SYNC_URL,
};

fn catalog_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sync singleton state overlaid on the file-restored GET state.
/// Process-local by design: after a restart, `etag`/`lastSync`
/// restore from the catalog file and the timer re-derives the rest.
#[derive(Default)]
struct CatalogSyncRuntime {
    running: bool,
    last_error: Option<String>,
    last_result: Option<Value>,
    next_sync_ms: Option<u64>,
}

static CATALOG_SYNC_RUNTIME: std::sync::Mutex<CatalogSyncRuntime> =
    std::sync::Mutex::new(CatalogSyncRuntime {
        running: false,
        last_error: None,
        last_result: None,
        next_sync_ms: None,
    });

/// Serializes manual POST and timer syncs (one fetch/build/write
/// at a time; the atomic rename alone would still allow two
/// concurrent models.dev fetches racing the same tmp file).
static CATALOG_SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn catalog_runtime_update(f: impl FnOnce(&mut CatalogSyncRuntime)) {
    if let Ok(mut guard) = CATALOG_SYNC_RUNTIME.lock() {
        f(&mut guard);
    }
}

/// Overlay the singleton's runtime fields on a GET body.
/// `nextSync` is only meaningful while the timer is enabled.
fn overlay_catalog_runtime(body: &mut Value, auto_sync_enabled: bool) {
    let (running, last_error, last_result, next_sync) = CATALOG_SYNC_RUNTIME
        .lock()
        .map(|r| {
            (
                r.running,
                r.last_error.clone(),
                r.last_result.clone(),
                r.next_sync_ms,
            )
        })
        .unwrap_or_default();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("running".into(), json!(running));
        obj.insert(
            "lastError".into(),
            last_error.map(Value::String).unwrap_or(Value::Null),
        );
        obj.insert("lastResult".into(), last_result.unwrap_or(Value::Null));
        obj.insert(
            "nextSync".into(),
            if auto_sync_enabled {
                next_sync.map(|ms| json!(ms)).unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        );
    }
}

/// GET /api/models/catalog-sync.
pub async fn catalog_sync_get() -> Response {
    let config = CatalogAutoSyncConfig::from_env();
    let mut body = get_from_with_config(&catalog_file(), &config);
    overlay_catalog_runtime(&mut body, config.enabled);
    Json(body).into_response()
}

/// First timer wake delay after startup: soon enough that a
/// stale/missing catalog refreshes shortly after boot, late
/// enough that server startup (and short-lived test servers) do
/// not block on or race a models.dev fetch.
const CATALOG_AUTO_SYNC_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

/// Start the periodic catalog auto-sync timer (called once by
/// `main` after bind; must run inside the tokio runtime).
/// Returns `false` when disabled by env or already started.
/// Failures are logged and retried at the next interval wake —
/// a models.dev outage never takes the server down, and the
/// previous catalog keeps serving as the overlay meanwhile.
pub fn spawn_catalog_auto_sync() -> bool {
    spawn_catalog_auto_sync_with(CatalogAutoSyncConfig::from_env(), catalog_file())
}

fn spawn_catalog_auto_sync_with(config: CatalogAutoSyncConfig, file: PathBuf) -> bool {
    if !config.enabled {
        eprintln!(
            "openproxy-server: catalog auto-sync disabled \
             (OPENPROXY_CATALOG_AUTO_SYNC / OPENPROXY_CATALOG_SYNC_INTERVAL_SECS=0); \
             manual POST /api/models/catalog-sync still works"
        );
        return false;
    }
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if STARTED.set(()).is_err() {
        return false;
    }
    eprintln!(
        "openproxy-server: catalog auto-sync on (check every {}s, catalog expires after {})",
        config.interval.as_secs(),
        config
            .max_age
            .map(|d| format!("{}s", d.as_secs()))
            .unwrap_or_else(|| "never".to_string())
    );
    let initial_delay = CATALOG_AUTO_SYNC_INITIAL_DELAY.min(config.interval);
    let sync_file = file.clone();
    tokio::spawn(catalog_auto_sync_loop(
        config,
        file,
        initial_delay,
        move || {
            let file = sync_file.clone();
            async move {
                // Wait out a manual sync rather than racing it.
                let _guard = CATALOG_SYNC_LOCK.lock().await;
                run_catalog_sync_once(&file)
                    .await
                    .map_err(|(_status, msg)| msg)
            }
        },
    ));
    true
}

/// Timer loop: sleep until the policy's next wake
/// (`next_auto_sync_delay`), sync iff the catalog is then stale,
/// repeat. The sync step is injected so tests drive the loop
/// with a fake instead of the network.
async fn catalog_auto_sync_loop<F, Fut>(
    config: CatalogAutoSyncConfig,
    file: PathBuf,
    initial_delay: std::time::Duration,
    mut sync: F,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    if !config.enabled {
        return;
    }
    tokio::time::sleep(initial_delay).await;
    let mut last_attempt: Option<Instant> = None;
    loop {
        let age = catalog_age(&file, catalog_now_ms());
        let delay = next_auto_sync_delay(&config, age, last_attempt.map(|t| t.elapsed()));
        catalog_runtime_update(|r| {
            r.next_sync_ms = Some(catalog_now_ms() + delay.as_millis() as u64);
        });
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
            continue;
        }
        // Stale (or missing/corrupt) and the retry rate limit has
        // elapsed: attempt a sync. `is_stale` is the same check
        // `next_auto_sync_delay` made; re-assert it so a future
        // delay-policy change cannot sync a fresh catalog.
        debug_assert!(is_stale(age, config.max_age));
        last_attempt = Some(Instant::now());
        match sync().await {
            Ok(result) => {
                let status = result
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("updated");
                eprintln!("openproxy-server: catalog auto-sync {status}");
            }
            Err(e) => {
                eprintln!(
                    "openproxy-server: catalog auto-sync failed (retry in {}s): {}",
                    config.interval.as_secs(),
                    openproxy_core::redact::redact_secrets(&e)
                );
            }
        }
    }
}

fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, contents).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn collect_catalog_entries() -> Vec<Value> {
    // Best-effort JS collectEntries() stand-in: registry model ids per provider.
    // No live capability snapshot (JS uses getCapabilitiesForModel after
    // detaching prior catalog); deltas are computed with empty `current`.
    openproxy_http_api::catalog::ai_models()
        .into_iter()
        .map(|row| {
            let alias = row.get("provider").and_then(Value::as_str).unwrap_or_default();
            // ai-models keys are provider *aliases* (cc, cx, gh…); the
            // catalog builder's upstream table maps provider *ids*
            // (claude→anthropic…), and overlay lookup is by connection
            // provider id — resolve alias→id or the overlay silently
            // misses for every aliased provider.
            let provider = openproxy_core::models_util::resolve_provider_alias(&json!(alias))
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| alias.to_string());
            let model = row.get("model").and_then(Value::as_str).unwrap_or_default();
            json!({"provider": provider, "model": model, "contextLength": Value::Null, "current": {}})
        })
        .collect()
}

fn slim_upstream(catalog: &Value) -> Value {
    let mut out = Map::new();
    let Some(providers) = catalog.as_object() else {
        return Value::Object(out);
    };
    for (provider_id, provider) in providers {
        let mut models = Map::new();
        if let Some(ms) = provider.get("models").and_then(Value::as_object) {
            for (model_id, model) in ms {
                let mut slim = Map::new();
                if let Some(input) = model.pointer("/modalities/input").and_then(Value::as_array) {
                    let filtered: Vec<Value> = input
                        .iter()
                        .filter(|x| x.as_str() != Some("text"))
                        .cloned()
                        .collect();
                    if !filtered.is_empty() {
                        slim.insert("i".into(), Value::Array(filtered));
                    }
                }
                if let Some(c) = model.pointer("/limit/context") {
                    if !c.is_null() {
                        slim.insert("c".into(), c.clone());
                    }
                }
                if let Some(o) = model.pointer("/limit/output") {
                    if !o.is_null() {
                        slim.insert("o".into(), o.clone());
                    }
                }
                if model.get("reasoning").and_then(Value::as_bool) == Some(true) {
                    slim.insert("r".into(), Value::Bool(true));
                }
                models.insert(model_id.clone(), Value::Object(slim));
            }
        }
        out.insert(provider_id.clone(), Value::Object(models));
    }
    Value::Object(out)
}

/// One catalog sync: fetch models.dev (etag-conditional), build
/// the delta catalog, write it atomically with the slim raw copy.
/// Shared by manual POST and the auto-sync timer; callers hold
/// `CATALOG_SYNC_LOCK`. Updates the singleton's
/// `running`/`lastError`/`lastResult`. A 304 leaves the file (and
/// its `syncedAt`) untouched, so the catalog stays stale by age
/// and the timer re-checks after one interval — an etag
/// revalidation, not a rewrite.
async fn run_catalog_sync_once(file: &Path) -> Result<Value, (StatusCode, String)> {
    catalog_runtime_update(|r| r.running = true);
    let result = run_catalog_sync_inner(file).await;
    catalog_runtime_update(|r| {
        r.running = false;
        match &result {
            Ok(value) => {
                r.last_error = None;
                r.last_result = Some(value.clone());
            }
            Err((_status, msg)) => r.last_error = Some(msg.clone()),
        }
    });
    result
}

async fn run_catalog_sync_inner(file: &Path) -> Result<Value, (StatusCode, String)> {
    let (state, _) = sync_state_for(file);
    let etag_prev = state
        .get("etag")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let file_version = state
        .get("fileVersion")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut req = client
        .get(CATALOG_SYNC_URL)
        .header("accept", "application/json");
    if !etag_prev.is_empty() && file_version == 2 {
        req = req.header("if-none-match", etag_prev.clone());
    }
    let resp = req.send().await.map_err(|e| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("catalog sync fetch failed: {e}"),
        )
    })?;
    if resp.status().as_u16() == 304 {
        return Ok(json!({"status": "unchanged"}));
    }
    if !resp.status().is_success() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("catalog sync HTTP {}", resp.status().as_u16()),
        ));
    }
    let etag_new = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let catalog: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("catalog sync parse failed: {e}"),
            )
        })?;
    let entries: Vec<openproxy_core::models_catalog::CatalogEntry> = collect_catalog_entries()
        .into_iter()
        .filter_map(|v| openproxy_core::models_catalog::CatalogEntry::from_value(&v).ok())
        .collect();
    let built = openproxy_core::models_catalog::build_catalog(&catalog, &entries).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("catalog build failed: {e}"),
        )
    })?;
    let mut built_val = built.to_value();
    if let Some(obj) = built_val.as_object_mut() {
        obj.insert("v".into(), json!(2));
        obj.insert(
            "etag".into(),
            etag_new.clone().map(Value::String).unwrap_or(Value::Null),
        );
        obj.insert("syncedAt".into(), json!(catalog_now_ms()));
    }
    let serialized = serde_json::to_vec(&built_val).unwrap_or_default();
    write_atomic(file, &serialized).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let raw_file = file.with_file_name("model-catalog-raw.json");
    if let Ok(raw_ser) = serde_json::to_vec(&slim_upstream(&catalog)) {
        let _ = write_atomic(&raw_file, &raw_ser);
    }
    let models_count = built_val
        .get("models")
        .and_then(Value::as_object)
        .map(|o| o.len())
        .unwrap_or(0);
    let providers_count = built_val
        .get("providers")
        .and_then(Value::as_object)
        .map(|o| o.len())
        .unwrap_or(0);
    Ok(
        json!({"status":"updated","etag": etag_new, "bytes": serialized.len(), "models": models_count, "providers": providers_count}),
    )
}

/// POST /api/models/catalog-sync (`catalog-sync/route.js:25-31` + sync.js):
/// force one sync now. 409 busy body when a manual or timer sync
/// is already running.
pub async fn catalog_sync_post() -> Response {
    let Ok(_guard) = CATALOG_SYNC_LOCK.try_lock() else {
        let last_error = CATALOG_SYNC_RUNTIME
            .lock()
            .ok()
            .and_then(|r| r.last_error.clone())
            .unwrap_or_default();
        return (StatusCode::CONFLICT, Json(post_busy_body(&last_error))).into_response();
    };
    match run_catalog_sync_once(&catalog_file()).await {
        Ok(result) => Json(post_success_body(&result)).into_response(),
        Err((status, msg)) => (status, Json(json!({"error": msg}))).into_response(),
    }
}

// ---- /api/models/test ---------------------------------------------------------

/// `if (!model)`.
fn has_model(body: &Value) -> bool {
    body.get("model").is_some_and(js_truthy)
}

/// String-or-error-message detail (`parsed?.error?.message || parsed?.error`).
fn error_detail(parsed: &Value) -> Option<String> {
    let e = parsed.get("error")?;
    if let Some(m) = e.get("message").and_then(Value::as_str) {
        return Some(m.to_string());
    }
    match e {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Oracle route returns `NextResponse.json(result)` (HTTP 200) for ping outcomes.
fn ping_result(status: u16, latency_ms: u64, error: String) -> Response {
    Json(json!({"ok": false, "latencyMs": latency_ms, "error": error, "status": status}))
        .into_response()
}

/// Parse an in-process `/v1` response body into (status, parsed, raw).
async fn collect_response(resp: Response) -> (u16, Option<Value>, String) {
    let status = resp.status().as_u16();
    let bytes = to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    let parsed = serde_json::from_str(&raw).ok();
    (status, parsed, raw)
}

/// POST /api/models/test (`test/route.js:5-14`, `ping.js` `pingModelByKind`).
/// Missing model → 400. `llm` (default) pings in-process via
/// in-process `/v1` handlers. Unknown kinds fall through to the llm
/// ping exactly like oracle `ping.js` (only embedding/image/stt/
/// systemone branch; everything else is the chat ping).
/// Boxed non-inlined boundary (round 39 binary trim, same pattern
/// as `precise_dispatch::precise_chat_attempt`): the plain
/// `async fn` poll was cloned into 4 codegen units (280,740 B
/// total in the retained release rlib). Axum accepts the boxed
/// future as the handler future; behavior is unchanged apart
/// from one allocation per call, on a path that already pings
/// an upstream model.
#[inline(never)]
pub fn model_test_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>> {
    Box::pin(model_test_post_inner(State(state), Json(body)))
}

async fn model_test_post_inner(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    if !has_model(&body) {
        return err(StatusCode::BAD_REQUEST, "Model required");
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let kind = body
        .get("kind")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("llm")
        .to_string();
    let kind = match kind.as_str() {
        "embedding" | "image" | "stt" | "systemone" => kind,
        _ => "llm".to_string(),
    };
    let start = Instant::now();
    let latency_ms = |s: Instant| s.elapsed().as_millis() as u64;

    match kind.as_str() {
        "llm" => {
            let ping_body = json!({
                "model": model,
                "max_tokens": 1024,
                "stream": false,
                "messages": [{"role": "user", "content": "hi"}],
            });
            let resp = crate::v1_post_chat(
                State(state),
                axum::http::HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                Json(ping_body),
            )
            .await;
            let (status, parsed_opt, raw) = collect_response(resp).await;
            let latency = latency_ms(start);
            let parsed = parsed_opt.unwrap_or(Value::Null);

            if !(200..300).contains(&status) {
                let detail = error_detail(&parsed)
                    .or_else(|| {
                        parsed
                            .get("msg")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        parsed
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or(raw);
                let err_str = if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {}", trunc(&detail, 500))
                };
                return ping_result(status, latency, err_str);
            }
            if let Some(emsg) = error_detail(&parsed) {
                return ping_result(status, latency, trunc(&emsg, 240));
            }
            let provider_status = parsed.get("status").cloned();
            let provider_msg = parsed
                .get("msg")
                .or_else(|| parsed.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let bad_provider_status = match &provider_status {
                None | Some(Value::Null) => false,
                Some(v) => {
                    let s = v.to_string();
                    let s = s.trim_matches('"');
                    s != "200" && s != "0"
                }
            };
            if bad_provider_status {
                if let Some(msg) = provider_msg {
                    let ps = provider_status
                        .as_ref()
                        .map(|v| match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    return ping_result(
                        status,
                        latency,
                        format!("Provider status {ps}: {}", trunc(&msg, 240)),
                    );
                }
            }
            let choices = parsed.get("choices").and_then(Value::as_array);
            let has_choices = choices.is_some_and(|c| !c.is_empty());
            let first = choices
                .and_then(|c| c.first())
                .cloned()
                .unwrap_or(Value::Null);
            let msg = first.get("message").cloned().unwrap_or(Value::Null);
            let has_reasoning = [
                "reasoning",
                "reasoning_content",
                "thinking",
                "thinking_content",
            ]
            .iter()
            .any(|k| js_truthy(msg.get(*k).unwrap_or(&Value::Null)));
            let content_empty = msg
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .is_empty();
            if has_choices
                && first.get("finish_reason").and_then(Value::as_str) == Some("length")
                && content_empty
                && has_reasoning
            {
                return Json(json!({
                    "ok": true, "latencyMs": latency, "error": null, "status": status,
                    "note": "reasoning-only response (length-limited)"
                }))
                .into_response();
            }
            if !has_choices {
                return ping_result(
                    status,
                    latency,
                    "Provider returned no completion choices for this model".to_string(),
                );
            }
            Json(json!({"ok": true, "latencyMs": latency, "error": null, "status": status}))
                .into_response()
        }
        "embedding" => {
            let ping_body = json!({"model": model, "input": "test"});
            let resp = crate::v1_embeddings_post(
                State(state),
                axum::http::HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                Json(ping_body),
            )
            .await;
            let (status, parsed_opt, raw) = collect_response(resp).await;
            let latency = latency_ms(start);
            let parsed = parsed_opt.unwrap_or(Value::Null);
            if !(200..300).contains(&status) {
                let detail = error_detail(&parsed)
                    .or_else(|| {
                        parsed
                            .get("msg")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        parsed
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or(raw);
                let err_str = if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {}", trunc(&detail, 240))
                };
                return ping_result(status, latency, err_str);
            }
            let has_embedding = parsed
                .get("data")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|d| d.get("embedding"))
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if !has_embedding {
                return ping_result(
                    status,
                    latency,
                    "Provider returned no embedding data".to_string(),
                );
            }
            Json(json!({"ok": true, "latencyMs": latency, "error": null, "status": status}))
                .into_response()
        }
        "image" => {
            let ping_body = json!({"model": model, "prompt": "test"});
            let resp = crate::v1_images_generations_post(
                State(state),
                axum::http::HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                Json(ping_body),
            )
            .await;
            let (status, parsed_opt, raw) = collect_response(resp).await;
            let latency = latency_ms(start);
            let parsed = parsed_opt.unwrap_or(Value::Null);
            if !(200..300).contains(&status) {
                let detail = error_detail(&parsed)
                    .or_else(|| {
                        parsed
                            .get("msg")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        parsed
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or(raw);
                let err_str = if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {}", trunc(&detail, 240))
                };
                return ping_result(status, latency, err_str);
            }
            let has_images = parsed
                .get("data")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if !has_images {
                return ping_result(
                    status,
                    latency,
                    "Provider returned no image data for this model".to_string(),
                );
            }
            Json(json!({"ok": true, "latencyMs": latency, "error": null, "status": status}))
                .into_response()
        }
        "systemone" => {
            let ping_body = json!({
                "model": model,
                "state": "Customer: I was charged twice for my order this morning.",
                "questions": {"probe": {"type": "noul", "instructions": "Is the customer reporting a billing problem?"}}
            });
            let resp = crate::v1_systemone_post(
                axum::extract::State(state.clone()),
                axum::http::HeaderMap::new(),
                axum::http::Uri::from_static("/"),
                Json(ping_body),
            )
            .await;
            let (status, parsed_opt, raw) = collect_response(resp).await;
            let latency = latency_ms(start);
            let parsed = parsed_opt.unwrap_or(Value::Null);
            if !(200..300).contains(&status) {
                let detail = error_detail(&parsed)
                    .or_else(|| {
                        parsed
                            .get("msg")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        parsed
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or(raw);
                let err_str = if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {}", trunc(&detail, 240))
                };
                return ping_result(status, latency, err_str);
            }
            let has_answers = parsed
                .get("answers")
                .and_then(Value::as_object)
                .map(|o| !o.is_empty())
                .unwrap_or(false);
            if !has_answers {
                return ping_result(
                    status,
                    latency,
                    "Provider returned no answers for this model".to_string(),
                );
            }
            Json(json!({"ok": true, "latencyMs": latency, "error": null, "status": status}))
                .into_response()
        }
        "stt" => {
            // oracle posts multipart FormData with silent wav. In-process proxy is 501 after validation;
            // we send a minimal multipart probe so handler can apply validation and return honest status.
            let boundary = "----op-probe";
            let body = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\r\n--{boundary}--\r\n"
            );
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/audio/transcriptions")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(axum::body::Body::from(body))
                .unwrap();
            let resp = crate::v1_audio_transcriptions_post(State(state.clone()), req).await;
            let (status, parsed_opt, raw) = collect_response(resp).await;
            let latency = latency_ms(start);
            let parsed = parsed_opt.unwrap_or(Value::Null);
            if !(200..300).contains(&status) {
                let detail = error_detail(&parsed)
                    .or_else(|| {
                        parsed
                            .get("msg")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or(raw);
                return ping_result(
                    status,
                    latency,
                    if detail.is_empty() {
                        format!("HTTP {status}")
                    } else {
                        format!("HTTP {status}: {}", trunc(&detail, 240))
                    },
                );
            }
            let text = parsed.get("text").and_then(Value::as_str).unwrap_or("");
            if text.trim().is_empty() {
                return ping_result(
                    status,
                    latency,
                    "Provider returned no transcription text for this model".to_string(),
                );
            }
            Json(json!({"ok": true, "latencyMs": latency, "error": null, "status": status}))
                .into_response()
        }
        // Unreachable: kind normalized above (unknown -> llm).
        _ => ping_result(500, latency_ms(start), "unknown ping kind".to_string()),
    }
}

// ---- /api/models/favorites (NO_ORACLE — OpenProxy UI contract) ----------------

/// Settings key holding the favorites map (`{[alias]: string[]}`).
const FAVORITES_KEY: &str = "modelFavorites";

/// Sanitize a stored favorites value to `{[alias]: string[]}`:
/// non-array entries are dropped, non-string items filtered out.
fn shape_favorites(value: Option<&Value>) -> Value {
    let mut out = Map::new();
    if let Some(obj) = value.and_then(Value::as_object) {
        for (alias, entry) in obj {
            if let Some(list) = entry.as_array() {
                let cleaned: Vec<Value> = list
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| Value::String(s.to_string())))
                    .collect();
                out.insert(alias.clone(), Value::Array(cleaned));
            }
        }
    }
    Value::Object(out)
}

/// Replace one alias's list in the favorites map (PUT body semantics,
/// `availableModels.ts:355-374`): the UI sends the full next list.
fn merge_favorites(current: &Value, alias: &str, list: &[String]) -> Value {
    let mut out = current.as_object().cloned().unwrap_or_default();
    out.insert(
        alias.to_string(),
        Value::Array(list.iter().cloned().map(Value::String).collect()),
    );
    Value::Object(out)
}

/// PUT validation (`availableModels.ts:367` sends `{alias, favorites}`):
/// alias must be a non-empty string and `favorites` an array of
/// strings only.
fn parse_favorites_put(body: &Value) -> Option<(String, Vec<String>)> {
    let alias = body
        .get("alias")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let list = body.get("favorites")?.as_array()?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        out.push(item.as_str()?.to_string());
    }
    Some((alias, out))
}

/// GET /api/models/favorites → `{favorites}` (UI contract,
/// `availableModels.ts:320,334-349`). No JS oracle; error strings
/// follow the sibling routes' `Failed to fetch …` shape.
pub async fn favorites_get(State(state): State<AppState>) -> Response {
    let raw = match state.store.read_raw_settings() {
        Ok(r) => r,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch favorites",
            );
        }
    };
    let favorites = shape_favorites(raw.get(FAVORITES_KEY));
    Json(json!({"favorites": favorites})).into_response()
}

/// PUT /api/models/favorites `{alias, favorites}` → `{favorites}`
/// merged (UI contract, `availableModels.ts:321,363-368`).
pub async fn favorites_put(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let Some((alias, list)) = parse_favorites_put(&body) else {
        return err(
            StatusCode::BAD_REQUEST,
            "alias and favorites (string[]) required",
        );
    };
    let raw = match state.store.read_raw_settings() {
        Ok(r) => r,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to save favorites",
            );
        }
    };
    let current = shape_favorites(raw.get(FAVORITES_KEY));
    let merged = merge_favorites(&current, &alias, &list);
    if state
        .store
        .update_settings(&json!({FAVORITES_KEY: merged.clone()}))
        .is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save favorites",
        );
    }
    Json(json!({"favorites": merged})).into_response()
}

// ---- /api/catalog (NO_ORACLE — OpenProxy UI contract) -------------------------

/// Model kind via the `get_model_kind_value` seam
/// (`m?.kind || m?.type || fallback`, `crates/core/src/constants.rs`),
/// defaulting/falling back to `"llm"`. `ai_models()` rows carry no
/// kind/type today, so this is `"llm"` in practice (documented
/// divergence in the module doc).
fn model_kind(row: &Value) -> String {
    // Exact registry kind first (embedded non-LLM table), then the
    // snapshot seam.
    if let (Some(alias), Some(id)) = (
        row.get("provider").and_then(Value::as_str),
        row.get("model")
            .and_then(Value::as_str)
            .or_else(|| row.get("id").and_then(Value::as_str)),
    ) {
        if let Some(kind) = crate::v1_models_subroutes::registry_first_kind(alias, id) {
            return kind;
        }
    }
    match get_model_kind_value(row.clone(), Some(json!("llm"))) {
        Ok(Value::String(s)) if !s.is_empty() => s,
        _ => "llm".to_string(),
    }
}

/// `{providerIdToAlias, providerModels}` from `ai_models()` rows
/// (`{provider: alias, model: id, name}`): models grouped by provider
/// alias in first-seen order; `providerIdToAlias` maps each provider
/// id (via `resolve_provider_id_value`) whose registered alias
/// (`get_provider_alias_value`) is the group key back to that alias.
fn build_catalog(rows: &[Value]) -> Value {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<Value>> = HashMap::new();
    for row in rows {
        let Some(provider) = row
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(id) = row
            .get("model")
            .and_then(Value::as_str)
            .or_else(|| row.get("id").and_then(Value::as_str))
        else {
            continue;
        };
        if !groups.contains_key(provider) {
            groups.insert(provider.to_string(), Vec::new());
            order.push(provider.to_string());
        }
        let name = row.get("name").and_then(Value::as_str).unwrap_or(id);
        groups.get_mut(provider).unwrap().push(json!({
            "id": id,
            "name": name,
            "kind": model_kind(row),
        }));
    }
    let mut provider_id_to_alias = Map::new();
    for alias in &order {
        if let Ok(Value::String(provider_id)) =
            resolve_provider_id_value(Value::String(alias.clone()))
        {
            if provider_id == *alias {
                continue;
            }
            if let Ok(Value::String(registered)) =
                get_provider_alias_value(Value::String(provider_id.clone()))
            {
                if registered == *alias {
                    provider_id_to_alias.insert(provider_id, Value::String(alias.clone()));
                }
            }
        }
    }
    let provider_models: Vec<Value> = order
        .iter()
        .map(|alias| {
            json!({
                "alias": alias,
                "models": groups.get(alias).cloned().unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "providerIdToAlias": Value::Object(provider_id_to_alias),
        "providerModels": provider_models,
    })
}

/// GET /api/catalog (UI contract, `catalogStore.ts:38-53`). No JS
/// route oracle; the embedded `ai_models()` snapshot is the source.
/// The body (~100 KB) is a pure function of that static snapshot,
/// so it is serialized/hashed once and served conditional/gzip
/// (see `conditional_json`); identity bytes are unchanged.
pub async fn catalog_get(headers: HeaderMap) -> Response {
    static BODY: std::sync::OnceLock<crate::conditional_json::ConditionalJsonBody> =
        std::sync::OnceLock::new();
    BODY.get_or_init(|| {
        let value = build_catalog(&openproxy_http_api::catalog::ai_models());
        crate::conditional_json::ConditionalJsonBody::from_vec(
            serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec()),
            crate::conditional_json::VARY_DASHBOARD,
        )
    })
    .respond(&headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openproxy_providers::catalog_sync::get_body;
    use serde_json::json;
    use std::path::PathBuf;

    // ---- custom ---------------------------------------------------------------

    #[test]
    fn catalog_entries_resolve_alias_to_provider_id() {
        // ai-models rows are keyed by alias (cc…); overlay entries must
        // carry provider ids or models.dev lookup misses (claude→anthropic).
        let entries = collect_catalog_entries();
        assert!(!entries.is_empty());
        assert!(
            entries.iter().all(|e| e["provider"] != json!("cc")),
            "alias cc must resolve to claude"
        );
        assert!(
            entries.iter().any(|e| e["provider"] == json!("claude")),
            "expected claude entries from cc rows"
        );
    }

    #[test]
    fn custom_key_format() {
        assert_eq!(custom_key("mx", "m1", "llm"), "mx|m1|llm");
        assert_eq!(custom_key("mx", "m1", "stt"), "mx|m1|stt");
    }

    #[test]
    fn custom_post_shape_defaults_and_sanitizes() {
        // Minimal body: type defaults to llm, no caps/transport keys.
        let shaped = custom_post_shape(&json!({"providerAlias": "mx", "id": "m1"})).unwrap();
        assert_eq!(shaped["type"], json!("llm"));
        assert!(shaped.get("caps").is_none());
        assert!(shaped.get("transport").is_none());
        // Caps: boolean whitelist only (vision/search/reasoning),
        // other keys and non-booleans dropped; empty result omits
        // the field.
        let shaped = custom_post_shape(&json!({
            "providerAlias": "mx", "id": "m1", "type": "llm", "name": "M1",
            "caps": {"vision": true, "search": true, "reasoning": "yes"},
            "transport": "gemini-live",
        }))
        .unwrap();
        assert_eq!(shaped["caps"], json!({"vision": true, "search": true}));
        // Transport only survives for stt.
        assert!(shaped.get("transport").is_none());
        let shaped = custom_post_shape(&json!({
            "providerAlias": "mx", "id": "s1", "type": "stt",
            "transport": "gemini-live",
            "caps": {"reasoning": false},
        }))
        .unwrap();
        assert_eq!(shaped["transport"], json!("gemini-live"));
        assert_eq!(shaped["caps"], json!({"reasoning": false}));
        // Unknown transport dropped.
        let shaped = custom_post_shape(&json!({
            "providerAlias": "mx", "id": "s1", "type": "stt", "transport": "other",
        }))
        .unwrap();
        assert!(shaped.get("transport").is_none());
    }

    #[test]
    fn custom_post_shape_requires_alias_and_id() {
        assert!(custom_post_shape(&json!({"id": "m1"})).is_err());
        assert!(custom_post_shape(&json!({"providerAlias": "mx"})).is_err());
        assert!(custom_post_shape(&json!({"providerAlias": "", "id": "m1"})).is_err());
        assert!(custom_post_shape(&json!({"providerAlias": "mx", "id": null})).is_err());
        assert!(custom_post_shape(&json!([])).is_err());
    }

    #[test]
    fn merge_custom_added_and_name_fallback() {
        let incoming = custom_post_shape(&json!({"providerAlias": "mx", "id": "m1"})).unwrap();
        let (value, added) = merge_custom(None, &incoming);
        assert!(added);
        assert_eq!(value["name"], json!("m1"));
        assert_eq!(value["providerAlias"], json!("mx"));
        assert_eq!(value["type"], json!("llm"));
        // Explicit name wins.
        let incoming =
            custom_post_shape(&json!({"providerAlias": "mx", "id": "m1", "name": "Nice"})).unwrap();
        let (value, added) = merge_custom(None, &incoming);
        assert!(added);
        assert_eq!(value["name"], json!("Nice"));
    }

    #[test]
    fn merge_custom_existing_preserves_omitted_fields() {
        let prev = json!({
            "providerAlias": "mx", "id": "m1", "type": "llm",
            "name": "Old", "caps": {"vision": true}, "transport": "keep-me",
        });
        // Re-add with only a name: caps/transport/identity preserved,
        // added=false, name updated.
        let incoming =
            custom_post_shape(&json!({"providerAlias": "mx", "id": "m1", "name": "New"})).unwrap();
        let (value, added) = merge_custom(Some(&prev), &incoming);
        assert!(!added);
        assert_eq!(value["name"], json!("New"));
        assert_eq!(value["caps"], json!({"vision": true}));
        assert_eq!(value["transport"], json!("keep-me"));
        // Empty-string name does not overwrite (JS `name ? {name} : {}`).
        let incoming =
            custom_post_shape(&json!({"providerAlias": "mx", "id": "m1", "name": ""})).unwrap();
        let (value, _) = merge_custom(Some(&prev), &incoming);
        assert_eq!(value["name"], json!("Old"));
        // New caps overwrite the old caps wholesale.
        let incoming = custom_post_shape(&json!({
            "providerAlias": "mx", "id": "m1", "caps": {"reasoning": true},
        }))
        .unwrap();
        let (value, _) = merge_custom(Some(&prev), &incoming);
        assert_eq!(value["caps"], json!({"reasoning": true}));
        assert_eq!(value["name"], json!("Old"));
    }

    // ---- availability ----------------------------------------------------------

    #[test]
    fn availability_lock_parsing_known_values() {
        assert_eq!(
            iso_to_epoch_ms("2026-12-09T00:00:00.000Z"),
            Some(1_796_774_400_000.0)
        );
        assert_eq!(iso_to_epoch_ms("1970-01-01T00:00:01.500Z"), Some(1_500.0));
        assert_eq!(iso_to_epoch_ms("garbage"), None);
        assert_eq!(lock_time_ms(&json!(1_060_500)), Some(1_060_500.0));
        assert_eq!(
            lock_time_ms(&json!("1970-01-01T00:20:00.000Z")),
            Some(1_200_000.0)
        );
    }

    #[test]
    fn availability_cooldown_and_unavailable_entries() {
        let now = 1_000_000.0_f64;
        let conns = vec![
            json!({
                "id": "c1", "provider": "claude", "name": "Main",
                "lastError": "boom",
                "modelLock_cc/claude-sonnet-5": "1970-01-01T00:20:00.000Z",
                "modelLock_cc/expired": "1970-01-01T00:00:01.000Z",
                "modelLock_cc/falsy": null,
            }),
            json!({
                "id": "c2", "provider": "openai", "email": "a@b.c",
                "testStatus": "unavailable", "lastError": "down",
            }),
            json!({
                "id": "c3", "provider": "deepseek",
                "testStatus": "unavailable",
                "modelLock___all": "1970-01-01T00:30:00.000Z",
            }),
            json!({"id": "c4", "provider": "gemini", "testStatus": "active"}),
        ];
        let models = availability_models(&conns, now);
        assert_eq!(models.len(), 3);
        // Active cooldown lock only (expired/falsy skipped).
        assert_eq!(models[0]["status"], json!("cooldown"));
        assert_eq!(models[0]["model"], json!("cc/claude-sonnet-5"));
        assert_eq!(models[0]["until"], json!("1970-01-01T00:20:00.000Z"));
        assert_eq!(models[0]["provider"], json!("claude"));
        assert_eq!(models[0]["connectionId"], json!("c1"));
        assert_eq!(models[0]["connectionName"], json!("Main"));
        assert_eq!(models[0]["lastError"], json!("boom"));
        // Unavailable with no locks → __all entry, name falls back to email.
        assert_eq!(models[1]["status"], json!("unavailable"));
        assert_eq!(models[1]["model"], json!("__all"));
        assert_eq!(models[1]["connectionName"], json!("a@b.c"));
        assert!(models[1].get("until").is_none());
        // Unavailable WITH a lock → only the cooldown entry (no extra
        // __all), connectionName falls back to id, lastError null.
        assert_eq!(models[2]["status"], json!("cooldown"));
        assert_eq!(models[2]["model"], json!("__all"));
        assert_eq!(models[2]["connectionName"], json!("c3"));
        assert_eq!(models[2]["lastError"], Value::Null);
        // Empty-suffix key also reports __all.
        let locks = active_model_locks(&json!({"modelLock_": "1970-01-01T00:20:00.000Z"}), now);
        assert_eq!(locks.len(), 1);
        assert_eq!(locks[0].0, "__all");
    }

    #[test]
    fn clear_cooldown_parse_validation() {
        assert_eq!(
            parse_clear_cooldown(&json!({
                "action": "clearCooldown", "provider": "claude", "model": "cc/x",
            })),
            Some(("claude".to_string(), "cc/x".to_string()))
        );
        assert_eq!(
            parse_clear_cooldown(&json!({"action": "other", "provider": "p", "model": "m"})),
            None
        );
        assert_eq!(
            parse_clear_cooldown(&json!({"action": "clearCooldown", "provider": "p"})),
            None
        );
        assert_eq!(
            parse_clear_cooldown(&json!({"action": "clearCooldown", "provider": "", "model": "m"})),
            None
        );
        assert_eq!(parse_clear_cooldown(&json!({})), None);
    }

    #[tokio::test]
    async fn availability_reflects_table_lock_and_clear_cooldown_clears_it() {
        use axum::extract::State as AxumState;
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        let conn = store
            .create_provider_connection(&json!({
                "provider": "claude", "authType": "apikey",
                "name": "Main", "apiKey": "test-key", "isActive": true,
            }))
            .unwrap();
        let conn_id = conn["id"].as_str().unwrap().to_string();
        // Table-only lock (no legacy field) via the gateway marker.
        openproxy_gateway::account_selection::mark_account_failure(
            &store,
            &conn_id,
            "claude",
            Some("claude-sonnet-5"),
            600_000,
            2,
            Some("rate limited"),
            crate::now_epoch_ms(),
        )
        .unwrap();
        let state = AppState {
            store: std::sync::Arc::new(store),
            data_dir: None,
        };
        let resp = availability_get(AxumState(state.clone())).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["unavailableCount"], json!(1), "{body}");
        assert_eq!(body["models"][0]["status"], json!("cooldown"));
        assert_eq!(body["models"][0]["model"], json!("claude-sonnet-5"));
        assert_eq!(body["models"][0]["lastError"], json!("rate limited"));
        assert!(body["models"][0]["until"].as_str().is_some());
        // clearCooldown clears the table row too.
        let resp = availability_post(
            AxumState(state.clone()),
            Json(json!({
                "action": "clearCooldown",
                "provider": "claude",
                "model": "claude-sonnet-5",
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(state.store.account_locks_for(&conn_id).unwrap().is_empty());
        let resp = availability_get(AxumState(state)).await;
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["unavailableCount"], json!(0), "{body}");
    }

    // ---- catalog-sync ----------------------------------------------------------

    fn temp_catalog_file(name: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "openproxy-models-extra-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn catalog_sync_state_missing_file_is_default_with_null_catalog() {
        let file = temp_catalog_file("model-catalog.json");
        let (state, summary) = sync_state_for(&file);
        assert!(summary.is_none());
        assert_eq!(state["running"], json!(false));
        assert_eq!(state["lastSync"], Value::Null);
        assert_eq!(state["lastError"], Value::Null);
        assert_eq!(state["lastResult"], Value::Null);
        assert_eq!(state["etag"], Value::Null);
        assert_eq!(state["fileVersion"], Value::Null);
        assert_eq!(state["url"], json!("https://models.dev/api.json"));
        assert_eq!(state["intervalMs"], json!(3_600_000));
        assert_eq!(state["maxAgeMs"], json!(86_400_000));
        assert_eq!(state["stale"], json!(true));
        assert_eq!(state["file"], json!(file.display().to_string()));
        let body = get_body(&state, summary.as_ref());
        assert_eq!(body["catalog"], Value::Null);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn catalog_sync_state_restores_from_file() {
        let file = temp_catalog_file("model-catalog.json");
        let content =
            r#"{"v":3,"etag":"E1","syncedAt":42,"models":{"a":{},"b":{}},"providers":{"p":{}}}"#;
        std::fs::write(&file, content).unwrap();
        let (state, summary) = sync_state_for(&file);
        assert_eq!(state["etag"], json!("E1"));
        assert_eq!(state["fileVersion"], json!(3));
        assert!(state["lastSync"].is_number());
        let summary = summary.unwrap();
        assert_eq!(summary["syncedAt"], json!(42));
        assert_eq!(summary["models"], json!(2));
        assert_eq!(summary["providers"], json!(1));
        assert_eq!(summary["bytes"], json!(content.len() as u64));
        let body = get_body(&state, Some(&summary));
        assert_eq!(body["catalog"]["models"], json!(2));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
        // Corrupt JSON → default state + null catalog (route catch).
        let file = temp_catalog_file("model-catalog.json");
        std::fs::write(&file, "not json").unwrap();
        let (state, summary) = sync_state_for(&file);
        assert!(summary.is_none());
        assert_eq!(state["etag"], Value::Null);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    fn auto_sync_test_config(interval_ms: u64, max_age_ms: u64) -> CatalogAutoSyncConfig {
        CatalogAutoSyncConfig {
            enabled: true,
            interval: std::time::Duration::from_millis(interval_ms),
            max_age: Some(std::time::Duration::from_millis(max_age_ms)),
        }
    }

    fn write_fresh_catalog(file: &Path) {
        std::fs::write(
            file,
            format!(
                r#"{{"v":2,"syncedAt":{},"models":{{}},"providers":{{}}}}"#,
                catalog_now_ms()
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn catalog_auto_sync_timer_syncs_missing_then_leaves_fresh_alone() {
        // Missing catalog: first wake syncs. The fake sync writes
        // a fresh catalog, so later interval wakes must not
        // re-sync while it is inside the max age.
        let file = temp_catalog_file("model-catalog.json");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fake_calls = calls.clone();
        let fake_file = file.clone();
        let task = tokio::spawn(catalog_auto_sync_loop(
            auto_sync_test_config(20, 10_000),
            file.clone(),
            std::time::Duration::ZERO,
            move || {
                let calls = fake_calls.clone();
                let file = fake_file.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    write_fresh_catalog(&file);
                    Ok(json!({"status": "updated"}))
                }
            },
        ));
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        task.abort();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[tokio::test]
    async fn catalog_auto_sync_timer_expires_stale_and_rate_limits_failures() {
        // Catalog already past max age and every sync fails: the
        // timer retries, but spaced by the interval (no busy
        // loop hammering the upstream).
        let file = temp_catalog_file("model-catalog.json");
        std::fs::write(&file, r#"{"v":2,"syncedAt":1,"models":{},"providers":{}}"#).unwrap();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fake_calls = calls.clone();
        let task = tokio::spawn(catalog_auto_sync_loop(
            auto_sync_test_config(30, 10),
            file.clone(),
            std::time::Duration::ZERO,
            move || {
                let calls = fake_calls.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Err("upstream down".to_string())
                }
            },
        ));
        tokio::time::sleep(std::time::Duration::from_millis(140)).await;
        task.abort();
        let n = calls.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            (2..=8).contains(&n),
            "expected interval-spaced retries, got {n}"
        );
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[tokio::test]
    async fn catalog_auto_sync_timer_waits_for_expiry_of_fresh_catalog() {
        // Fresh at start, expires after ~80ms: no sync before
        // expiry, one sync after it (fake refreshes the file).
        let file = temp_catalog_file("model-catalog.json");
        write_fresh_catalog(&file);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fake_calls = calls.clone();
        let fake_file = file.clone();
        let task = tokio::spawn(catalog_auto_sync_loop(
            auto_sync_test_config(20, 80),
            file.clone(),
            std::time::Duration::ZERO,
            move || {
                let calls = fake_calls.clone();
                let file = fake_file.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    write_fresh_catalog(&file);
                    Ok(json!({"status": "updated"}))
                }
            },
        ));
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "fresh catalog must not sync before expiry"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        task.abort();
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "expired catalog must auto-sync"
        );
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn catalog_auto_sync_disabled_config_does_not_spawn() {
        let file = temp_catalog_file("model-catalog.json");
        let disabled = CatalogAutoSyncConfig::parse(Some("0"), None, None);
        assert!(!spawn_catalog_auto_sync_with(disabled, file.clone()));
        let zero_interval = CatalogAutoSyncConfig::parse(None, Some("0"), None);
        assert!(!spawn_catalog_auto_sync_with(zero_interval, file.clone()));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[tokio::test]
    async fn catalog_sync_post_busy_is_409() {
        // Hold the sync lock as the timer would; a manual POST
        // must get the busy body, not a second concurrent fetch.
        let _guard = CATALOG_SYNC_LOCK.lock().await;
        let resp = catalog_sync_post().await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            body["error"].as_str().is_some_and(|e| !e.is_empty()),
            "{body}"
        );
    }

    #[test]
    fn catalog_runtime_overlay_gates_next_sync_on_auto_sync() {
        catalog_runtime_update(|r| r.next_sync_ms = Some(123_456));
        let mut body = json!({"running": false, "nextSync": null});
        overlay_catalog_runtime(&mut body, true);
        assert_eq!(body["nextSync"], json!(123_456));
        let mut body = json!({"running": false, "nextSync": null});
        overlay_catalog_runtime(&mut body, false);
        assert_eq!(body["nextSync"], Value::Null);
        assert!(body.get("lastError").is_some());
        assert!(body.get("lastResult").is_some());
    }

    #[test]
    fn catalog_sync_busy_body_fallback() {
        // Oracle: `lastError || "sync in progress"`.
        assert_eq!(post_busy_body(""), json!({"error": "sync in progress"}));
        assert_eq!(
            post_busy_body("sync in progress"),
            json!({"error": "sync in progress"})
        );
    }

    // ---- model test ------------------------------------------------------------

    #[test]
    fn model_test_requires_model() {
        assert!(!has_model(&json!({})));
        assert!(!has_model(&json!({"model": ""})));
        assert!(!has_model(&json!({"model": null})));
        assert!(!has_model(&json!({"model": false})));
        assert!(has_model(&json!({"model": "gpt-4o"})));
        assert!(has_model(&json!({"model": "x", "kind": "embedding"})));
    }

    // ---- favorites -------------------------------------------------------------

    #[test]
    fn favorites_shape_sanitizes() {
        assert_eq!(shape_favorites(None), json!({}));
        assert_eq!(shape_favorites(Some(&json!("nope"))), json!({}));
        let shaped = shape_favorites(Some(&json!({
            "cc": ["a", 1, "b", null, true],
            "cu": "not-an-array",
            "gc": [],
        })));
        assert_eq!(shaped, json!({"cc": ["a", "b"], "gc": []}));
    }

    #[test]
    fn favorites_merge_replaces_one_alias() {
        let current = json!({"cc": ["a"], "cu": ["x"]});
        let merged = merge_favorites(&current, "cc", &["b".to_string(), "c".to_string()]);
        assert_eq!(merged, json!({"cc": ["b", "c"], "cu": ["x"]}));
        let merged = merge_favorites(&current, "gc", &[]);
        assert_eq!(merged, json!({"cc": ["a"], "cu": ["x"], "gc": []}));
    }

    #[test]
    fn favorites_put_parse_validation() {
        assert_eq!(
            parse_favorites_put(&json!({"alias": "cc", "favorites": ["a"]})),
            Some(("cc".to_string(), vec!["a".to_string()]))
        );
        assert_eq!(
            parse_favorites_put(&json!({"alias": "", "favorites": []})),
            None
        );
        assert_eq!(parse_favorites_put(&json!({"alias": "cc"})), None);
        assert_eq!(
            parse_favorites_put(&json!({"alias": "cc", "favorites": "a"})),
            None
        );
        assert_eq!(
            parse_favorites_put(&json!({"alias": "cc", "favorites": ["a", 2]})),
            None
        );
        assert_eq!(parse_favorites_put(&json!({})), None);
    }

    // ---- catalog ----------------------------------------------------------------

    #[test]
    fn catalog_build_groups_and_kinds() {
        let rows = vec![
            json!({"provider": "cc", "model": "m1", "name": "M One"}),
            json!({"provider": "cc", "model": "m2", "name": null}),
            json!({"provider": "zz-custom", "model": "m3", "name": "M3", "kind": "image"}),
            json!({"provider": "", "model": "skip", "name": "Skip"}),
            json!({"provider": "cc"}),
        ];
        let catalog = build_catalog(&rows);
        let groups = catalog["providerModels"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["alias"], json!("cc"));
        assert_eq!(
            groups[0]["models"],
            json!([
                {"id": "m1", "name": "M One", "kind": "llm"},
                {"id": "m2", "name": "m2", "kind": "llm"},
            ])
        );
        assert_eq!(groups[1]["alias"], json!("zz-custom"));
        assert_eq!(groups[1]["models"][0]["kind"], json!("image"));
        // providerIdToAlias: built through the core seams — every entry
        // must round-trip (resolve(id) -> alias key, alias(id) == key),
        // and the real `cc` group registers its provider id if the
        // embedded table knows one.
        let map = catalog["providerIdToAlias"].as_object().unwrap();
        for (provider_id, alias) in map {
            assert_ne!(provider_id, alias.as_str().unwrap());
            assert_eq!(
                resolve_provider_id_value(Value::String(alias.as_str().unwrap().to_string()))
                    .unwrap(),
                json!(provider_id)
            );
            assert_eq!(
                get_provider_alias_value(Value::String(provider_id.clone())).unwrap(),
                alias.clone()
            );
        }
        if let Ok(Value::String(pid)) = resolve_provider_id_value(json!("cc")) {
            if pid != "cc" {
                assert_eq!(map.get(&pid), Some(&json!("cc")));
            }
        }
        // Unknown alias never maps to itself.
        assert!(!map.contains_key("zz-custom"));
    }

    #[test]
    fn catalog_build_empty_rows() {
        let catalog = build_catalog(&[]);
        assert_eq!(catalog["providerModels"], json!([]));
        assert_eq!(catalog["providerIdToAlias"], json!({}));
    }
}
