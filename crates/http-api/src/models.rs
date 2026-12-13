// ===== `rust/api-models` (micro-crate `api-models`) =====
//! Pure helper ported from `src/app/api/models/route.js` (the custom
//! models filter + fullModel/routedModel shaping); the DB reads
//! (`getModelAliases`/`getCustomModels`/`getDisabledModels`) and the
//! capability table lookup need data from the caller —
//! `provider_alias`/`alias_to_id` are passed in as data.

use serde_json::{Map, Value, json};

/// `fullModel = ${provider}/${model}` for built-in rows (`route.js:21`).
pub fn full_model(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// `routedModel = ${providerAlias}/${model}` (`route.js:23`), where
/// `providerAlias = getProviderAlias(provider) || provider`
/// (`route.js:22`).
pub fn routed_model(provider_alias: &str, model: &str) -> String {
    format!("{provider_alias}/{model}")
}

/// The custom-models filter (`route.js:51-55`): keeps a row only when
/// it has a truthy `id`, its kind — `(m.kind || m.type || "llm")` —
/// is `"llm"`, and `` `${providerAlias}/${id}` `` is shadowed by
/// neither `seenRouted` nor `seenFull`.
fn truthy_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

pub fn filter_custom(custom: &[Value], seen_full: &[String], seen_routed: &[String]) -> Vec<Value> {
    custom
        .iter()
        .filter(|m| {
            let id = truthy_str(m.get("id"));
            let id = match id {
                Some(id) => id,
                None => return false,
            };
            let kind = truthy_str(m.get("kind"))
                .or_else(|| truthy_str(m.get("type")))
                .unwrap_or("llm");
            if kind != "llm" {
                return false;
            }
            let key = format!(
                "{}/{}",
                m.get("providerAlias")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                id
            );
            if seen_routed.iter().any(|s| s == &key) {
                return false;
            }
            !seen_full.iter().any(|s| s == &key)
        })
        .cloned()
        .collect()
}

/// Shapes one surviving custom row (`route.js:56-76`) minus the
/// capability lookup: `providerId = ALIAS_TO_ID[providerAlias] ||
/// providerAlias` (`route.js:58`) resolves the id used for that
/// lookup; `caps` starts from the lookup result passed in and is
/// overridden by the stored `m.caps` (`route.js:67-74`). `name` falls
/// back to the id (`route.js:63`); `alias` (from `modelAliases`,
/// `route.js:66`) resolves through the `aliases` map param.
pub fn shape_custom(
    m: &Value,
    alias_to_id: &Map<String, Value>,
    caps: &Value,
    aliases: &Map<String, Value>,
) -> (String, Value) {
    let pa = m
        .get("providerAlias")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
    let full = format!("{pa}/{id}");
    let provider_id = alias_to_id
        .get(pa)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(pa)
        .to_string();
    let name = m
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let alias = aliases
        .get(&full)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string();
    let mut merged: Map<String, Value> = caps.as_object().cloned().unwrap_or_default();
    if let Some(stored) = m.get("caps").and_then(Value::as_object) {
        for (k, v) in stored {
            merged.insert(k.clone(), v.clone());
        }
    }
    let shaped = json!({
        "provider": pa,
        "model": id,
        "name": name,
        "fullModel": full,
        "routedModel": full,
        "alias": alias,
        "caps": merged,
    });
    (provider_id, shaped)
}

/// `seenFull`/`seenRouted` builders (`route.js:49-50`).
pub fn seen_sets(models: &[Value]) -> (Vec<String>, Vec<String>) {
    let full: Vec<String> = models
        .iter()
        .filter_map(|m| {
            m.get("fullModel")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let routed: Vec<String> = models
        .iter()
        .filter_map(|m| {
            m.get("routedModel")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    (full, routed)
}

/// PUT body validation core (`route.js:91-93`): both `model` and
/// `alias` must be truthy. Returns `Some(body)` for the 400 response
/// `{ error: "Model and alias required" }`, else `None`.
pub fn put_validation_error(body: &Value) -> Option<Value> {
    let truthy = |k: &str| match body.get(k) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    };
    if !truthy("model") || !truthy("alias") {
        Some(json!({ "error": "Model and alias required" }))
    } else {
        None
    }
}

/// PUT duplicate-alias check (`route.js:98-104`): returns `Some(true)`
/// for the 400 `{ error: "Alias already in use" }` when another key
/// already maps to `alias`.
pub fn alias_conflict(model_aliases: &Map<String, Value>, model: &str, alias: &str) -> bool {
    model_aliases
        .iter()
        .any(|(key, val)| val.as_str() == Some(alias) && key != model)
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements GET /api/models against the SQLite store"
)]
pub async fn get(stdout: &mut String) -> Result<Value, String> {
    let _ = stdout;
    Err("server-wired: crates/server implements GET /api/models".into())
}

/// PUT handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements PUT /api/models against the SQLite store"
)]
pub async fn put(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = (&request, stdout);
    Err("server-wired: crates/server implements PUT /api/models".into())
}

// ===== `rust/api-models-alias` (micro-crate `api-models-alias`) =====
// Pure core of `src/app/api/models/alias/route.js`: PUT/DELETE
// required-field validation (`route.js:23,42`) and PUT response
// shaping (`route.js:29`). Handlers need DB.

/// JS truthiness (`!model || !alias`): falsy = null/absent,
/// `false`, `0`, `""`.
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// PUT validation (`route.js:23-25`): both `model` and `alias`
/// must be truthy.
pub fn validate_set_alias(body: &Value) -> Option<Value> {
    if !js_truthy(body.get("model")) || !js_truthy(body.get("alias")) {
        return Some(json!({"error": "Model and alias required"}));
    }
    None
}

/// PUT success response (`route.js:29`): `{ success: true, model, alias }`.
pub fn shape_set_alias_response(body: &Value) -> Value {
    json!({
        "success": true,
        "model": body.get("model").cloned().unwrap_or(Value::Null),
        "alias": body.get("alias").cloned().unwrap_or(Value::Null),
    })
}

/// DELETE validation (`route.js:40-44`): the `alias` query param
/// (`searchParams.get` returns string|null) must be truthy.
pub fn validate_delete_alias(alias: Option<&Value>) -> Option<Value> {
    if !js_truthy(alias) {
        return Some(json!({"error": "Alias required"}));
    }
    None
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements GET /api/models/alias against the SQLite store"
)]
pub async fn get_alias() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/models/alias".into())
}

/// PUT handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements PUT /api/models/alias against the SQLite store"
)]
pub async fn put_alias(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements PUT /api/models/alias".into())
}

/// DELETE handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements DELETE /api/models/alias against the SQLite store"
)]
pub async fn delete(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements DELETE /api/models/alias".into())
}

// ===== `rust/api-models-disabled` (micro-crate `api-models-disabled`) =====
// Pure core of `src/app/api/models/disabled/route.js`: GET
// `providerAlias` filtering over the passed-in map (`route.js:12`),
// POST validation (`route.js:24`), DELETE validation + id-list
// shaping (`route.js:41-44`). Persistence needs DB.

/// GET response shaping (`route.js:12-13`): with a truthy
/// `providerAlias` param, `{ ids: all[providerAlias] || [] }`;
/// otherwise `{ disabled: all }`.
pub fn shape_get_disabled(all: &Value, provider_alias: Option<&str>) -> Value {
    if provider_alias.is_some_and(|p| !p.is_empty()) {
        let ids = all
            .get(provider_alias.unwrap())
            .filter(|v| js_truthy(Some(v)))
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        return json!({"ids": ids});
    }
    json!({"disabled": all})
}

/// POST validation (`route.js:24-26`): `providerAlias` truthy and
/// `ids` an array (`Array.isArray`).
pub fn validate_disable(body: &Value) -> Option<Value> {
    let ids_is_array = matches!(body.get("ids"), Some(Value::Array(_)));
    if !js_truthy(body.get("providerAlias")) || !ids_is_array {
        return Some(json!({"error": "providerAlias and ids[] required"}));
    }
    None
}

/// DELETE validation (`route.js:41-43`): `providerAlias` required.
pub fn validate_enable(provider_alias: Option<&Value>) -> Option<Value> {
    if !js_truthy(provider_alias) {
        return Some(json!({"error": "providerAlias required"}));
    }
    None
}

/// DELETE argument shaping (`route.js:44`): `enableModels(pa, id ? [id] : [])`
/// — a truthy `id` param becomes a one-element list, else empty.
pub fn shape_enable_ids(id: Option<&str>) -> Value {
    match id {
        Some(s) if !s.is_empty() => json!([s]),
        _ => json!([]),
    }
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements GET /api/models/disabled against the SQLite store"
)]
pub async fn get_disabled(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements GET /api/models/disabled".into())
}

/// POST handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements POST /api/models/disabled against the SQLite store"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements POST /api/models/disabled".into())
}

/// DELETE handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/models_routes.rs implements DELETE /api/models/disabled against the SQLite store"
)]
pub async fn delete_disabled(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements DELETE /api/models/disabled".into())
}
