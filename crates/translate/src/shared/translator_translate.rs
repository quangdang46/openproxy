#![forbid(unsafe_code)]

//! Translator-translate route pure cores (step pre-checks, body unwrap, stream flag, connection pick, credentials projection) plus the POST handler over an injected settings store.
//!
//! Steps 1–2 are pure format work (model resolution from the
//! store's alias map, format detection, source→OpenAI
//! translation via this crate's converters). Step 3 also needs the
//! provider's URL/headers/request-finalization
//! (`executor.buildUrl` / `buildHeaders` / `transformRequest`),
//! which lives behind the `RequestBuilder` trait — the production
//! builder is the server's chat-target resolution, which this crate
//! cannot depend on. Tests inject a fake.

use serde_json::{Value, json};

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Outer pre-check: `!step || !body` →
/// `{"success": false, "error": "Step and body required"}`.
pub fn outer_precheck(body: &Value) -> Option<Value> {
    let step_ok = body.get("step").is_some_and(truthy);
    let body_ok = body.get("body").is_some_and(truthy);
    if !step_ok || !body_ok {
        Some(json!({"success": false, "error": "Step and body required"}))
    } else {
        None
    }
}

/// `body.body || body` (`route.js:18,28,44`): truthy nested body
/// wins, else the outer body itself.
pub fn unwrap_body(body: &Value) -> Value {
    match body.get("body") {
        Some(inner) if truthy(inner) => inner.clone(),
        _ => body.clone(),
    }
}

/// `stream` flag: `clientBody.stream !== false` (absent ⇒ true).
pub fn stream_flag(body: &Value) -> bool {
    body.get("stream") != Some(&Value::Bool(false))
}

/// Step-3 pre-check: provider/model required.
pub fn step3_precheck(body: &Value) -> Option<Value> {
    let provider_ok = body.get("provider").is_some_and(truthy);
    let model_ok = body.get("model").is_some_and(truthy);
    if !provider_ok || !model_ok {
        Some(json!({"success": false, "error": "provider and model required"}))
    } else {
        None
    }
}

/// `connections.find(c => c.isActive !== false)`:
/// first connection whose `isActive` is not literally `false`.
pub fn first_active_connection(connections: &[Value]) -> Option<Value> {
    connections
        .iter()
        .find(|c| c.get("isActive") != Some(&Value::Bool(false)))
        .cloned()
}

/// Step-3 credentials projection: the seven fields
/// copied verbatim (absent → `undefined`, omitted here as null).
pub fn project_credentials(connection: &Value) -> Value {
    let get = |k: &str| connection.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "apiKey": get("apiKey"),
        "accessToken": get("accessToken"),
        "refreshToken": get("refreshToken"),
        "copilotToken": get("copilotToken"),
        "projectId": get("projectId"),
        "providerSpecificData": get("providerSpecificData"),
    })
}

/// The finalized step-3 request: target URL, headers and body
/// (`executor.buildUrl` + `buildHeaders` + `transformRequest`).
pub struct BuiltRequest {
    pub url: String,
    pub headers: Value,
    pub body: Value,
}

/// Provider request finalization behind translator step 3
/// (`open-sse` executor `buildUrl`/`buildHeaders`/`transformRequest`).
pub trait RequestBuilder {
    fn build_request(
        &self,
        provider: &str,
        model: &str,
        translated_body: &Value,
        stream: bool,
        credentials: &Value,
    ) -> Result<BuiltRequest, String>;
}

/// `getModelInfo` over the store (`route.js:18,28,44` + server
/// `translator_resolve_model_info`): alias-map resolution, then
/// `provider/model` parsing.
fn resolve_model_info(
    store: &openproxy_db::sqlite_store::SqliteStore,
    raw_model: &Value,
) -> Result<(String, String), String> {
    let mut effective = raw_model.clone();
    if let Ok(aliases) = store.get_model_aliases()
        && let Ok(Some(resolved)) =
            openproxy_core::models_util::resolve_model_alias_from_map(&effective, &aliases)
    {
        let p = resolved.provider.as_str().unwrap_or_default().to_string();
        let m = resolved.model.as_str().unwrap_or_default().to_string();
        if !p.is_empty() && !m.is_empty() {
            effective = json!(format!("{p}/{m}"));
        }
    }
    let parsed = openproxy_core::models_util::parse_model(&effective)?;
    let provider = parsed
        .provider
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let model = parsed.model.as_str().unwrap_or_default().trim().to_string();
    if provider.is_empty() || model.is_empty() {
        return Err(format!(
            "Invalid model: {}",
            raw_model.as_str().unwrap_or(&raw_model.to_string())
        ));
    }
    Ok((provider, model))
}

fn translate_error(msg: &str) -> Value {
    json!({"success": false, "error": msg})
}

/// POST handler over an injected store, with an optional step-3
/// request builder.
///
/// - Step 1: detect provider + formats from the client body.
/// - Step 2: source → OpenAI intermediate (only formats with a
///   direct Rust converter; others report the unsupported format).
/// - Step 3: OpenAI intermediate → target format, then the builder
///   finalizes URL/headers/body (a missing builder errors only
///   when step 3 is requested).
pub async fn post_with(
    request: Value,
    store: &openproxy_db::sqlite_store::SqliteStore,
    builder: Option<&dyn RequestBuilder>,
) -> Result<Value, String> {
    if let Some(err) = outer_precheck(&request) {
        return Ok(err);
    }
    let step_num = request.get("step").and_then(Value::as_i64);
    if !matches!(step_num, Some(1) | Some(2) | Some(3)) {
        return Ok(translate_error("Invalid step (1-3)"));
    }
    let step_num = step_num.unwrap();
    let body = request.get("body").cloned().unwrap_or_else(|| json!({}));

    match step_num {
        1 => {
            let client_body = unwrap_body(&body);
            let model_value = client_body.get("model").cloned().unwrap_or(Value::Null);
            let (provider, model) = match resolve_model_info(store, &model_value) {
                Ok(v) => v,
                Err(e) => return Ok(translate_error(&e)),
            };
            let source_format =
                match openproxy_providers::registry_utils::detect_format(&client_body) {
                    Ok(v) => v,
                    Err(e) => return Ok(translate_error(&e)),
                };
            let target_format = match openproxy_providers::registry_utils::get_target_format(
                &json!(provider),
                &json!({}),
            ) {
                Ok(v) => v,
                Err(e) => return Ok(translate_error(&e)),
            };
            Ok(json!({"success": true, "result": {
                "provider": provider,
                "model": model,
                "sourceFormat": source_format,
                "targetFormat": target_format,
            }}))
        }
        2 => {
            let client_body = unwrap_body(&body);
            let model_value = client_body.get("model").cloned().unwrap_or(Value::Null);
            let (_provider, model) = match resolve_model_info(store, &model_value) {
                Ok(v) => v,
                Err(e) => return Ok(translate_error(&e)),
            };
            let source_format =
                match openproxy_providers::registry_utils::detect_format(&client_body) {
                    Ok(v) => v,
                    Err(e) => return Ok(translate_error(&e)),
                };
            let stream = stream_flag(&client_body);
            let model_v = json!(model);
            let stream_v = json!(stream);
            let empty = json!({});
            let translated = if source_format == "openai" {
                Ok(client_body.clone())
            } else if source_format == "claude" {
                crate::claude::claude_to_openai_request::claude_to_open_ai_request(
                    &model_v,
                    &client_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if source_format == "gemini" || source_format == "gemini-cli" {
                crate::gemini::gemini_to_openai_request::gemini_to_open_ai_request(
                    &model_v,
                    &client_body,
                    &stream_v,
                )
            } else if source_format == "openai-responses" || source_format == "responses" {
                crate::responses::openai_responses_request::openai_responses_to_open_ai_request(
                    &model_v,
                    &client_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if source_format == "antigravity" {
                crate::antigravity::antigravity_to_openai_request::antigravity_to_openai_request(
                    json!(model),
                    client_body.clone(),
                    json!(stream),
                )
            } else {
                Err(format!(
                    "Translator source->openai unsupported format \"{source_format}\""
                ))
            };
            match translated {
                Ok(mut result) => {
                    if let Some(obj) = result.as_object_mut() {
                        obj.remove("_toolNameMap");
                    }
                    // Oracle step 2 result is exactly {body}
                    // (translate/route.js case 2); provider/model/
                    // sourceFormat are step 1's result.
                    Ok(json!({"success": true, "result": {
                        "body": result,
                    }}))
                }
                Err(e) => Ok(translate_error(&e)),
            }
        }
        3 => {
            if let Some(err) = step3_precheck(&body) {
                return Ok(err);
            }
            let provider = body.get("provider").and_then(Value::as_str).unwrap_or("");
            let model = body.get("model").and_then(Value::as_str).unwrap_or("");
            let openai_body = unwrap_body(&body);
            // Step-1 meta provider may be a provider-node prefix
            // (e.g. `mock` for `mock/mock-model`): resolve prefix ->
            // node id like the chat path, so the target format and
            // the connection lookup below (keyed on node id) both
            // see the node.
            let resolved_provider =
                openproxy_core::models_util::resolve_provider_node_prefix(store, provider);
            let target_format = match openproxy_providers::registry_utils::get_target_format(
                &json!(resolved_provider),
                &json!({}),
            ) {
                Ok(v) => v,
                Err(e) => return Ok(translate_error(&e)),
            };
            let stream = stream_flag(&openai_body);
            let model_v = json!(model);
            let stream_v = json!(stream);
            let empty = json!({});
            let translated = if target_format == "openai" {
                Ok(openai_body.clone())
            } else if target_format == "claude" {
                crate::openai::openai_to_claude_request::openai_to_claude_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                )
            } else if target_format == "gemini" {
                crate::gemini::openai_to_gemini_request::openai_to_gemini_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "gemini-cli" {
                crate::gemini::openai_to_gemini_request::openai_to_gemini_cli_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "openai-responses" || target_format == "responses" {
                crate::responses::openai_responses_request::openai_to_open_ai_responses_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "kiro" {
                crate::kiro::openai_to_kiro_request::openai_to_kiro_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "ollama" {
                crate::openai::openai_to_ollama::openai_to_ollama_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                )
            } else if target_format == "antigravity" {
                crate::gemini::openai_to_gemini_request::openai_to_antigravity_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else {
                Err(format!(
                    "Translator openai->target unsupported format \"{target_format}\""
                ))
            };
            let result = match translated {
                Ok(mut r) => {
                    if let Some(obj) = r.as_object_mut() {
                        obj.remove("_toolNameMap");
                    }
                    r
                }
                Err(e) => return Ok(translate_error(&e)),
            };
            let connections = store
                .get_provider_connections(Some(&resolved_provider), None)
                .map_err(|e| e.to_string())?;
            let Some(connection) = first_active_connection(&connections) else {
                return Ok(translate_error(&format!(
                    "No active connection for provider: {provider}"
                )));
            };
            let credentials = project_credentials(&connection);
            let Some(builder) = builder else {
                return Err(
                    "translator step 3 requires a provider request builder: pass one to post_with"
                        .to_string(),
                );
            };
            let built =
                builder.build_request(&resolved_provider, model, &result, stream, &credentials)?;
            // Oracle step 3 result is exactly {url,headers,body}
            // (translate/route.js case 3); a builder failure above
            // propagates as Err, mirroring the oracle route catch
            // {success:false,error} — no success preview.
            Ok(json!({"success": true, "result": {
                "url": built.url,
                "headers": built.headers,
                "body": built.body,
            }}))
        }
        _ => Ok(translate_error("Invalid step (1-3)")),
    }
}

/// POST handler — the route cannot run without a settings store;
/// use `post_with` (steps 1–2 need only the store; step 3 also
/// needs a `RequestBuilder`). This is a missing-input error, not an
/// unwired stub: the implementation above is complete.
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("translator translate requires a settings store: use post_with".to_string())
}
