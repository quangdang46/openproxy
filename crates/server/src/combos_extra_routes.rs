//! `/api/combos/presets` (GET preview + POST create) and
//! `/api/combos/{id}/health` (GET quarantine view + DELETE clear) handlers.
//!
//! Presets mirror `js/9router/src/app/api/combos/presets/route.js:50-110`
//! and the item builder in `js/9router/src/lib/comboPresets.js:11-123`.
//! Static catalogs come from the embedded registry snapshot
//! (`openproxy_http_api::catalog::ai_models`, the same `PROVIDER_MODELS`
//! source as `getProviderModels("cu"|"cc")` at
//! `open-sse/config/providerModels.js:14-16`, built from
//! `open-sse/providers/registry/cursor.js:33` / `claude.js:61`) plus the
//! Claude Code alias table (`js/9router/src/shared/constants/cliTools.js:84-107`).
//! The live Cursor catalog fetch (`presets/route.js:12-28`, needs an HTTP
//! client this workspace does not have) is skipped: with no live models the
//! JS builder already falls back to the static `cu` registry
//! (`comboPresets.js:72-75`), and any fetch failure there returns `null`
//! the same way.
//!
//! Health has **no JS route oracle**: `js/9router/src/app/api/combos/[id]/`
//! contains only `route.js` (no `health/` sub-route), and no file in the JS
//! tree produces a `quarantined` field. The shape below is derived solely
//! from the OpenProxy UI contract (`web/src/components/CombosPageClient.tsx:873`
//! GET and `web/src/shared/components/ComboFormModal.tsx:365-374,420-428`
//! GET/DELETE, both reading `{quarantined: [{model, remainingSeconds}]}`)
//! and from the dispatcher's real quarantine state: per-connection
//! `modelLock_<model>` / `modelLock___all` expiry fields written by
//! `buildModelLockUpdate` (`open-sse/services/accountFallback.js:117-119`,
//! applied in `js/9router/src/sse/services/auth.js:275`) and read back via
//! `isModelLockActive` (`accountFallback.js:102-104`, used at
//! `auth.js:89,108,117`). Field semantics (prefix, `__all` fallback,
//! future-timestamp = locked) follow that module; the local pure helpers
//! here port only those rules (`crates/usage/src/account.rs` has the
//! reference port but is not a dependency of this crate).

use std::collections::HashSet;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

// ---- presets -------------------------------------------------------------------

/// `PRESET_SOURCES = new Set(["cursor", "claude"])` (`comboPresets.js:12`);
/// `parseSource` returns `null` for anything else (`presets/route.js:44-47`).
fn parse_source(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("cursor") => Some("cursor"),
        Some("claude") => Some("claude"),
        _ => None,
    }
}

/// Registry model ids for one provider alias, in registry order
/// (`getProviderModels(alias)` ids; `providerModels.js:14-16`).
fn catalog_ids(alias: &str) -> Vec<String> {
    openproxy_http_api::catalog::ai_models()
        .into_iter()
        .filter(|row| row.get("provider").and_then(Value::as_str) == Some(alias))
        .filter_map(|row| row.get("model").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// `pushItem` guard (`comboPresets.js:38-44`): valid combo name, not seen,
/// non-empty models. Name validity goes through the existing pure core
/// (`VALID_NAME_REGEX`, `js/9router/src/app/api/combos/route.js:7`).
fn push_item(
    out: &mut Vec<(String, Vec<String>)>,
    seen: &mut HashSet<String>,
    name: &str,
    models: Vec<String>,
) {
    if !openproxy_http_api::combos::valid_combo_name(&Value::String(name.to_string())) {
        return;
    }
    if seen.contains(name) || models.is_empty() {
        return;
    }
    seen.insert(name.to_string());
    out.push((name.to_string(), models));
}

/// `itemsFromProviderModels` (`comboPresets.js:52-61`): one
/// `{name: id, models: ["<alias>/<id>"]}` per catalog entry.
fn items_from_catalog(alias: &str, seen: &mut HashSet<String>) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for id in catalog_ids(alias) {
        let models = vec![format!("{alias}/{id}")];
        // pushItem into a scratch vec would lose the item; inline the guard.
        if !openproxy_http_api::combos::valid_combo_name(&Value::String(id.clone()))
            || seen.contains(&id)
        {
            continue;
        }
        seen.insert(id.clone());
        out.push((id, models));
    }
    out
}

/// Claude Code `defaultModels` alias → target pairs
/// (`js/9router/src/shared/constants/cliTools.js:101-106`).
const CLAUDE_DEFAULT_MODELS: &[(&str, &str)] = &[
    ("fable", "cc/claude-fable-5"),
    ("opus", "cc/claude-opus-5"),
    ("sonnet", "cc/claude-sonnet-5"),
    ("haiku", "cc/claude-haiku-4-5-20251001"),
];

/// Extra Claude Code aliases (`comboPresets.js:18-21`).
const CLAUDE_EXTRA_ALIAS_TARGETS: &[(&str, &str)] = &[
    ("default", "cc/claude-sonnet-5"),
    ("opusplan", "cc/claude-opus-5"),
];

/// `buildPresetItems` (`comboPresets.js:69-123`) minus the live-Cursor
/// branch (see module doc): static `cu` registry for `cursor`; `cc`
/// registry + tool defaults + extra aliases for `claude`. Each item gains
/// `exists` from `existingNames` (`comboPresets.js:118-122`).
fn build_preset_items(source: &str, existing_names: &HashSet<String>) -> Vec<Value> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut raw: Vec<(String, Vec<String>)> = Vec::new();
    match source {
        "cursor" => {
            raw = items_from_catalog("cu", &mut seen);
        }
        "claude" => {
            raw = items_from_catalog("cc", &mut seen);
            // `CLI_TOOLS.claude.defaultModels` (`comboPresets.js:86-93`).
            for (alias, target) in CLAUDE_DEFAULT_MODELS {
                push_item(&mut raw, &mut seen, alias, vec![(*target).to_string()]);
            }
            // `CLI_TOOLS.claude.modelAliases` + extra targets
            // (`comboPresets.js:95-101`): skip seen names, skip aliases
            // without a target.
            for (alias, target) in CLAUDE_EXTRA_ALIAS_TARGETS {
                if seen.contains(*alias) {
                    continue;
                }
                push_item(&mut raw, &mut seen, alias, vec![(*target).to_string()]);
            }
        }
        _ => {}
    }
    raw.into_iter()
        .map(|(name, models)| {
            json!({
                "name": name.clone(),
                "models": models,
                "exists": existing_names.contains(&name),
            })
        })
        .collect()
}

fn existing_combo_names(state: &AppState) -> Result<HashSet<String>, String> {
    Ok(state
        .store
        .get_combos()?
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_string))
        .collect())
}

/// GET /api/combos/presets?source=cursor|claude (`presets/route.js:50-72`).
pub async fn combos_presets_get(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(source) = parse_source(query.get("source").map(String::as_str)) else {
        return err(
            StatusCode::BAD_REQUEST,
            "source must be 'cursor' or 'claude'",
        );
    };
    let existing = match existing_combo_names(&state) {
        Ok(names) => names,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to preview combo presets",
            );
        }
    };
    let items = build_preset_items(source, &existing);
    let to_create = items.iter().filter(|i| i["exists"] == json!(false)).count();
    let to_skip = items.len() - to_create;
    Json(json!({
        "source": source,
        "items": items,
        "toCreate": to_create,
        "toSkip": to_skip,
    }))
    .into_response()
}

/// POST /api/combos/presets (`presets/route.js:75-110`): create every
/// missing preset combo (`createCombo({name, models})`, no `kind`).
pub async fn combos_presets_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let Some(source) = parse_source(body.get("source").and_then(Value::as_str)) else {
        return err(
            StatusCode::BAD_REQUEST,
            "source must be 'cursor' or 'claude'",
        );
    };
    let existing = match existing_combo_names(&state) {
        Ok(names) => names,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create combo presets",
            );
        }
    };
    let items = build_preset_items(source, &existing);
    let mut created: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    for item in &items {
        let name = item["name"].as_str().unwrap_or_default();
        if item["exists"] == json!(true) {
            skipped.push(Value::String(name.to_string()));
            continue;
        }
        // `items` were just computed against the same store snapshot, so
        // a name clash here is a store error, not a silent skip.
        let id = openproxy_db::sqlite_store::new_uuid_v4();
        let now = openproxy_db::sqlite_store::now_iso_ms();
        match state
            .store
            .create_combo(&id, name, None, &item["models"], &now)
        {
            Ok(combo) => created.push(combo),
            Err(_) => {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to create combo presets",
                );
            }
        }
    }
    Json(json!({
        "source": source,
        "created": created.clone(),
        "skipped": skipped.clone(),
        "createdCount": created.len(),
        "skippedCount": skipped.len(),
    }))
    .into_response()
}

// ---- combo health (UI contract only; no JS route oracle) -----------------------

const MODEL_LOCK_PREFIX: &str = "modelLock_";
const MODEL_LOCK_ALL: &str = "modelLock___all";

/// Provider segment of a combo model string (`alias/model`, first `/`).
/// Bare model ids (no `/`) have no provider segment → never quarantined
/// by this view (documented simplification; the JS dispatcher resolves
/// bare ids through model aliases in `getModelInfoCore`,
/// `open-sse/services/model.js:44-73`, which needs the alias map).
fn provider_token(model: &str) -> Option<&str> {
    let (head, _) = model.split_once('/')?;
    if head.is_empty() {
        None
    } else {
        Some(head)
    }
}

/// Does a connection serve provider token `token`? Exact provider-id
/// match, else alias match via the registry alias map
/// (`getProviderAlias`, `crates/core/src/constants.rs`
/// `get_provider_alias_value`).
fn connection_serves(conn_provider: &str, token: &str) -> bool {
    if conn_provider == token {
        return true;
    }
    openproxy_core::constants::get_provider_alias_value(Value::String(conn_provider.to_string()))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .as_deref()
        == Some(token)
}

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

/// Parse an ISO-8601 UTC timestamp (`...Z`) or naive `YYYY-MM-DDTHH:MM:SS(.fff)`
/// to epoch milliseconds. Offsets (`+hh:mm`) are not supported (returns
/// `None`) — lock fields are written by `getUnavailableUntil`
/// (`accountFallback.js:65-67`) which emits `.toISOString()` `Z` form.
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

/// Lock expiry from a stored field value: ISO string, or numeric epoch ms
/// (number or numeric string, matching the dispatcher's `new Date(x)`
/// coercion in `isAccountUnavailable`, `accountFallback.js:58-60`).
fn lock_expiry_ms(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => iso_to_epoch_ms(s).or_else(|| s.trim().parse::<f64>().ok()),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Remaining lock seconds for `model` on one connection, mirroring
/// `isModelLockActive` (`accountFallback.js:102-104`): the
/// `modelLock_<model>` field wins, `modelLock___all` is the fallback,
/// falsy/absent = not locked, expiry must be in the future.
fn lock_remaining_seconds(conn: &Value, model: &str, now_ms: f64) -> Option<i64> {
    let specific_key = format!("{MODEL_LOCK_PREFIX}{model}");
    let expiry = conn
        .get(&specific_key)
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
        .or_else(|| {
            conn.get(MODEL_LOCK_ALL)
                .filter(|v| !v.is_null() && v.as_str() != Some(""))
        });
    let until = lock_expiry_ms(expiry?)?;
    if until > now_ms {
        Some(((until - now_ms) / 1000.0).ceil() as i64)
    } else {
        None
    }
}

/// Bare model id of a combo entry (`alias/model` -> `model`;
/// model ids containing further `/` keep them).
fn bare_model(model: &str) -> &str {
    model.split_once('/').map(|(_, rest)| rest).unwrap_or(model)
}

/// Pure quarantine computation: for each combo model with a provider
/// segment, the max remaining lock seconds across the provider's active
/// connections. Models with no active lock are omitted.
/// Legacy-only view; see [`compute_quarantined_with_table`].
#[cfg(test)]
fn compute_quarantined(combo_models: &[Value], connections: &[Value], now_ms: f64) -> Vec<Value> {
    compute_quarantined_with_table(combo_models, connections, &[], now_ms)
}

/// Quarantine merging `accountLocks` table rows with legacy
/// `modelLock_*` fields (round 5). Table locks are keyed by bare
/// model (chat marking) while legacy combo-health locks may carry
/// the full `alias/model` string, so both keys plus `__all` govern;
/// remaining seconds are the max over governing locks/connections.
fn compute_quarantined_with_table(
    combo_models: &[Value],
    connections: &[Value],
    table_locks: &[openproxy_db::account_locks::AccountLock],
    now_ms: f64,
) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for m in combo_models {
        let Some(model) = m.as_str() else { continue };
        if !seen.insert(model.to_string()) {
            continue;
        }
        let Some(token) = provider_token(model) else {
            continue;
        };
        let mut best: Option<i64> = None;
        for conn in connections {
            let Some(provider) = conn.get("provider").and_then(Value::as_str) else {
                continue;
            };
            if !connection_serves(provider, token) {
                continue;
            }
            // Legacy keys: full combo string, bare model, __all
            // (lock_remaining_seconds falls back to __all itself).
            for key in [model, bare_model(model)] {
                if let Some(rem) = lock_remaining_seconds(conn, key, now_ms) {
                    best = Some(best.map_or(rem, |b: i64| b.max(rem)));
                }
            }
            // Table rows for this connection governing the model.
            if let Some(conn_id) = conn.get("id").and_then(Value::as_str) {
                for row in table_locks.iter().filter(|l| {
                    l.connection_id == conn_id
                        && (l.model == model || l.model == bare_model(model) || l.model == "__all")
                        && (l.locked_until_ms as f64) > now_ms
                }) {
                    let rem = ((row.locked_until_ms as f64 - now_ms) / 1000.0).ceil() as i64;
                    best = Some(best.map_or(rem, |b: i64| b.max(rem)));
                }
            }
        }
        if let Some(remaining) = best {
            out.push(json!({"model": model, "remainingSeconds": remaining}));
        }
    }
    out
}

/// Active connections serving any of the combo's provider tokens
/// (the dispatcher's candidate pool view).
fn combo_connections(state: &AppState, models: &[Value]) -> Result<Vec<Value>, String> {
    let tokens: HashSet<String> = models
        .iter()
        .filter_map(|m| m.as_str())
        .filter_map(provider_token)
        .map(str::to_string)
        .collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let all = state.store.get_provider_connections(None, Some(true))?;
    Ok(all
        .into_iter()
        .filter(|c| {
            c.get("provider")
                .and_then(Value::as_str)
                .is_some_and(|p| tokens.iter().any(|t| connection_serves(p, t)))
        })
        .collect())
}

/// GET /api/combos/{id}/health → `{quarantined: [{model, remainingSeconds}]}`.
/// 404/500 messages mirror `combos/[id]/route.js:14-21` GET.
pub async fn combo_health_get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let combo = match state.store.get_combo_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Combo not found"),
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combo"),
    };
    let models = combo
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let connections = match combo_connections(&state, &models) {
        Ok(c) => c,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combo"),
    };
    let table_locks = match state.store.list_account_locks(None) {
        Ok(l) => l,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combo"),
    };
    let quarantined =
        compute_quarantined_with_table(&models, &connections, &table_locks, now_epoch_ms());
    Json(json!({"quarantined": quarantined})).into_response()
}

/// DELETE /api/combos/{id}/health: clear the combo members' model locks
/// (legacy fields + `accountLocks` table rows) on every active
/// connection serving the combo's providers
/// (counterpart of `buildClearModelLocksUpdate`,
/// `accountFallback.js:124-126`, scoped to this combo's models).
/// Responds `{"success": true}` like combo DELETE (`[id]/route.js:76`).
pub async fn combo_health_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let combo = match state.store.get_combo_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Combo not found"),
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combo"),
    };
    let models = combo
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let connections = match combo_connections(&state, &models) {
        Ok(c) => c,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combo"),
    };
    let model_names: Vec<String> = models
        .iter()
        .filter_map(|m| m.as_str().map(str::to_string))
        .collect();
    for conn in &connections {
        let Some(conn_id) = conn.get("id").and_then(Value::as_str) else {
            continue;
        };
        let mut patch = serde_json::Map::new();
        for model in &model_names {
            // Legacy fields may key by full combo string or bare
            // model; table rows key by bare model (round 5).
            for key_model in [model.as_str(), bare_model(model)] {
                let key = format!("{MODEL_LOCK_PREFIX}{key_model}");
                if conn.get(&key).is_some_and(|v| !v.is_null()) {
                    patch.insert(key, Value::Null);
                }
                if state
                    .store
                    .clear_account_lock(conn_id, Some(key_model))
                    .is_err()
                {
                    return err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to clear combo quarantine",
                    );
                }
            }
        }
        if conn.get(MODEL_LOCK_ALL).is_some_and(|v| !v.is_null()) {
            patch.insert(MODEL_LOCK_ALL.to_string(), Value::Null);
        }
        if state
            .store
            .clear_account_lock(conn_id, Some("__all"))
            .is_err()
        {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to clear combo quarantine",
            );
        }
        if !patch.is_empty()
            && state
                .store
                .update_provider_connection(conn_id, &Value::Object(patch))
                .is_err()
        {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to clear combo quarantine",
            );
        }
    }
    Json(json!({"success": true})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_source_accepts_only_cursor_and_claude() {
        assert_eq!(parse_source(Some("cursor")), Some("cursor"));
        assert_eq!(parse_source(Some("claude")), Some("claude"));
        assert_eq!(parse_source(Some("Cursor")), None);
        assert_eq!(parse_source(Some("")), None);
        assert_eq!(parse_source(None), None);
    }

    #[test]
    fn cursor_presets_come_from_cu_catalog() {
        let items = build_preset_items("cursor", &HashSet::new());
        assert!(!items.is_empty());
        for item in &items {
            let name = item["name"].as_str().unwrap();
            assert_eq!(item["models"], json!([format!("cu/{name}")]));
            assert_eq!(item["exists"], json!(false));
        }
        // Registry order preserved; first cu entry is `default`.
        assert_eq!(catalog_ids("cu")[0], "default");
    }

    #[test]
    fn claude_presets_merge_catalog_defaults_and_extras() {
        let mut existing = HashSet::new();
        existing.insert("sonnet".to_string());
        existing.insert("claude-sonnet-5".to_string());
        let items = build_preset_items("claude", &existing);
        let by_name: std::collections::HashMap<&str, &Value> = items
            .iter()
            .map(|i| (i["name"].as_str().unwrap(), i))
            .collect();
        // cc catalog entries.
        assert_eq!(
            by_name["claude-sonnet-5"]["models"],
            json!(["cc/claude-sonnet-5"])
        );
        assert_eq!(by_name["claude-sonnet-5"]["exists"], json!(true));
        // Tool defaults (alias → target), flagged against existing names.
        assert_eq!(by_name["sonnet"]["models"], json!(["cc/claude-sonnet-5"]));
        assert_eq!(by_name["sonnet"]["exists"], json!(true));
        assert_eq!(by_name["opus"]["models"], json!(["cc/claude-opus-5"]));
        assert_eq!(by_name["fable"]["models"], json!(["cc/claude-fable-5"]));
        assert_eq!(
            by_name["haiku"]["models"],
            json!(["cc/claude-haiku-4-5-20251001"])
        );
        // Extra Claude Code aliases.
        assert_eq!(by_name["default"]["models"], json!(["cc/claude-sonnet-5"]));
        assert_eq!(by_name["opusplan"]["models"], json!(["cc/claude-opus-5"]));
        // No duplicate names.
        assert_eq!(items.len(), by_name.len());
    }

    #[test]
    fn iso_parsing_known_values() {
        // 2026-12-09T00:00:00.000Z = day 20796 * 86_400_000 ms.
        assert_eq!(
            iso_to_epoch_ms("2026-12-09T00:00:00.000Z"),
            Some(1_796_774_400_000.0)
        );
        assert_eq!(iso_to_epoch_ms("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(iso_to_epoch_ms("1970-01-01T00:00:01.500Z"), Some(1_500.0));
        assert_eq!(iso_to_epoch_ms("2026-12-09"), None);
        assert_eq!(iso_to_epoch_ms("2026-12-09T00:00:00+01:00"), None);
        assert_eq!(iso_to_epoch_ms("garbage"), None);
    }

    #[test]
    fn lock_remaining_specific_fallback_and_expiry() {
        let now = 1_000_000.0_f64;
        let conn = json!({
            "provider": "claude",
            "modelLock_cc/claude-sonnet-5": "1970-01-01T00:20:00.000Z", // 1_200_000 ms
            "modelLock___all": "1970-01-01T00:30:00.000Z",              // 1_800_000 ms
        });
        // Specific lock wins (200s), even though __all is longer.
        assert_eq!(
            lock_remaining_seconds(&conn, "cc/claude-sonnet-5", now),
            Some(200)
        );
        // Unknown model falls back to __all (800s).
        assert_eq!(
            lock_remaining_seconds(&conn, "cc/claude-opus-5", now),
            Some(800)
        );
        // Expired locks and missing fields are not locked.
        let expired = json!({"modelLock_cc/x": "1970-01-01T00:00:01.000Z"});
        assert_eq!(lock_remaining_seconds(&expired, "cc/x", now), None);
        assert_eq!(lock_remaining_seconds(&json!({}), "cc/x", now), None);
        // Numeric epoch-ms values.
        let numeric = json!({"modelLock_cc/y": 1_060_500});
        assert_eq!(lock_remaining_seconds(&numeric, "cc/y", now), Some(61));
    }

    #[test]
    fn compute_quarantined_only_for_locked_provider_models() {
        let now = 1_000_000.0_f64;
        let conns = vec![json!({
            "provider": "claude",
            "modelLock_cc/claude-sonnet-5": "1970-01-01T00:20:00.000Z",
        })];
        let models = vec![
            json!("cc/claude-sonnet-5"),
            json!("cc/claude-opus-5"),
            json!("bare-model"),
            json!("cu/default"),
        ];
        let out = compute_quarantined(&models, &conns, now);
        assert_eq!(
            out,
            vec![json!({"model": "cc/claude-sonnet-5", "remainingSeconds": 200})]
        );
        assert_eq!(provider_token("cc/claude-sonnet-5"), Some("cc"));
        assert_eq!(provider_token("bare-model"), None);
        assert_eq!(provider_token("/x"), None);
    }
    #[tokio::test]
    async fn combo_health_reflects_table_lock_and_delete_clears_it() {
        use axum::extract::{Path as AxumPath, State as AxumState};
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        let conn = store
            .create_provider_connection(&json!({
                "provider": "claude", "authType": "apikey",
                "name": "Main", "apiKey": "test-key", "isActive": true,
            }))
            .unwrap();
        let conn_id = conn["id"].as_str().unwrap().to_string();
        // Table lock keyed by bare model, as chat marking writes it.
        openproxy_gateway::account_selection::mark_account_failure(
            &store,
            &conn_id,
            "claude",
            Some("claude-sonnet-5"),
            600_000,
            1,
            Some("rate limited"),
            crate::now_epoch_ms(),
        )
        .unwrap();
        let combo_id = openproxy_db::sqlite_store::new_uuid_v4();
        store
            .create_combo(
                &combo_id,
                "health-combo",
                None,
                &json!(["cc/claude-sonnet-5"]),
                &openproxy_db::sqlite_store::now_iso_ms(),
            )
            .unwrap();
        let state = AppState {
            store: std::sync::Arc::new(store),
            data_dir: None,
        };
        let resp = combo_health_get(AxumState(state.clone()), AxumPath(combo_id.clone())).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["quarantined"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(body["quarantined"][0]["model"], json!("cc/claude-sonnet-5"));
        let remaining = body["quarantined"][0]["remainingSeconds"].as_i64().unwrap();
        assert!((590..=600).contains(&remaining), "{remaining}");
        // DELETE clears the table row as well as legacy fields.
        let resp = combo_health_delete(AxumState(state.clone()), AxumPath(combo_id)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(state.store.account_locks_for(&conn_id).unwrap().is_empty());
    }
}
