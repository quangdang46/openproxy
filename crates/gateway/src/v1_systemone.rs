//! Pure core ported from `src/app/api/v1/systemone/route.js:6` (OPTIONS CORS headers).
//!
//! POST delegates to `handleSystemone` in the oracle; the server
//! crate (`crates/server/src/lib.rs` `v1_systemone_post`) already
//! implements the validation + provider passthrough for providers
//! with a static `systemoneConfig`. This core is the same logic
//! against an injected upstream transport, so it is unit-testable
//! without network: validate `model`/`state`/`questions`, resolve
//! the provider's System One endpoint (ported from the server's
//! `systemone_target` table), POST the body with the bare model,
//! return `{status, headers, body}`. Providers outside the table
//! surface an explicit "does not support System One" error — no fake
//! success.

use serde_json::{Value, json};

use crate::v1_messages::{UpstreamConfig, UpstreamResponse, UpstreamTransport};

/// CORS headers (POST, OPTIONS).
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// OPTIONS handler.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}

/// A provider's System One endpoint: URL plus extra request headers.
/// Ported from `systemone_target` in `crates/server/src/lib.rs`
/// (which ports the oracle's static `systemoneConfig` table).
/// `base_url` is the connection's `providerSpecificData.baseUrl`
/// (admin-configured, trusted as-is); `account_id` is needed only
/// for `cloudflare-ai`. `None` → the provider has no System One
/// endpoint in the table.
pub fn systemone_target(
    provider: &str,
    model: &str,
    base_url: Option<&str>,
    account_id: Option<&str>,
) -> Option<(String, Vec<(String, String)>)> {
    let base = base_url.map(str::trim).filter(|s| !s.is_empty());
    let mut headers: Vec<(String, String)> = Vec::new();
    let url = match provider {
        "opencode" | "opencode-zen" => {
            headers.push(("x-opencode-client".to_string(), "desktop".to_string()));
            headers.push(("User-Agent".to_string(), "opencode/1.18.31".to_string()));
            base.unwrap_or("https://opencode.ai/zen/v1/systemone")
                .trim_end_matches('/')
                .to_string()
        }
        "openrouter" => {
            headers.push((
                "HTTP-Referer".to_string(),
                "https://endpoint-proxy.local".to_string(),
            ));
            headers.push(("X-Title".to_string(), "Endpoint Proxy".to_string()));
            base.unwrap_or("https://openrouter.ai/api/v1/systemone")
                .trim_end_matches('/')
                .to_string()
        }
        "v1m" => base
            .unwrap_or("https://v1m.ir/v1/systemone")
            .trim_end_matches('/')
            .to_string(),
        "ollama" => base
            .unwrap_or("https://ollama.com/v1/systemone")
            .trim_end_matches('/')
            .to_string(),
        "ollama-local" => {
            let b = base
                .unwrap_or("http://localhost:11434")
                .trim_end_matches('/');
            if b.ends_with("/v1/systemone") {
                b.to_string()
            } else {
                format!("{b}/v1/systemone")
            }
        }
        "nace" => {
            let b = base
                .unwrap_or("https://console.nace.ai/v1")
                .trim_end_matches('/');
            if b.ends_with("/v1/systemone") {
                b.to_string()
            } else if b.ends_with("/v1") {
                format!("{b}/systemone")
            } else {
                format!("{b}/v1/systemone")
            }
        }
        "cloudflare-ai" => {
            let account = account_id.unwrap_or("");
            if account.is_empty() {
                return None;
            }
            format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/run/{model}")
        }
        _ => return None,
    };
    Some((url, headers))
}

/// Validate a System One request body (oracle `v1_systemone_post`
/// order): `model` present, `state` present and non-null,
/// `questions` an object, `model` in `provider/model` form. Returns
/// `(provider, bare_model)`.
pub fn validate_request(request: &Value) -> Result<(String, String), String> {
    let model_str = request
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing model".to_string())?;
    if request.get("state").is_none() || request.get("state").is_some_and(Value::is_null) {
        return Err("Missing required field: state".to_string());
    }
    if !request.get("questions").is_some_and(Value::is_object) {
        return Err("Missing required field: questions".to_string());
    }
    match model_str.split_once('/') {
        Some((p, m)) if !p.is_empty() && !m.is_empty() => Ok((p.to_string(), m.to_string())),
        _ => Err("Invalid model format".to_string()),
    }
}

/// POST handler — System One via the injected upstream. `config`
/// carries the connection's base URL (`base_url`) and API key; the
/// `account_id` (cloudflare-ai only) is read from `request`'s
/// `_accountId` field when present, else `None`. Returns
/// `{status, headers, body}` with the raw upstream body text.
pub async fn post_with_upstream<U: UpstreamTransport>(
    request: Value,
    config: &UpstreamConfig,
    transport: &U,
) -> Result<Value, String> {
    let (provider, model) = validate_request(&request)?;
    let account_id = request
        .get("_accountId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let base_url = if config.base_url.trim().is_empty() {
        None
    } else {
        Some(config.base_url.trim())
    };
    let Some((url, extra_headers)) =
        systemone_target(&provider, &model, base_url, account_id.as_deref())
    else {
        if provider == "cloudflare-ai" {
            return Err(
                "Provider 'cloudflare-ai' requires accountId in providerSpecificData.".to_string(),
            );
        }
        return Err(format!(
            "Provider '{provider}' does not support System One in Rust server"
        ));
    };
    let mut body = request.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(model));
        obj.remove("_accountId");
    }
    let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    let auth;
    if !config.api_key.trim().is_empty() {
        auth = format!("Bearer {}", config.api_key.trim());
        headers.push(("Authorization", auth.as_str()));
    }
    let mut owned: Vec<(String, String)> = Vec::new();
    for (k, v) in &extra_headers {
        owned.push((k.clone(), v.clone()));
    }
    let mut all: Vec<(&str, &str)> = headers;
    for (k, v) in &owned {
        all.push((k.as_str(), v.as_str()));
    }
    let resp: UpstreamResponse = transport.post_json(&url, &all, &body).await?;
    Ok(json!({
        "status": resp.status,
        "headers": cors_headers(),
        "body": resp.body,
    }))
}

/// POST handler — kept for the old signature; it cannot do IO without
/// an injected transport, so it errors and points at
/// [`post_with_upstream`].
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(
        "upstream systemone fetch requires an injected transport: use post_with_upstream"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemone_target_table() {
        let (url, headers) = systemone_target("opencode", "m", None, None).unwrap();
        assert_eq!(url, "https://opencode.ai/zen/v1/systemone");
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "x-opencode-client" && v == "desktop")
        );
        assert_eq!(
            systemone_target("openrouter", "m", None, None).unwrap().0,
            "https://openrouter.ai/api/v1/systemone"
        );
        assert_eq!(
            systemone_target("ollama-local", "m", None, None).unwrap().0,
            "http://localhost:11434/v1/systemone"
        );
        assert_eq!(
            systemone_target(
                "ollama-local",
                "m",
                Some("http://x:11434/v1/systemone"),
                None
            )
            .unwrap()
            .0,
            "http://x:11434/v1/systemone"
        );
        assert_eq!(
            systemone_target("nace", "m", Some("https://console.nace.ai/v1"), None)
                .unwrap()
                .0,
            "https://console.nace.ai/v1/systemone"
        );
        assert_eq!(
            systemone_target("cloudflare-ai", "m", None, Some("acct-1"))
                .unwrap()
                .0,
            "https://api.cloudflare.com/client/v4/accounts/acct-1/ai/run/m"
        );
        assert!(systemone_target("cloudflare-ai", "m", None, None).is_none());
        assert!(systemone_target("openai", "m", None, None).is_none());
    }

    #[test]
    fn validate_request_rules() {
        assert_eq!(
            validate_request(&json!({
                "model": "openrouter/m", "state": {}, "questions": {},
            }))
            .unwrap(),
            ("openrouter".to_string(), "m".to_string())
        );
        assert!(validate_request(&json!({})).is_err());
        assert!(validate_request(&json!({"model": "m"})).is_err());
        assert!(validate_request(&json!({"model": "a/b", "state": {}})).is_err());
        assert!(validate_request(&json!({"model": "a/b", "state": {}, "questions": []})).is_err());
        assert!(validate_request(&json!({"model": "bare", "state": {}, "questions": {}})).is_err());
    }
}
