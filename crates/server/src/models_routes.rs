//! `/api/models`, `/api/models/alias`, `/api/models/disabled` route
//! handlers — mirrors `js/9router/src/app/api/models/route.js`,
//! `models/alias/route.js`, and `models/disabled/route.js`.
//!
//! Capabilities: the JS route resolves
//! `getCapabilitiesForModel(provider, model)` and picks
//! `{vision, search, reasoning, contextWindow, maxOutput}`. The Rust
//! `resolve_capabilities` + `refine_capabilities` pair reproduces
//! stage 1+2 of that lookup, with the models.dev catalog refine
//! overlay installed from `DATA_DIR/model-catalog.json` when a
//! sync has written it (oracle `catalogOverride.js` +
//! `capabilities.js` refine: modalities additive, limits override),
//! then the five route fields are projected.
//!
//! This module also owns the `/v1/models` entry shaping + per-key
//! filtering used by `crate::v1_models_get` (oracle
//! `js/9router/src/app/api/v1/models/route.js` `buildModelsList` +
//! `js/9router/src/sse/services/keyAccess.js`
//! `filterModelsListForKey`): entries carry the full nested
//! `capabilities` object plus top-level `context_length` /
//! `max_completion_tokens` / `thinking_levels` (route.js:596-628),
//! combo entries carry aggregated capabilities + min-seat limits
//! (route.js:398-423, `open-sse/providers/capabilities.js:45-80`),
//! and a restricted API key (`access: {restricted, allow}` on the
//! key record) sees only the combos/models it may call.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use openproxy_http_api::{catalog, models as m};
use serde_json::{json, Map, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

/// Full `getCapabilitiesForModel(provider, model)` object (oracle
/// `open-sse/providers/capabilities.js:23-25`): the complete
/// capability record (`vision`, `pdf`, `audioInput`, `videoInput`,
/// `imageOutput`, `audioOutput`, `search`, `tools`, `reasoning`,
/// `thinkingFormat`, `thinkingCanDisable`, `thinkingRange`,
/// `thinkingEffortSupported`, `contextWindow`, `maxOutput`), with
/// `DEFAULT_CAPABILITIES` as the floor for unknown models. A `None`
/// provider is the JS `null` provider (bare model id).
/// Synced models.dev catalog (`model-catalog.json`), mtime-cached
/// like oracle `catalogOverride.js:31-50`: one stat per lookup,
/// reparse only after a sync rewrites the file. Missing/corrupt
/// file = empty catalog (refine extras simply never fire).
/// `(path, mtime_ms, len)` identifying the current overlay file
/// state; `-1/0` when missing. Memoized capability/thinking-level
/// results are keyed to this stamp and dropped when it changes.
type CatalogOverlayStamp = (std::path::PathBuf, i64, u64);

fn catalog_overlay_stamp() -> CatalogOverlayStamp {
    let file = openproxy_providers::catalog_sync::default_catalog_file();
    match std::fs::metadata(&file) {
        Ok(meta) => {
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(-1);
            (file, mtime_ms, meta.len())
        }
        Err(_) => (file, -1, 0),
    }
}

fn catalog_overlay() -> Arc<Value> {
    type OverlayCache = Option<(std::path::PathBuf, i64, u64, Arc<Value>)>;
    static CACHE: Mutex<OverlayCache> = Mutex::new(None);
    let (file, mtime_ms, len) = catalog_overlay_stamp();
    if mtime_ms < 0 {
        return Arc::new(json!({"models": {}, "providers": {}}));
    }
    if let Ok(mut guard) = CACHE.lock() {
        if let Some((cached_file, cached_mtime, cached_len, cached)) = guard.as_ref() {
            if *cached_file == file && *cached_mtime == mtime_ms && *cached_len == len {
                return Arc::clone(cached);
            }
        }
        let parsed: Value = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| json!({"models": {}, "providers": {}}));
        let catalog = Arc::new(json!({
            "models": parsed.get("models").cloned().unwrap_or_else(|| json!({})),
            "providers": parsed.get("providers").cloned().unwrap_or_else(|| json!({})),
        }));
        *guard = Some((file, mtime_ms, len, Arc::clone(&catalog)));
        return catalog;
    }
    Arc::new(json!({"models": {}, "providers": {}}))
}

/// `baseId` (catalogOverride.js:24-28): strip vendor prefix and
/// `:variant`, lowercase.
fn catalog_base_id(model: &str) -> String {
    let without_vendor = model.rsplit('/').next().unwrap_or(model);
    without_vendor
        .to_lowercase()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_string()
}

/// `(modalities, limits)` for refine, oracle
/// `getCatalogModalities` / `getCatalogLimits`
/// (catalogOverride.js:57-71): provider-scoped keys, `undefined`
/// when the catalog has no entry.
fn catalog_refine_inputs(provider: Option<&str>, model: &str) -> (Value, Value) {
    let Some(provider) = provider.filter(|p| !p.is_empty()) else {
        return (js_values::js::undefined(), js_values::js::undefined());
    };
    let catalog = catalog_overlay();
    let modalities = catalog
        .pointer(&format!("/models/{provider}:{}", catalog_base_id(model)))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let limits = catalog
        .get("providers")
        .and_then(|providers| providers.get(provider))
        .and_then(|by_provider| {
            by_provider
                .get(model)
                .or_else(|| by_provider.get(catalog_base_id(model)))
        })
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    (modalities, limits)
}

/// Memoized `full_capabilities`: resolution is a pure function of
/// `(provider, model)` plus the catalog-overlay file, so results
/// are cached per overlay stamp and the whole memo drops when the
/// stamp changes (a catalog sync). This is what makes rebuilds
/// that bypass the whole-list cache (live/compatible fetches)
/// cheap: ~1413 resolutions per build become map hits. The stamp
/// is taken before computing, so a sync racing the compute keys
/// the result under the old stamp and the next call recomputes.
pub(crate) fn full_capabilities(provider: Option<&str>, model: &str) -> Value {
    type Memo = Option<(
        CatalogOverlayStamp,
        HashMap<(Option<String>, String), Value>,
    )>;
    static MEMO: Mutex<Memo> = Mutex::new(None);
    let stamp = catalog_overlay_stamp();
    let key = (provider.map(str::to_string), model.to_string());
    if let Ok(guard) = MEMO.lock() {
        if let Some((memo_stamp, map)) = guard.as_ref() {
            if *memo_stamp == stamp {
                if let Some(hit) = map.get(&key) {
                    return hit.clone();
                }
            }
        }
    }
    let computed = full_capabilities_uncached(provider, model);
    if let Ok(mut guard) = MEMO.lock() {
        let entry = guard.get_or_insert_with(|| (stamp.clone(), HashMap::new()));
        if entry.0 != stamp {
            *entry = (stamp, HashMap::new());
        }
        // Bound growth from arbitrary live/custom model ids.
        if entry.1.len() >= 16384 {
            entry.1.clear();
        }
        entry.1.insert(key, computed.clone());
    }
    computed
}

fn full_capabilities_uncached(provider: Option<&str>, model: &str) -> Value {
    let provider_v = provider.map_or(Value::Null, |p| Value::String(p.to_string()));
    let model_v = Value::String(model.to_string());
    let (modalities, limits) = catalog_refine_inputs(provider, model);
    let resolved = openproxy_providers::registry_capabilities::resolve_capabilities(
        provider_v.clone(),
        model_v.clone(),
    );
    match resolved {
        Ok(v) => {
            if let Some(c) = v.get("$caps") {
                openproxy_providers::registry_capabilities::refine_capabilities(
                    c.clone(),
                    provider_v,
                    model_v,
                    modalities.clone(),
                    limits.clone(),
                )
                .unwrap_or_else(|_| c.clone())
            } else if let Some(r) = v.get("$refine") {
                let base = r.get("base").cloned().unwrap_or(Value::Null);
                openproxy_providers::registry_capabilities::refine_capabilities(
                    base, provider_v, model_v, modalities, limits,
                )
                .unwrap_or_else(|_| Value::Object(Map::new()))
            } else {
                Value::Object(Map::new())
            }
        }
        Err(_) => Value::Object(Map::new()),
    }
}

fn caps5(provider: &str, model: &str) -> Value {
    let caps = full_capabilities(Some(provider), model);
    json!({
        "vision": caps.get("vision").cloned().unwrap_or(Value::Null),
        "search": caps.get("search").cloned().unwrap_or(Value::Null),
        "reasoning": caps.get("reasoning").cloned().unwrap_or(Value::Null),
        "contextWindow": caps.get("contextWindow").cloned().unwrap_or(Value::Null),
        "maxOutput": caps.get("maxOutput").cloned().unwrap_or(Value::Null),
    })
}

// ---- /v1/models entry shaping (oracle v1/models/route.js) -------------------

fn finite_number(v: Option<&Value>) -> Option<Value> {
    v.filter(|v| v.as_f64().is_some_and(f64::is_finite))
        .cloned()
}

/// One non-combo `/v1/models` entry (route.js:586-628): the existing
/// `{id, object, created, owned_by}` fields plus `capabilities`,
/// `context_length`, `max_completion_tokens`, and `thinking_levels`
/// (omitted when the model has no reasoning levels). `caps_provider`
/// is the provider id capabilities are resolved against (the oracle
/// uses the connection's provider id, route.js:598/613/625);
/// `custom_kind` is the custom-model kind when known — service-kind
/// capabilities win over the pattern table (route.js:596-598), with
/// token limits filled from the table (route.js:609-618).
pub(crate) fn v1_model_entry(
    id: &str,
    owned_by: &str,
    caps_provider: &str,
    model: &str,
    custom_kind: Option<&str>,
    live_caps: Option<&Value>,
) -> Value {
    let fallback = full_capabilities(Some(caps_provider), model);
    let service_caps = custom_kind.and_then(|kind| {
        openproxy_providers::registry_capabilities::capabilities_from_service_kind(json!(kind))
            .ok()
            .filter(|v| !v.is_null())
    });
    // Oracle route.js:596-598: liveCaps || serviceCaps || table.
    // No Rust live model resolvers exist yet (kiro/qoder/github/
    // clinepass/cline/grok-cli/cursor/zed/commandcode/kimchi,
    // route.js:78-165 — seam in openproxy-providers), so callers
    // pass None today; the precedence + limit fill below is ready
    // for resolver output (e.g. zed {tools:true} partial caps).
    let caps = live_caps
        .cloned()
        .or(service_caps)
        .unwrap_or_else(|| fallback.clone());
    let mut entry = json!({
        "id": id,
        "object": "model",
        "created": 0,
        "owned_by": owned_by,
        "capabilities": caps,
    });
    let obj = entry.as_object_mut().expect("entry object");
    let context = finite_number(obj["capabilities"].get("contextWindow"))
        .or_else(|| finite_number(fallback.get("contextWindow")));
    if let Some(context) = context {
        obj.insert("context_length".into(), context);
    }
    let max_output = finite_number(obj["capabilities"].get("maxOutput"))
        .or_else(|| finite_number(fallback.get("maxOutput")));
    if let Some(max_output) = max_output {
        obj.insert("max_completion_tokens".into(), max_output);
    }
    // route.js:622-627: selectable reasoning levels, omitted when none.
    if let Some(levels) = thinking_levels(caps_provider, model, &fallback) {
        obj.insert("thinking_levels".into(), levels);
    }
    entry
}

/// Memoized `get_thinking_levels(provider, model, full_capabilities
/// (provider, model))`: pure in `(provider, model)` for a fixed
/// catalog overlay (the fallback caps are), so it shares the
/// overlay-stamp memo discipline of `full_capabilities`. `None`
/// covers both resolver errors and empty level lists (both omit
/// the field, as before).
fn thinking_levels(caps_provider: &str, model: &str, fallback: &Value) -> Option<Value> {
    type Memo = Option<(
        CatalogOverlayStamp,
        HashMap<(String, String), Option<Value>>,
    )>;
    static MEMO: Mutex<Memo> = Mutex::new(None);
    let stamp = catalog_overlay_stamp();
    let key = (caps_provider.to_string(), model.to_string());
    if let Ok(guard) = MEMO.lock() {
        if let Some((memo_stamp, map)) = guard.as_ref() {
            if *memo_stamp == stamp {
                if let Some(hit) = map.get(&key) {
                    return hit.clone();
                }
            }
        }
    }
    let computed = openproxy_core::thinking_levels::get_thinking_levels(
        &json!(caps_provider),
        &json!(model),
        fallback,
    )
    .ok()
    .filter(|levels| levels.as_array().is_some_and(|a| !a.is_empty()));
    if let Ok(mut guard) = MEMO.lock() {
        let entry = guard.get_or_insert_with(|| (stamp.clone(), HashMap::new()));
        if entry.0 != stamp {
            *entry = (stamp, HashMap::new());
        }
        if entry.1.len() >= 16384 {
            entry.1.clear();
        }
        entry.1.insert(key, computed.clone());
    }
    computed
}

/// `ALIAS_TO_PROVIDER_ID[alias] || alias` (route.js:52-64): combo
/// seats use UI aliases; capability data is keyed by provider id.
fn provider_id_for_alias(alias: &str) -> String {
    openproxy_core::constants::resolve_provider_id_value(json!(alias))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| alias.to_string())
}

/// `comboSeatCapabilities(seat)` (route.js:66-71).
fn combo_seat_capabilities(seat: &str) -> Option<Value> {
    let (alias, model) = seat.split_once('/')?;
    if alias.is_empty() {
        return None;
    }
    Some(full_capabilities(
        Some(&provider_id_for_alias(alias)),
        model,
    ))
}

fn combo_by_name<'a>(combos: &'a [Value], name: &str) -> Option<&'a Value> {
    combos
        .iter()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(name))
}

fn combo_models(combo: &Value) -> Vec<Value> {
    combo
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn caps_truthy(caps: &Value, key: &str) -> bool {
    match caps.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

/// `aggregateComboCapabilities` (`capabilities.js:45-80`): union of
/// the modality/search flags, `tools` only when every seat has it,
/// reasoning/thinking fields from the first seat, smallest
/// `contextWindow`, largest `maxOutput`. Nested combos recurse
/// (depth guard 6); empty input yields `None`.
fn aggregate_combo_capabilities(models: &[Value], combos: &[Value], depth: u32) -> Option<Value> {
    if models.is_empty() || depth > 6 {
        return None;
    }
    let all_caps: Vec<Value> = models
        .iter()
        .map(|seat_v| {
            let seat = seat_v.as_str().unwrap_or_default();
            if !seat.contains('/') {
                if let Some(nested) = combo_by_name(combos, seat) {
                    return aggregate_combo_capabilities(&combo_models(nested), combos, depth + 1)
                        .or_else(|| combo_seat_capabilities(seat))
                        .unwrap_or_else(|| full_capabilities(None, seat));
                }
            }
            // `{...local, ...override}` where override is the
            // alias-resolved seat capabilities (a full record), so
            // the override alone is the result when present.
            combo_seat_capabilities(seat).unwrap_or_else(|| full_capabilities(None, seat))
        })
        .collect();
    let first = &all_caps[0];
    let some = |key: &str| all_caps.iter().any(|c| caps_truthy(c, key));
    // Keep the winning seat's original JSON number (JS Math.min/max
    // over integers serializes as an integer, not `200000.0`).
    let extreme_of = |key: &str, want_min: bool| -> Option<Value> {
        all_caps
            .iter()
            .filter_map(|c| finite_number(c.get(key)))
            .reduce(|best, cand| {
                let (b, c) = (best.as_f64().unwrap_or(0.0), cand.as_f64().unwrap_or(0.0));
                if (want_min && c < b) || (!want_min && c > b) {
                    cand
                } else {
                    best
                }
            })
    };
    let mut out = Map::new();
    for key in [
        "vision",
        "pdf",
        "audioInput",
        "videoInput",
        "imageOutput",
        "audioOutput",
        "search",
    ] {
        out.insert(key.into(), Value::Bool(some(key)));
    }
    out.insert(
        "tools".into(),
        Value::Bool(all_caps.iter().all(|c| caps_truthy(c, "tools"))),
    );
    for key in [
        "reasoning",
        "thinkingFormat",
        "thinkingCanDisable",
        "thinkingRange",
    ] {
        if let Some(v) = first.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    out.insert(
        "contextWindow".into(),
        extreme_of("contextWindow", true).unwrap_or(Value::Null),
    );
    out.insert(
        "maxOutput".into(),
        extreme_of("maxOutput", false).unwrap_or(Value::Null),
    );
    Some(Value::Object(out))
}

/// `comboSeatLimits` (route.js:289-326): the window a combo can
/// promise is its smallest seat's — min `contextWindow` and min
/// `maxOutput` across seats, expanding nested combos with a cycle
/// guard. (The aggregated `capabilities.maxOutput` above is the max;
/// the top-level entry limit is the min, route.js:412-415.)
fn combo_seat_limits(
    combo: &Value,
    combos: &[Value],
    visiting: &mut HashSet<String>,
) -> (Option<Value>, Option<Value>) {
    let name = combo.get("name").and_then(Value::as_str);
    if let Some(name) = name {
        if !visiting.insert(name.to_string()) {
            return (None, None);
        }
    }
    let mut context: Option<Value> = None;
    let mut max_output: Option<Value> = None;
    let keep_min = |slot: &mut Option<Value>, cand: Option<Value>| {
        if let Some(cand) = cand {
            if slot.as_ref().is_none_or(|cur| cand.as_f64() < cur.as_f64()) {
                *slot = Some(cand);
            }
        }
    };
    for seat_v in combo_models(combo) {
        let Some(seat) = seat_v.as_str() else {
            continue;
        };
        if !seat.contains('/') {
            if let Some(nested) = combo_by_name(combos, seat) {
                let (c, m) = combo_seat_limits(nested, combos, visiting);
                keep_min(&mut context, c);
                keep_min(&mut max_output, m);
                continue;
            }
        }
        let caps = combo_seat_capabilities(seat).unwrap_or_else(|| full_capabilities(None, seat));
        keep_min(&mut context, finite_number(caps.get("contextWindow")));
        keep_min(&mut max_output, finite_number(caps.get("maxOutput")));
    }
    if let Some(name) = name {
        visiting.remove(name);
    }
    (context, max_output)
}

/// One combo `/v1/models` entry (route.js:398-423): aggregated
/// `capabilities` plus min-seat `context_length` /
/// `max_completion_tokens`, each omitted when not finite.
pub(crate) fn v1_combo_entry(combo: &Value, combos: &[Value]) -> Value {
    let name = combo
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut entry = json!({
        "id": name,
        "object": "model",
        "created": 0,
        "owned_by": "combo",
    });
    let obj = entry.as_object_mut().expect("entry object");
    if let Some(caps) = aggregate_combo_capabilities(&combo_models(combo), combos, 0) {
        obj.insert("capabilities".into(), caps);
    }
    let (context, max_output) = combo_seat_limits(combo, combos, &mut HashSet::new());
    if let Some(context) = context {
        obj.insert("context_length".into(), context);
    }
    if let Some(max_output) = max_output {
        obj.insert("max_completion_tokens".into(), max_output);
    }
    entry
}

// ---- per-key filtering (oracle sse/services/keyAccess.js) -------------------

/// `getKeyAccessContext(request)` (keyAccess.js:54-67): the allow
/// list when the request carries a known restricted key, else
/// `None` (unrestricted — no key, unknown key, or an unrestricted
/// key; authentication itself is the guard's job). The client key
/// is read from Bearer / `x-api-key` / `x-goog-api-key` / `?key=`,
/// in that order (keyAccess.js:38-49).
pub(crate) fn restricted_key_allow(
    store: &openproxy_db::sqlite_store::SqliteStore,
    headers: &HeaderMap,
    query_key: Option<&str>,
) -> Option<Vec<String>> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let api_key = openproxy_core::lib_auth::extract_api_key(
        header("authorization"),
        header("x-api-key"),
        header("x-goog-api-key"),
        query_key,
    )?;
    let keys = store.get_api_keys().ok()?;
    let record = keys
        .iter()
        .find(|k| k.get("key").and_then(Value::as_str) == Some(api_key.as_str()))?;
    let access = record.get("access")?;
    if access.get("restricted") != Some(&Value::Bool(true)) {
        return None;
    }
    Some(
        access
            .get("allow")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// Resolved `providerId/model` identity for a model string, mirroring
/// `getModelInfo` (`sse/services/model.js:38-79`): slash form
/// resolves the provider alias (provider-node prefixes win unless
/// the prefix is a reserved built-in id/alias); a bare name that is
/// a combo resolves to `None` (routes as a combo, not a model);
/// other bare names resolve through the model-alias map (plus the
/// `grok-build` builtin), then provider inference from the name.
/// `fallbackToClaudeOAuth` precondition (sse/services/model.js:
/// 100-112): no active anthropic connection but an active Claude
/// OAuth (`claude`) connection, so a bare `claude-*` id that
/// infers `anthropic` actually routes to `claude`.
pub(crate) fn claude_oauth_fallback(store: &openproxy_db::sqlite_store::SqliteStore) -> bool {
    let has_active = |provider: &str| {
        store
            .get_connections_by_provider(provider)
            .unwrap_or_default()
            .iter()
            .any(|c| c.get("isActive").and_then(Value::as_bool).unwrap_or(true))
    };
    !has_active("anthropic") && has_active("claude")
}

fn resolved_model_identity(
    model_str: &str,
    aliases: &Value,
    nodes: &[Value],
    combo_names_lower: &HashSet<String>,
    claude_fallback: bool,
) -> Option<String> {
    let parsed = openproxy_core::models_util::parse_model(&json!(model_str)).ok()?;
    if !parsed.is_alias {
        let prefix = parsed.provider_alias.as_str().unwrap_or_default();
        let model = parsed.model.as_str().unwrap_or_default();
        let reserved = openproxy_core::constants::get_provider_by_alias_value(json!(prefix))
            .is_ok_and(|v| !v.is_null());
        if !reserved {
            for node_type in [
                "openai-compatible",
                "anthropic-compatible",
                "custom-embedding",
            ] {
                let node = nodes.iter().find(|n| {
                    n.get("type").and_then(Value::as_str) == Some(node_type)
                        && n.get("prefix").and_then(Value::as_str) == Some(prefix)
                });
                if let Some(node_id) = node.and_then(|n| n.get("id")).and_then(Value::as_str) {
                    return Some(format!("{node_id}/{model}").to_lowercase());
                }
            }
        }
        let provider = parsed.provider.as_str().unwrap_or_default();
        return Some(format!("{provider}/{model}").to_lowercase());
    }
    if combo_names_lower.contains(&model_str.to_lowercase()) {
        return None;
    }
    let builtin = json!({"grok-build": "gcli/grok-build"});
    // Bare-name path only: fallbackToClaudeOAuth wraps
    // getModelInfoCore (model.js:78), never the explicit
    // provider/model branch above.
    let apply_fallback = |provider: &str| -> String {
        if claude_fallback && provider == "anthropic" {
            "claude".to_string()
        } else {
            provider.to_string()
        }
    };
    for map in [aliases, &builtin] {
        if let Ok(Some(resolved)) =
            openproxy_core::models_util::resolve_model_alias_from_map(&json!(model_str), map)
        {
            if let (Some(provider), Some(model)) =
                (resolved.provider.as_str(), resolved.model.as_str())
            {
                return Some(format!("{}/{model}", apply_fallback(provider)).to_lowercase());
            }
        }
    }
    let provider = openproxy_core::models_util::infer_provider_from_model_name(&json!(model_str))
        .unwrap_or_else(|_| "openai".to_string());
    Some(format!("{}/{model_str}", apply_fallback(&provider)).to_lowercase())
}

/// `filterModelsListForKey(ctx, list)` (keyAccess.js:165-184): a
/// restricted key sees only listed combos (by name,
/// case-insensitive) and models whose resolved identity matches a
/// listed entry's resolved identity. An allowed combo does not
/// grant its members by name. Provider-as-model entries
/// (`kind: webSearch|webFetch`) are kept when the resolved provider
/// id is listed bare.
pub(crate) fn filter_v1_models_for_allow(
    data: &[Value],
    allow: &[String],
    combos: &[Value],
    aliases: &Value,
    nodes: &[Value],
    claude_fallback: bool,
) -> Vec<Value> {
    let combo_names_lower: HashSet<String> = combos
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_lowercase)
        .collect();
    // getAllowSets (keyAccess.js:71-88).
    let mut allowed_combos: HashSet<String> = HashSet::new();
    let mut allowed_models: HashSet<String> = HashSet::new();
    let mut allowed_providers: HashSet<String> = HashSet::new();
    for entry in allow {
        let key = entry.to_lowercase();
        if combo_names_lower.contains(&key) {
            allowed_combos.insert(key);
            continue;
        }
        if let Some(identity) =
            resolved_model_identity(entry, aliases, nodes, &combo_names_lower, claude_fallback)
        {
            allowed_models.insert(identity);
        }
        if !entry.contains('/') {
            allowed_providers.insert(provider_id_for_alias(entry).to_lowercase());
        }
    }
    data.iter()
        .filter(|entry| {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                return false;
            };
            if entry.get("owned_by").and_then(Value::as_str) == Some("combo") {
                return allowed_combos.contains(&id.to_lowercase());
            }
            let Some(identity) =
                resolved_model_identity(id, aliases, nodes, &combo_names_lower, claude_fallback)
            else {
                return false;
            };
            if matches!(
                entry.get("kind").and_then(Value::as_str),
                Some("webSearch" | "webFetch")
            ) {
                let provider = identity.split('/').next().unwrap_or_default();
                return allowed_providers.contains(provider);
            }
            allowed_models.contains(&identity)
        })
        .cloned()
        .collect()
}

pub async fn models_get(State(state): State<AppState>) -> Response {
    let aliases = match state.store.get_model_aliases() {
        Ok(a) => a,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch models"),
    };
    let aliases_obj = aliases.as_object().cloned().unwrap_or_default();
    let disabled = match state.store.get_disabled_models() {
        Ok(d) => d,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch models"),
    };
    let custom = match state.store.get_custom_models() {
        Ok(c) => c,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch models"),
    };

    let provider_alias = |provider: &str| -> String {
        openproxy_core::constants::get_provider_alias_value(Value::String(provider.to_string()))
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| provider.to_string())
    };

    let builtins = catalog::ai_models();
    let mut models: Vec<Value> = Vec::new();
    for row in &builtins {
        let provider = row
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let model = row.get("model").and_then(Value::as_str).unwrap_or_default();
        let alias = provider_alias(provider);
        let disabled_list = disabled
            .get(&alias)
            .filter(|v| v.is_array())
            .or_else(|| disabled.get(provider).filter(|v| v.is_array()));
        let is_disabled = disabled_list.is_some_and(|list| {
            list.as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some(model))
        });
        if is_disabled {
            continue;
        }
        let full = m::full_model(provider, model);
        let routed = m::routed_model(&alias, model);
        let alias_value = aliases_obj
            .get(&full)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| model.to_string());
        let mut out = row.as_object().cloned().unwrap_or_default();
        out.insert("fullModel".into(), Value::String(full));
        out.insert("routedModel".into(), Value::String(routed));
        out.insert("alias".into(), Value::String(alias_value));
        out.insert("caps".into(), caps5(provider, model));
        models.push(Value::Object(out));
    }

    let (seen_full, seen_routed) = m::seen_sets(&models);
    let alias_to_id: Map<String, Value> = Map::new();
    for row in m::filter_custom(&custom, &seen_full, &seen_routed) {
        let provider_id = openproxy_core::constants::resolve_provider_id_value(
            row.get("providerAlias").cloned().unwrap_or(Value::Null),
        )
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
        let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
        let caps = caps5(&provider_id, id);
        let (_, shaped) = m::shape_custom(&row, &alias_to_id, &caps, &aliases_obj);
        models.push(shaped);
    }
    Json(json!({"models": models})).into_response()
}

pub async fn models_put(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    if let Some(e) = m::put_validation_error(&body) {
        return (StatusCode::BAD_REQUEST, Json(e)).into_response();
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let alias = body
        .get("alias")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let aliases = match state.store.get_model_aliases() {
        Ok(a) => a,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update alias"),
    };
    let aliases_obj = aliases.as_object().cloned().unwrap_or_default();
    if m::alias_conflict(&aliases_obj, &model, &alias) {
        return err(StatusCode::BAD_REQUEST, "Alias already in use");
    }
    // NOTE divergence: JS `setModelAlias(model, alias)` keys the kv row
    // by model with value alias (`getModelAliases()[fullModel] || id`
    // reads that direction); the store helper names its args
    // (alias, model) — pass (model, alias) to match the JS repo.
    if state.store.set_model_alias(&model, &alias).is_err() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update alias");
    }
    Json(m::shape_set_alias_response(&body)).into_response()
}

pub async fn alias_get(State(state): State<AppState>) -> Response {
    match state.store.get_model_aliases() {
        Ok(a) => Json(json!({"aliases": a})).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch aliases"),
    }
}

pub async fn alias_put(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    if let Some(e) = m::validate_set_alias(&body) {
        return (StatusCode::BAD_REQUEST, Json(e)).into_response();
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let alias = body
        .get("alias")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // JS /alias PUT: `setModelAlias(alias, model)` — reversed vs /api/models.
    if state.store.set_model_alias(alias, model).is_err() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update alias");
    }
    Json(m::shape_set_alias_response(&body)).into_response()
}

#[derive(serde::Deserialize, Default)]
pub struct AliasQuery {
    pub alias: Option<String>,
}

pub async fn alias_delete(State(state): State<AppState>, Query(q): Query<AliasQuery>) -> Response {
    let alias = q.alias.clone().unwrap_or_default();
    if alias.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Alias required");
    }
    if state.store.delete_model_alias(&alias).is_err() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to delete alias");
    }
    Json(json!({"success": true})).into_response()
}

#[derive(serde::Deserialize, Default)]
pub struct DisabledQuery {
    #[serde(rename = "providerAlias")]
    pub provider_alias: Option<String>,
    pub id: Option<String>,
}

pub async fn disabled_get(
    State(state): State<AppState>,
    Query(q): Query<DisabledQuery>,
) -> Response {
    let all = match state.store.get_disabled_models() {
        Ok(d) => d,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch disabled models",
            )
        }
    };
    Json(m::shape_get_disabled(&all, q.provider_alias.as_deref())).into_response()
}

pub async fn disabled_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    if let Some(e) = m::validate_disable(&body) {
        return (StatusCode::BAD_REQUEST, Json(e)).into_response();
    }
    let provider_alias = body
        .get("providerAlias")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let ids: Vec<Value> = body
        .get("ids")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if state.store.disable_models(provider_alias, &ids).is_err() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to disable models",
        );
    }
    Json(json!({"success": true})).into_response()
}

pub async fn disabled_delete(
    State(state): State<AppState>,
    Query(q): Query<DisabledQuery>,
) -> Response {
    let provider_alias = q.provider_alias.clone().unwrap_or_default();
    if provider_alias.is_empty() {
        return err(StatusCode::BAD_REQUEST, "providerAlias required");
    }
    let shaped = m::shape_enable_ids(q.id.as_deref());
    let first = shaped.as_array().and_then(|a| a.first()).cloned();
    if state
        .store
        .enable_models(&provider_alias, first.as_ref())
        .is_err()
    {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to enable models");
    }
    Json(json!({"success": true})).into_response()
}

#[cfg(test)]
mod v1_models_tests {
    use super::*;

    fn ids(data: &[Value]) -> Vec<&str> {
        data.iter().filter_map(|e| e["id"].as_str()).collect()
    }

    #[test]
    fn known_model_capabilities_and_limits() {
        // MODEL_CAPABILITIES exact entry (capabilities-data.json).
        let entry = v1_model_entry(
            "cc/claude-fable-5-2",
            "cc",
            "claude",
            "claude-fable-5-2",
            None,
            None,
        );
        assert_eq!(entry["object"], json!("model"));
        assert_eq!(entry["created"], json!(0));
        assert_eq!(entry["owned_by"], json!("cc"));
        let caps = &entry["capabilities"];
        assert_eq!(caps["vision"], json!(true));
        assert_eq!(caps["pdf"], json!(true));
        assert_eq!(caps["reasoning"], json!(true));
        assert_eq!(caps["search"], json!(true));
        assert_eq!(caps["tools"], json!(true));
        assert_eq!(caps["contextWindow"], json!(1_000_000));
        assert_eq!(caps["maxOutput"], json!(128_000));
        assert_eq!(entry["context_length"], json!(1_000_000));
        assert_eq!(entry["max_completion_tokens"], json!(128_000));
        // Reasoning model: thinking levels are published.
        assert!(
            entry["thinking_levels"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
            "thinking_levels: {entry}"
        );
    }

    #[test]
    fn unknown_model_capabilities_are_default_floor() {
        let entry = v1_model_entry(
            "mx/totally-unknown-model-zzz",
            "mx",
            "mx",
            "totally-unknown-model-zzz",
            None,
            None,
        );
        let caps = &entry["capabilities"];
        assert_eq!(caps["vision"], json!(false));
        assert_eq!(caps["search"], json!(false));
        assert_eq!(caps["reasoning"], json!(false));
        assert_eq!(caps["tools"], json!(true));
        assert_eq!(caps["contextWindow"], json!(200_000));
        assert_eq!(caps["maxOutput"], json!(64_000));
        assert_eq!(entry["context_length"], json!(200_000));
        assert_eq!(entry["max_completion_tokens"], json!(64_000));
        assert!(entry.get("thinking_levels").is_none());
    }

    #[test]
    fn custom_image_to_text_service_caps_with_limit_fallback() {
        // capabilitiesFromServiceKind("imageToText") = {vision: true}
        // (partial); limits fall back to the pattern table.
        let entry = v1_model_entry(
            "mx/vision-custom",
            "mx",
            "mx",
            "vision-custom",
            Some("imageToText"),
            None,
        );
        assert_eq!(entry["capabilities"], json!({"vision": true}));
        assert_eq!(entry["context_length"], json!(200_000));
        assert_eq!(entry["max_completion_tokens"], json!(64_000));
    }

    #[test]
    fn combo_entry_aggregates_caps_and_min_limits() {
        let combos = vec![
            json!({"name": "inner", "models": ["cc/claude-fable-5-2"]}),
            json!({"name": "outer", "models": ["inner", "mx/totally-unknown-model-zzz"]}),
        ];
        let entry = v1_combo_entry(&combos[1], &combos);
        assert_eq!(entry["id"], json!("outer"));
        assert_eq!(entry["owned_by"], json!("combo"));
        let caps = &entry["capabilities"];
        // Union flags from the nested seat; tools only if every seat.
        assert_eq!(caps["vision"], json!(true));
        assert_eq!(caps["pdf"], json!(true));
        assert_eq!(caps["tools"], json!(true));
        // Aggregated caps: min context, max output.
        assert_eq!(caps["contextWindow"], json!(200_000));
        assert_eq!(caps["maxOutput"], json!(128_000));
        // Top-level limits: min across seats for both.
        assert_eq!(entry["context_length"], json!(200_000));
        assert_eq!(entry["max_completion_tokens"], json!(64_000));
    }

    #[test]
    fn empty_combo_has_no_capabilities() {
        let combos = vec![json!({"name": "empty", "models": []})];
        let entry = v1_combo_entry(&combos[0], &combos);
        assert!(entry.get("capabilities").is_none());
        assert!(entry.get("context_length").is_none());
        assert!(entry.get("max_completion_tokens").is_none());
    }

    #[test]
    fn filter_restricted_key_combo_custom_and_alias_spellings() {
        let combos = vec![json!({
            "name": "MyCombo",
            "models": ["openai/gpt-4o", "anthropic/claude-sonnet-4-20250514"],
        })];
        let aliases = json!({"fast": "openai/gpt-4o"});
        let data = vec![
            v1_combo_entry(&combos[0], &combos),
            v1_model_entry("openai/gpt-4o", "openai", "openai", "gpt-4o", None, None),
            v1_model_entry(
                "anthropic/claude-sonnet-4-20250514",
                "anthropic",
                "anthropic",
                "claude-sonnet-4-20250514",
                None,
                None,
            ),
            v1_model_entry("mx/my-model", "mx", "mx", "my-model", Some("llm"), None),
            v1_model_entry("cx/gpt-5.5", "cx", "codex", "gpt-5.5", None, None),
        ];
        // Combo by name (case-insensitive) + custom model + model
        // alias spelling + provider-id spelling of an alias entry.
        // The combo's anthropic member is NOT granted by the combo.
        let allow = vec![
            "mycombo".to_string(),
            "MX/My-Model".to_string(),
            "fast".to_string(),
            "codex/gpt-5.5".to_string(),
        ];
        let filtered = filter_v1_models_for_allow(&data, &allow, &combos, &aliases, &[], false);
        assert_eq!(
            ids(&filtered),
            vec!["MyCombo", "openai/gpt-4o", "mx/my-model", "cx/gpt-5.5"]
        );
    }

    #[test]
    fn filter_empty_allow_sees_nothing() {
        let data = vec![v1_model_entry(
            "openai/gpt-4o",
            "openai",
            "openai",
            "gpt-4o",
            None,
            None,
        )];
        let filtered = filter_v1_models_for_allow(&data, &[], &[], &json!({}), &[], false);
        assert!(filtered.is_empty());
    }
    #[test]
    fn live_caps_win_over_service_and_table_with_limit_fill() {
        // Oracle route.js:596-618: liveCaps (zed-style partial
        // {tools:true}) wins; limits fill from the table.
        let live = json!({"tools": true});
        let entry = v1_model_entry(
            "zed/some-model",
            "zed",
            "zed",
            "some-model",
            Some("imageToText"),
            Some(&live),
        );
        assert_eq!(entry["capabilities"], json!({"tools": true}));
        assert_eq!(entry["context_length"], json!(200_000));
        assert_eq!(entry["max_completion_tokens"], json!(64_000));
    }

    #[test]
    fn filter_claude_oauth_fallback_identity() {
        // Bare claude-* allow entry resolves to claude/... only
        // when the fallback precondition holds (model.js:100-112).
        let data = vec![v1_model_entry(
            "cc/claude-sonnet-4-20250514",
            "cc",
            "claude",
            "claude-sonnet-4-20250514",
            None,
            None,
        )];
        let allow = vec!["claude-sonnet-4-20250514".to_string()];
        let filtered = filter_v1_models_for_allow(&data, &allow, &[], &json!({}), &[], true);
        assert_eq!(ids(&filtered), vec!["cc/claude-sonnet-4-20250514"]);
        let filtered = filter_v1_models_for_allow(&data, &allow, &[], &json!({}), &[], false);
        assert!(filtered.is_empty());
    }
}
