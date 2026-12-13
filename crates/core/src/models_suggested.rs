#![forbid(unsafe_code)]

//! Pure filter/request shaping ported from
//! `src/app/api/providers/suggested-models/route.js` (query guard +
//! payload normalization) and `filters.js` (the `FILTERS` lambdas
//! except `nous-free`, which delegates to the already-ported
//! `normalizeNousFreeModels` in `open-sse/services/nous.js`); the
//! upstream `fetch(url)` stays JS.

use serde_json::{Map, Value, json};

/// `FILTERS` keys (`filters.js:9-59`).
pub const FILTER_TYPES: &[&str] = &[
    "openrouter-free",
    "opencode-free",
    "opencode-go",
    "mimo-free",
    "minimax-code",
    "airforce-free",
    "nous-free",
];

fn name_or_id(m: &Value) -> Value {
    match m.get("name") {
        // `m.name || m.id`: falsy name (null/false/0/""/NaN) falls back
        Some(v) if js_name_truthy(v) => v.clone(),
        _ => m.get("id").cloned().unwrap_or(Value::Null),
    }
}

fn js_name_truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Query guard (`route.js:11-18`): missing url/type, unknown filter.
pub fn validate_suggested_query(url: Option<&str>, filter_type: Option<&str>) -> Result<(), Value> {
    if url.is_none_or(|s| s.is_empty()) || filter_type.is_none_or(|s| s.is_empty()) {
        return Err(json!({"error": "Missing url or type", "status": 400}));
    }
    if !FILTER_TYPES.contains(&filter_type.unwrap()) {
        return Err(json!({"error": "Unknown filter type", "status": 400}));
    }
    Ok(())
}

/// Payload normalization (`route.js:26-29`):
/// `json.data ?? json.models ?? json`, object → `[raw]`, else `[]`.
pub fn normalize_catalog_payload(json: &Value) -> Vec<Value> {
    let raw = match json.get("data") {
        Some(v) if !v.is_null() => v.clone(),
        _ => match json.get("models") {
            Some(v) if !v.is_null() => v.clone(),
            _ => json.clone(),
        },
    };
    match raw {
        Value::Array(items) => items,
        Value::Object(_) => vec![raw],
        _ => Vec::new(),
    }
}

fn num(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(f64::NAN)
}

/// `openrouter-free` (`filters.js:10-19`).
pub fn filter_openrouter_free(models: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = models
        .iter()
        .filter(|m| {
            m.get("pricing").and_then(|p| p.get("prompt")) == Some(&Value::String("0".into()))
                && m.get("pricing").and_then(|p| p.get("completion"))
                    == Some(&Value::String("0".into()))
                && num(m.get("context_length")) >= 200_000.0
        })
        .map(|m| {
            json!({
                "id": m.get("id").cloned().unwrap_or(Value::Null),
                "name": m.get("name").cloned().unwrap_or(Value::Null),
                "contextLength": m.get("context_length").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let ca = a
            .get("contextLength")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let cb = b
            .get("contextLength")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        cb.partial_cmp(&ca).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// `opencode-free` (`filters.js:21-24`).
pub fn filter_opencode_free(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .filter(|m| {
            let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
            (id.ends_with("-free") || id == "big-pickle") && id != "deepseek-v4-flash-free"
        })
        .map(|m| json!({"id": m.get("id").cloned().unwrap_or(Value::Null), "name": m.get("id").cloned().unwrap_or(Value::Null)}))
        .collect()
}

/// `opencode-go` (`filters.js:28-31`).
pub fn filter_opencode_go(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .filter(|m| m.get("id").and_then(Value::as_str).is_some())
        .map(|m| json!({"id": m.get("id").cloned(), "name": m.get("id").cloned()}))
        .collect()
}

/// `mimo-free` (`filters.js:34-37`).
pub fn filter_mimo_free(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .filter(|m| {
            m.get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("mimo"))
                || m.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.to_lowercase().contains("mimo"))
        })
        .map(|m| json!({"id": m.get("id").cloned().unwrap_or(Value::Null), "name": name_or_id(m)}))
        .collect()
}

/// `minimax-code` (`filters.js:42-51`).
pub fn filter_minimax_code(raw: &[Value]) -> Vec<Value> {
    let Some(env) = raw.first() else {
        return Vec::new();
    };
    let Some(providers) = env.get("providers").and_then(Value::as_array) else {
        return Vec::new();
    };
    let Some(p) = providers
        .iter()
        .find(|x| x.get("providerId") == Some(&Value::String("minimax".into())))
    else {
        return Vec::new();
    };
    let Some(ms) = p
        .get("config")
        .and_then(|c| c.get("models"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut out: Vec<Value> = ms
        .iter()
        .filter(|(id, m)| !id.trim().is_empty() && m.is_object())
        .map(|(id, m)| {
            let mut obj = Map::new();
            obj.insert("id".into(), Value::String(id.clone()));
            obj.insert(
                "name".into(),
                m.get("name")
                    .filter(|v| !matches!(v, Value::Null | Value::Bool(false)))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or_else(|| Value::String(id.clone())),
            );
            let ctx = m
                .get("limit")
                .and_then(|l| l.get("context"))
                .and_then(Value::as_f64);
            if let Some(c) = ctx.filter(|c| *c != 0.0) {
                // JS Number(100) serialises as 100; keep integral values as ints.
                let v = if c.fract() == 0.0 && c.abs() < 9.0e15 {
                    json!(c as i64)
                } else {
                    json!(c)
                };
                obj.insert("contextLength".into(), v);
            }
            Value::Object(obj)
        })
        .collect();
    out.sort_by(|a, b| {
        let ca = a
            .get("contextLength")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let cb = b
            .get("contextLength")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        cb.partial_cmp(&ca).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// `airforce-free` (`filters.js:53-57`); sort by `String(id)` code-unit order.
pub fn filter_airforce_free(models: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = models
        .iter()
        .filter(|m| {
            let tier_ok = m.get("tier") == Some(&Value::String("free".into()))
                || m.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.ends_with(":free"));
            let media = m.get("media_type");
            let media_ok = media.is_none_or(|v| v.is_null())
                || media == Some(&Value::String("chat".into()))
                || media == Some(&Value::String("text".into()));
            tier_ok && m.get("supports_chat") == Some(&Value::Bool(true)) && media_ok
        })
        .map(|m| {
            json!({
                "id": m.get("id").cloned().unwrap_or(Value::Null),
                "name": name_or_id(m),
                "contextLength": m.get("context_length").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let sa = match a.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => "undefined".to_string(),
        };
        let sb = match b.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => "undefined".to_string(),
        };
        sa.cmp(&sb)
    });
    out
}

/// Dispatch over the filter table; `nous-free` delegates to
/// [`crate::nous::normalize_nous_free_models`].
pub fn apply_filter(filter_type: &str, models: &[Value]) -> Result<Vec<Value>, String> {
    match filter_type {
        "openrouter-free" => Ok(filter_openrouter_free(models)),
        "opencode-free" => Ok(filter_opencode_free(models)),
        "opencode-go" => Ok(filter_opencode_go(models)),
        "mimo-free" => Ok(filter_mimo_free(models)),
        "minimax-code" => Ok(filter_minimax_code(models)),
        "airforce-free" => Ok(filter_airforce_free(models)),
        "nous-free" => {
            let payload = Value::Array(models.to_vec());
            Ok(crate::nous::normalize_nous_free_models(&payload)
                .iter()
                .map(|m| m.to_value())
                .collect())
        }
        _ => Err(format!("unknown filter type: {filter_type}")),
    }
}

/// GET handler (`route.js`): `request` is `{url, type}` (or a raw
/// query string in `request.query`). Validation errors return
/// `{status:400, body:{error}}`; upstream non-OK / fetch / parse
/// failures return `{data: []}` exactly like the oracle catch.
pub async fn get(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let (url, filter_type) = if let Some(q) = request.get("query").and_then(Value::as_str) {
        let parsed = url::form_urlencoded::parse(q.trim_start_matches('?').as_bytes())
            .into_owned()
            .collect::<std::collections::HashMap<_, _>>();
        (parsed.get("url").cloned(), parsed.get("type").cloned())
    } else {
        (
            request
                .get("url")
                .and_then(Value::as_str)
                .map(str::to_string),
            request
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string),
        )
    };
    if let Err(e) = validate_suggested_query(url.as_deref(), filter_type.as_deref()) {
        return Ok(json!({
            "status": e.get("status").cloned().unwrap_or(json!(400)),
            "body": {"error": e.get("error").cloned().unwrap_or(Value::Null)},
        }));
    }
    let url = url.unwrap_or_default();
    let filter_type = filter_type.unwrap_or_default();
    let empty = || json!({"status": 200, "body": {"data": []}});
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => return Ok(empty()),
    };
    let res = match client.get(&url).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => return Ok(empty()),
    };
    let payload: Value = match res.json().await {
        Ok(v) => v,
        Err(_) => return Ok(empty()),
    };
    let data = normalize_catalog_payload(&payload);
    let filtered = apply_filter(&filter_type, &data).unwrap_or_default();
    Ok(json!({"status": 200, "body": {"data": filtered}}))
}
