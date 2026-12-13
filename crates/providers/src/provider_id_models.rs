#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn first_truthy<'a>(obj: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let obj = obj?;
    keys.iter()
        .filter_map(|k| obj.get(*k))
        .find(|v| js_truthy(Some(v)))
}

/// `parseOpenAIStyleModels(data)` (`route.js:25-28`).
pub fn parse_openai_style_models(data: &Value) -> Value {
    if data.is_array() {
        return data.clone();
    }
    if let Some(v) = first_truthy(Some(data), &["data", "models", "results"]) {
        return v.clone();
    }
    json!([])
}

/// `data.data || []` / `data.models || []` (`route.js:189,210,235,290`).
pub fn pick_list_field(data: &Value, field: &str) -> Value {
    match data.get(field) {
        Some(v) if js_truthy(Some(v)) => v.clone(),
        _ => json!([]),
    }
}

/// `parseGeminiCliModels(data)` (`route.js:30-51`).
pub fn parse_gemini_cli_models(data: &Value) -> Vec<Value> {
    if let Some(models) = data.get("models").filter(|m| m.is_array()) {
        return models
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| {
                let id = first_truthy(Some(item), &["id", "model", "name"])?;
                let name = first_truthy(Some(item), &["displayName", "name"]).unwrap_or(id);
                Some(json!({"id": id, "name": name}))
            })
            .collect();
    }
    if let Some(obj) = data.get("models").and_then(Value::as_object) {
        return obj
            .iter()
            .filter(|(_, info)| info.get("isInternal") != Some(&Value::Bool(true)))
            .map(|(id, info)| {
                let name = first_truthy(Some(info), &["displayName", "name"])
                    .cloned()
                    .unwrap_or_else(|| Value::String(id.clone()));
                json!({"id": id, "name": name})
            })
            .collect();
    }
    Vec::new()
}

/// `appendCodexReviewModels(models)` (`route.js:53-70`).
pub fn append_codex_review_models(models: &Value) -> Vec<Value> {
    let Some(items) = models.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for model in items {
        let Some(id_value) = first_truthy(Some(model), &["id", "slug", "model", "name"]) else {
            continue;
        };
        let name_value = first_truthy(Some(model), &["display_name", "displayName", "name"])
            .cloned()
            .unwrap_or_else(|| id_value.clone());
        let mut normalized = model.as_object().cloned().unwrap_or_default();
        normalized.insert("id".into(), id_value.clone());
        normalized.insert("name".into(), name_value.clone());
        let model_type = model
            .get("type")
            .filter(|v| js_truthy(Some(v)))
            .and_then(Value::as_str)
            .unwrap_or("llm");
        let id_str = id_value.as_str().unwrap_or_default();
        let is_chat = model_type != "image" && !id_str.to_lowercase().contains("embed");
        out.push(Value::Object(normalized.clone()));
        if is_chat && !id_str.ends_with("-review") {
            let mut review = normalized;
            review.insert("id".into(), Value::String(format!("{id_str}-review")));
            // `${name} Review` — JS stringifies name.
            let name_str = match &name_value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            review.insert("name".into(), Value::String(format!("{name_str} Review")));
            review.insert("upstreamModelId".into(), id_value.clone());
            review.insert("quotaFamily".into(), json!("review"));
            out.push(Value::Object(review));
        }
    }
    out
}

/// `parseCodexModels(data)` (`route.js:72`).
pub fn parse_codex_models(data: &Value) -> Vec<Value> {
    append_codex_review_models(&parse_openai_style_models(data))
}

/// claude `parseResponse` (`route.js:203`):
/// `(data.data || []).map(m => ({id: m.id, name: m.display_name || m.id}))`.
pub fn parse_claude_models(data: &Value) -> Vec<Value> {
    let list = pick_list_field(data, "data");
    let Some(items) = list.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .map(|m| {
            let id = m.get("id").cloned().unwrap_or(Value::Null);
            let name = first_truthy(Some(m), &["display_name"])
                .cloned()
                .unwrap_or_else(|| id.clone());
            let mut obj = Map::new();
            obj.insert("id".into(), id);
            obj.insert("name".into(), name);
            Value::Object(obj)
        })
        .collect()
}

/// github `parseResponse` (`route.js:249-262`).
pub fn parse_github_models(data: &Value) -> Vec<Value> {
    if !js_truthy(data.get("data")) {
        return Vec::new();
    }
    let Some(items) = data.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|m| {
            m.get("capabilities").and_then(|c| c.get("type")) == Some(&Value::String("chat".into()))
        })
        .filter(|m| {
            m.get("policy").and_then(|p| p.get("state")) != Some(&Value::String("disabled".into()))
        })
        .map(|m| {
            let id = m.get("id").cloned().unwrap_or(Value::Null);
            let name = first_truthy(Some(m), &["name"])
                .cloned()
                .unwrap_or_else(|| id.clone());
            let mut obj = Map::new();
            obj.insert("id".into(), id);
            obj.insert("name".into(), name);
            if let Some(v) = m.get("version") {
                obj.insert("version".into(), v.clone());
            }
            if let Some(v) = m.get("capabilities") {
                obj.insert("capabilities".into(), v.clone());
            }
            obj.insert(
                "isDefault".into(),
                Value::Bool(m.get("model_picker_enabled") == Some(&Value::Bool(true))),
            );
            Value::Object(obj)
        })
        .collect()
}

/// `createOpenAIModelsConfig(url)` (`route.js:74-81`), minus the
/// function-valued `parseResponse` (see `parse_openai_style_models`).
pub fn create_openai_models_config(url: &str) -> Value {
    json!({
        "url": url, "method": "GET",
        "headers": {"Content-Type": "application/json"},
        "authHeader": "Authorization", "authPrefix": "Bearer ",
    })
}

/// `getStaticProviderModels` mapping (`route.js:92-97`) over an
/// explicit static catalog (the JS reads `getModelsByProviderId`).
pub fn normalize_static_models(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .map(|model| {
            let mut obj = model.as_object().cloned().unwrap_or_default();
            let id = obj.get("id").cloned();
            if let Some(id) = id {
                let name = first_truthy(Some(model), &["name"])
                    .cloned()
                    .unwrap_or_else(|| id.clone());
                obj.insert("id".into(), id);
                obj.insert("name".into(), name);
            }
            Value::Object(obj)
        })
        .collect()
}

/// `normalizeRoutedNousModels` shaping (`route.js:83-90`) over an
/// already-normalized list (the JS calls `normalizeNousModels`).
pub fn route_nous_models(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .map(|model| {
            let mut obj = model.as_object().cloned().unwrap_or_default();
            let id = model
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            obj.insert("id".into(), Value::String(format!("nous/{id}")));
            obj.insert("upstreamModelId".into(), Value::String(id));
            Value::Object(obj)
        })
        .collect()
}

/// GET core with injected store + transport
/// (`providers/[id]/models/route.js`): resolve the connection,
/// serve the static catalog when the provider has one, else fetch
/// the OpenAI-style models endpoint derived from the registry
/// transport and parse it. Nous ids are routed (`nous/<id>`).
pub fn get_with(
    store: &crate::handler_seam::SqliteStore,
    transport: crate::handler_seam::Transport,
    request: &Value,
    arg1: &Value,
) -> Result<Value, String> {
    let id = crate::handler_seam::request_id(request, arg1)
        .ok_or_else(|| "connection id required".to_string())?;
    let conn = store
        .get_provider_connection_by_id(&id)?
        .ok_or_else(|| "Connection not found".to_string())?;
    let provider = conn
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let static_models = crate::handler_seam::static_models(&provider);
    if !static_models.is_empty() {
        let models = if provider == "nous" || provider == "nous-research" {
            route_nous_models(&normalize_static_models(&static_models))
        } else {
            normalize_static_models(&static_models)
        };
        return Ok(json!({"models": models}));
    }
    let resolved = crate::registry::resolve_provider(&json!(provider));
    let base = resolved
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !base.starts_with("http") {
        return Ok(json!({
            "error": format!("no models endpoint for provider {provider}"),
            "status": 400,
        }));
    }
    let url = base
        .replace("/chat/completions", "/models")
        .replace("/messages", "/models");
    let credential = conn
        .get("apiKey")
        .or_else(|| conn.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let descriptor = crate::handler_seam::http_request(
        "GET",
        &url,
        json!({
            "Content-Type": "application/json",
            "Authorization": format!("Bearer {credential}"),
        }),
        None,
    );
    let resp = transport(&descriptor)?;
    if crate::handler_seam::status_of(&resp) >= 400 {
        return Ok(json!({
            "error": format!("Failed to fetch models: HTTP {}", crate::handler_seam::status_of(&resp)),
            "status": 502,
        }));
    }
    let parsed = parse_openai_style_models(&crate::handler_seam::json_of(&resp));
    let models = parsed.as_array().cloned().unwrap_or_default();
    Ok(json!({"models": normalize_static_models(&models)}))
}

/// GET handler — real store + reqwest fetch.
pub async fn get(request: Value, arg1: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let store = crate::handler_seam::open_default_store()?;
    // Static-catalog providers never touch the transport; only fetch
    // when the core would need it.
    let id = crate::handler_seam::request_id(&request, &arg1).unwrap_or_default();
    let needs_fetch = store
        .get_provider_connection_by_id(&id)?
        .and_then(|c| {
            c.get("provider")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .is_some_and(|p| crate::handler_seam::static_models(&p).is_empty());
    if !needs_fetch {
        return get_with(&store, &|_| Err("unreachable".into()), &request, &arg1);
    }
    let conn = store
        .get_provider_connection_by_id(&id)?
        .unwrap_or(Value::Null);
    let provider = conn
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let base = crate::registry::resolve_provider(&json!(provider))
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let url = base
        .replace("/chat/completions", "/models")
        .replace("/messages", "/models");
    let credential = conn
        .get("apiKey")
        .or_else(|| conn.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let descriptor = crate::handler_seam::http_request(
        "GET",
        &url,
        json!({
            "Content-Type": "application/json",
            "Authorization": format!("Bearer {credential}"),
        }),
        None,
    );
    let resp = crate::handler_seam::execute_http(&descriptor).await?;
    get_with(&store, &|_| Ok(resp.clone()), &request, &arg1)
}
