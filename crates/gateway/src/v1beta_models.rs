//! Ported from `src/app/api/v1beta/models/route.js` (`addModel`
//! `:25`, GET `:21-55`): every provider model as
//! `models/{provider}/{id}`, plus bare `models/{id}` (with
//! streamGenerateContent) for gemini. The server feeds rows from the
//! embedded catalog (`openproxy_http_api::catalog::ai_models`), the
//! Rust equivalent of `PROVIDER_MODELS`.

use serde_json::{Value, json};

/// Inserts a Gemini-format model entry if `name` is unseen
/// (`route.js:25`): token limits are fixed at 128000/8192 and
/// `methods` defaults to `["generateContent"]`.
pub fn add_model(
    models: &mut Value,
    seen: &mut Vec<String>,
    name: &str,
    display_name: &str,
    description: &str,
    methods: Option<Vec<String>>,
) {
    if seen.iter().any(|s| s == name) {
        return;
    }
    seen.push(name.to_string());
    let methods = methods.unwrap_or_else(|| vec!["generateContent".to_string()]);
    let Some(arr) = models.as_array_mut() else {
        return;
    };
    arr.push(json!({
        "name": name,
        "displayName": display_name,
        "description": description,
        "supportedGenerationMethods": methods,
        "inputTokenLimit": 128000,
        "outputTokenLimit": 8192,
    }));
}

/// CORS headers (`route.js` OPTIONS).
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// OPTIONS handler.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}

/// GET body from catalog rows `{provider, model, name?}`.
pub fn models_list_body(rows: &[Value]) -> Value {
    let mut models = json!([]);
    let mut seen: Vec<String> = Vec::new();
    for row in rows {
        let (Some(provider), Some(model)) = (
            row.get("provider")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
            row.get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
        ) else {
            continue;
        };
        let display = row
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(model);
        add_model(
            &mut models,
            &mut seen,
            &format!("models/{provider}/{model}"),
            display,
            &format!("{provider} model: {display}"),
            None,
        );
        if provider == "gemini" {
            add_model(
                &mut models,
                &mut seen,
                &format!("models/{model}"),
                display,
                &format!("Gemini model: {display}"),
                Some(vec![
                    "generateContent".into(),
                    "streamGenerateContent".into(),
                ]),
            );
        }
    }
    json!({"models": models})
}

/// GET handler — no catalog rows in this core; the server calls
/// [`models_list_body`] with catalog rows. Kept for signature parity.
pub async fn get() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers(), "body": models_list_body(&[])}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn models_list_gemini_bare_entry_and_dedupe() {
        let rows = vec![
            json!({"provider": "gemini", "model": "gemini-2.0-flash", "name": "Flash"}),
            json!({"provider": "gemini", "model": "gemini-2.0-flash", "name": "Flash"}),
            json!({"provider": "openai", "model": "gpt-4o"}),
        ];
        let body = models_list_body(&rows);
        let models = body["models"].as_array().unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["name"], "models/gemini/gemini-2.0-flash");
        assert_eq!(models[1]["name"], "models/gemini-2.0-flash");
        assert_eq!(
            models[1]["supportedGenerationMethods"][1],
            "streamGenerateContent"
        );
        assert_eq!(models[2]["inputTokenLimit"], 128000);
    }
}
