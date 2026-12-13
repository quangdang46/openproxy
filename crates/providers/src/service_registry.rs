#![forbid(unsafe_code)]

//! Service (non-chat-transport) provider registry: the media / search /
//! fetch / systemone configs the 9Router oracle keeps beside the chat
//! transport. In JS, `PROVIDERS` only carries entries with a `transport`
//! (`js/9router/open-sse/providers/index.js:33-38`); the same loop builds
//! `PROVIDER_MEDIA` from the `MEDIA_KEYS` fields (`index.js:20-52`).
//! `crates/providers/providers.json` mirrors `PROVIDERS`, so these 42
//! providers live in `service-providers.json` instead — extracted
//! verbatim from `js/9router/open-sse/providers/registry/{id}.js`
//! (MEDIA_KEYS + `authType`/`noAuth`/`hasProviderSpecificData`), with
//! searxng's `baseUrl` at its env default
//! (`js/9router/open-sse/config/runtimeConfig.js:51`,
//! `SEARXNG_URL` → `http://localhost:8888/search`).
//!
//! One row is an OpenProxy extension, not an oracle extraction:
//! `serpingapi` (no oracle registry file; web-catalog
//! `searchConfig` values with the vendor-verified endpoint
//! `POST https://api.serpingapi.com/v1/search`, `x-api-key` —
//! search caller in `crates/http-api/src/search.rs`).
//!
//! Deliberately absent (no config to port, kept on the catalog
//! allowlist): `topaz` (registry entry declares only
//! `serviceKinds: ["image"]`, no `imageConfig`).

use serde_json::Value;
use std::sync::LazyLock;

static SERVICE_PROVIDERS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../service-providers.json")).expect("service-providers.json")
});

/// All service-provider ids in the registry.
pub fn service_provider_ids() -> Vec<String> {
    SERVICE_PROVIDERS
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// The registry record for `provider` (`serviceKinds` + `*Config`s).
pub fn service_provider(provider: &str) -> Option<Value> {
    SERVICE_PROVIDERS.get(provider).cloned()
}

/// `serviceKinds` declared for `provider` (empty when unknown).
pub fn service_kinds(provider: &str) -> Vec<String> {
    SERVICE_PROVIDERS
        .get(provider)
        .and_then(|r| r.get("serviceKinds"))
        .and_then(Value::as_array)
        .map(|kinds| {
            kinds
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn config_key(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "tts" => "ttsConfig",
        "stt" => "sttConfig",
        "embedding" => "embeddingConfig",
        "image" => "imageConfig",
        "imageToText" => "imageToTextConfig",
        "video" => "videoConfig",
        "music" => "musicConfig",
        "webSearch" => "searchConfig",
        "webFetch" => "fetchConfig",
        "systemone" => "systemoneConfig",
        _ => return None,
    })
}

/// The `*Config` for one service kind (e.g. `("exa", "webSearch")` →
/// `searchConfig`), or `None` when the provider does not serve it.
pub fn service_config(provider: &str, kind: &str) -> Option<Value> {
    let key = config_key(kind)?;
    SERVICE_PROVIDERS.get(provider)?.get(key).cloned()
}

/// A resolved upstream service request (transport is the caller's job).
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceRequestPlan {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Build the request plan for `provider`'s `kind` service from its
/// registry config: `method`/`baseUrl` from the config (per-connection
/// `providerSpecificData.baseUrl` overrides, joining the config `path`
/// when present — the nace systemone convention), auth from
/// `authHeader` (`bearer` → `Authorization: Bearer`, `none`/absent → no
/// header, anything else → that header verbatim; `aws-sigv4`/`basic`/
/// `playht` need caller-side signing and error here instead of
/// emitting a wrong header).
pub fn build_service_request(
    provider: &str,
    kind: &str,
    credentials: &Value,
) -> Result<ServiceRequestPlan, String> {
    let record = SERVICE_PROVIDERS
        .get(provider)
        .ok_or_else(|| format!("Provider '{provider}' is not a service provider."))?;
    let config = service_config(provider, kind)
        .ok_or_else(|| format!("Provider '{provider}' does not serve '{kind}'."))?;
    let psd_base = credentials
        .get("providerSpecificData")
        .and_then(|p| p.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let url = match psd_base {
        Some(base) => {
            let base = base.trim_end_matches('/');
            match config.get("path").and_then(Value::as_str) {
                Some(path) if !base.ends_with(path) => format!("{base}{path}"),
                _ => base.to_string(),
            }
        }
        None => config
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                format!(
                    "Provider '{provider}' ({kind}) has no baseUrl in its registry \
                     config (executor-driven); it needs a dedicated executor."
                )
            })?,
    };
    let method = config
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("POST")
        .to_string();
    let no_auth = record.get("noAuth").and_then(Value::as_bool) == Some(true)
        || config.get("authType").and_then(Value::as_str) == Some("none");
    let mut headers = Vec::new();
    if !no_auth {
        let api_key = ["apiKey", "accessToken"]
            .iter()
            .find_map(|k| credentials.get(k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match config.get("authHeader").and_then(Value::as_str) {
            Some("bearer") => {
                if let Some(key) = api_key {
                    headers.push(("Authorization".into(), format!("Bearer {key}")));
                }
            }
            Some("none") | None => {}
            Some(scheme @ ("aws-sigv4" | "basic" | "playht")) => {
                return Err(format!(
                    "Provider '{provider}' ({kind}) uses '{scheme}' auth, which \
                     needs caller-side signing."
                ));
            }
            Some(header) => {
                if let Some(key) = api_key {
                    headers.push((header.to_string(), key.to_string()));
                }
            }
        }
    }
    Ok(ServiceRequestPlan {
        method,
        url,
        headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registry_covers_media_search_systemone() {
        let ids = service_provider_ids();
        assert_eq!(ids.len(), 42);
        for id in ["elevenlabs", "brave-search", "nace", "v1m", "searxng"] {
            assert!(ids.iter().any(|x| x == id), "{id}");
        }
        // No config to port — must stay absent, not faked.
        assert!(service_provider("topaz").is_none());
        // OpenProxy extension with a real search caller: present,
        // vendor endpoint + x-api-key plan.
        assert_eq!(service_kinds("serpingapi"), ["webSearch"]);
        let plan =
            build_service_request("serpingapi", "webSearch", &json!({"apiKey": "k"})).unwrap();
        assert_eq!(plan.method, "POST");
        assert_eq!(plan.url, "https://api.serpingapi.com/v1/search");
        assert_eq!(plan.headers, [("x-api-key".to_string(), "k".to_string())]);
        assert_eq!(service_kinds("exa"), ["webSearch", "webFetch"]);
        assert!(service_config("exa", "tts").is_none());
    }

    #[test]
    fn search_plan_uses_config_auth_header() {
        let plan =
            build_service_request("brave-search", "webSearch", &json!({"apiKey": "k"})).unwrap();
        assert_eq!(plan.method, "GET");
        assert_eq!(plan.url, "https://api.search.brave.com/res/v1");
        assert_eq!(
            plan.headers,
            [("x-subscription-token".to_string(), "k".to_string())]
        );
    }

    #[test]
    fn systemone_plan_joins_saved_host_with_path() {
        let plan = build_service_request(
            "nace",
            "systemone",
            &json!({"apiKey": "k",
                    "providerSpecificData": {"baseUrl": "https://console.nace.ai"}}),
        )
        .unwrap();
        assert_eq!(plan.url, "https://console.nace.ai/v1/systemone");
        assert_eq!(
            plan.headers,
            [("Authorization".to_string(), "Bearer k".to_string())]
        );
        let plan = build_service_request("v1m", "systemone", &json!({"apiKey": "k"})).unwrap();
        assert!(plan.url.contains("systemone"), "{}", plan.url);
    }

    #[test]
    fn no_auth_and_executor_driven_and_signing_cases() {
        let plan = build_service_request("searxng", "webSearch", &json!({})).unwrap();
        assert_eq!(plan.url, "http://localhost:8888/search");
        assert!(plan.headers.is_empty());
        // veoaifree-web videoConfig is {executorDriven: true} — no URL.
        let err =
            build_service_request("veoaifree-web", "video", &json!({"apiKey": "k"})).unwrap_err();
        assert!(err.contains("executor-driven"), "{err}");
        // aws-polly ttsConfig authHeader is aws-sigv4.
        let err = build_service_request("aws-polly", "tts", &json!({"apiKey": "k"})).unwrap_err();
        assert!(err.contains("aws-sigv4"), "{err}");
    }
}
