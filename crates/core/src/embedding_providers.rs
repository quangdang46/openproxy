#![forbid(unsafe_code)]

//! Embedding-provider helpers — `bearerAuth` + adapter dispatch.
//!
//! Real-Rust port of the pure exports of 9router
//! `open-sse/handlers/embeddingProviders/`, migrated off the
//! `js/9router/open-sse/handlers/embeddingProviders/_base.js` and
//! `index.js` (the JS `getEmbeddingAdapter` wrapper stays — see below).
//!
//! - [`bearer_auth`] — `bearerAuth` (`_base.js:2`):
//!   `{ "Authorization": `Bearer ${creds.apiKey || creds.accessToken}` }`.
//! - [`get_embedding_adapter`] — the `ADAPTERS[provider]` dispatch of
//!   `index.js:11-35`, returned as the typed [`EmbeddingAdapter`] enum
//!   instead of the JS adapter objects (whose `buildUrl`/`buildHeaders`/
//!   `buildBody`/`normalize` methods depend on other units' module state
//!
//! API boundary: credential fields are `Option<serde_json::Value>`
//! because JS `apiKey || accessToken` + template `ToString` accept any
//! JSON value; the provider argument is `&str` (real callers pass
//! provider ids).
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`bearer_auth` returns the header *value*.** JS returns
//!   `{"Authorization": "Bearer …"}`; callers wrap it in the header
//!   name. `null`/`undefined` creds throw `TypeError` in JS —
//!   unrepresentable in `&BearerCredentials` (primitive non-object creds
//!   collapse to both-`None`, which yields the same `"Bearer
//!   undefined"` as `{}`).
//! - **`get_embedding_adapter` returns an enum, not callable adapter
//!   objects.** The JS objects' methods stay JS-side; the enum names
//!   which adapter the dispatch selects. Keys that hit
//!   `Object.prototype` members in JS (`"__proto__"` → `Object.prototype`,
//!   `"constructor"`/`"toString"`/… → `$function` markers) are **not
//!   adapters** — the typed API returns `None` for them
//!   (`INTENTIONAL_CHANGE`: unreachable for real provider ids).
//! - **`provider` must be a string.** Non-string JS inputs can still
//!   dispatch (e.g. `String` objects, `$utf16` markers) or throw
//!   (`provider?.startsWith is not a function` for objects with a
//!   non-callable `startsWith` prop) — unrepresentable in `&str`.
//! - **Wire markers** (`$utf16`, `$num`, …) are unrepresentable in plain
//!   `serde_json::Value` fields used by the typed API.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! JS→Rust transition (`bearerAuth` is the only export the JS wrapper
//! delegates today). Slated for deletion — see `Cargo.toml`.

use serde_json::Value;

/// `OPENAI_COMPAT_PROVIDERS` (`index.js:11-19`) — each maps to
/// `createOpenAIEmbeddingAdapter(id)`.
const OPENAI_COMPAT_PROVIDERS: &[&str] = &[
    "openai",
    "openrouter",
    "mistral",
    "voyage-ai",
    "fireworks",
    "together",
    "nebius",
    "nvidia",
    "jina-ai",
    "vercel-ai-gateway",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbeddingAdapter {
    /// One of the 10 `OPENAI_COMPAT_PROVIDERS` ids — carries the provider
    /// id (`createOpenAIEmbeddingAdapter(id)`).
    OpenAiCompatible(String),
    /// `"gemini"` or `"google_ai_studio"` → the gemini adapter.
    Gemini,
    /// `"github"` → the github adapter.
    Github,
    /// `"selfhosted-embedding"` → the selfhosted-embedding adapter.
    SelfHostedEmbedding,
    /// `"ollama-local"` → the ollama-local adapter.
    OllamaLocal,
    /// `"openai-compatible-*"` or `"custom-embedding-*"` prefix →
    /// `openaiCompatNode`.
    OpenAiCompatNode,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BearerCredentials {
    /// `creds.apiKey` — preferred when truthy.
    pub api_key: Option<Value>,
    /// `creds.accessToken` — fallback (returned verbatim even when falsy).
    pub access_token: Option<Value>,
}

/// JS truthiness for plain `serde_json::Value`.
fn js_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_none_or(|f| f == 0.0 || f.is_nan()),
        Value::String(s) => s.is_empty(),
        Value::Array(_) | Value::Object(_) => false,
    }
}

/// JS `ToString` for the template-literal context on plain JSON:
/// primitives verbatim, arrays comma-join (nullish → `""`), objects →
/// `"[object Object]"`.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Port of `bearerAuth` (`_base.js:2`).
///
/// Returns the `Authorization` header **value** — `"Bearer {token}"`.
/// `api_key` wins when truthy; otherwise `access_token` is used verbatim
/// (even when falsy, e.g. `null` → `"Bearer null"`). Both absent →
/// `"Bearer undefined"` (JS `undefined` → `"undefined"`).
pub fn bearer_auth(creds: &BearerCredentials) -> String {
    let chosen = match creds.api_key.as_ref() {
        Some(v) if !js_falsy(v) => Some(v),
        _ => creds.access_token.as_ref(),
    };
    // `undefined` (absent field) ToString's to "undefined".
    let token = chosen
        .map(js_to_string)
        .unwrap_or_else(|| "undefined".to_string());
    format!("Bearer {token}")
}

/// Port of `getEmbeddingAdapter` (`index.js:29`) — the dispatch, as a
/// typed enum.
///
/// Order: exact `ADAPTERS` own-key match first (case-sensitive), then
/// the `openai-compatible-`/`custom-embedding-` prefix check →
/// [`EmbeddingAdapter::OpenAiCompatNode`], else `None`.
pub fn get_embedding_adapter(provider: &str) -> Option<EmbeddingAdapter> {
    if OPENAI_COMPAT_PROVIDERS.contains(&provider) {
        return Some(EmbeddingAdapter::OpenAiCompatible(provider.to_string()));
    }
    match provider {
        "gemini" | "google_ai_studio" => return Some(EmbeddingAdapter::Gemini),
        "github" => return Some(EmbeddingAdapter::Github),
        "selfhosted-embedding" => return Some(EmbeddingAdapter::SelfHostedEmbedding),
        "ollama-local" => return Some(EmbeddingAdapter::OllamaLocal),
        _ => {}
    }
    if provider.starts_with("openai-compatible-") || provider.starts_with("custom-embedding-") {
        return Some(EmbeddingAdapter::OpenAiCompatNode);
    }
    None
}
