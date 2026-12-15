#![forbid(unsafe_code)]

//! Live per-provider model catalog resolvers — port of the oracle
//! `LIVE_MODEL_RESOLVERS` table
//! and the `resolve*Models` fetch halves it delegates to
//! (`open-sse/services/{kiro,qoder,kimchi,copilot,clinepass,grokCli,
//! cursor,commandcode}Models.js`, `open-sse/shared/zedAuth.js:
//! resolveZedModels`).
//!
//! Each resolver fetches the provider's live catalog with the
//! connection's credentials, parses it with the already-ported pure
//! parsers where they exist (`kimchi_models::normalize_kimchi_model`,
//! `grok_cli_models::parse_grok_cli_models`,
//! `cursor_models::parse_cursor_usable_models_bytes`,
//! `qoder_models::routable_qoder_models`, `zed_auth::map_zed_model`)
//! or a faithful local parser where the oracle parser was a separate
//! N-API crate that never landed in this workspace (Copilot
//! `expandCatalog`, CommandCode `parseCommandCodeModels` — behavior
//! per `docs/behavioral-spec/04-core-engine/{copilot,commandcode}-
//! models.md`), and returns [`LiveModel`] rows.
//!
//! ## Capability shape (coordinator wiring)
//!
//! The server's `v1_model_entry(..., live_caps: Option<&Value>)`
//! (`crates/server/src/models_routes.rs`) takes the oracle
//! `liveCapabilitiesById` value verbatim: the per-model `capabilities`
//! object a resolver emitted, which wins over service-kind and table
//! capabilities (route.js:596-598), with `contextWindow`/`maxOutput`
//! filled from the table when absent. [`LiveModelCaps`] mirrors that
//! object's fields; [`LiveModel::live_caps_value`] /
//! [`LiveCatalog::caps_by_id`] produce the exact `Value` to pass as
//! `live_caps` (per model id). Oracle-faithful emission:
//!
//! - kiro: `{thinking, agentic}` per synthetic variant;
//! - kimchi: `{vision, reasoning, contextWindow?, maxOutput?,
//!   upstreamProvider?}` from `normalizeKimchiModel`;
//! - zed: `{tools: true}` only when `supportsTools` (route.js maps
//!   it), otherwise no live caps;
//! - grok-cli: the upstream item's own `capabilities` object when the
//!   catalog carries one (`parseGrokCliModels` spreads the item);
//! - qoder/qoder-cn, github, clinepass, cline, cursor, commandcode:
//!   the oracle resolvers return `{id, name}` only (route.js even
//!   strips qoder/commandcode rows to `{id, name}`), so
//!   `capabilities` is `None` and the table capabilities apply —
//!   exactly as in the oracle. Their live context/output limits and
//!   vision/reasoning flags are still exposed on
//!   [`LiveModel::context_length`] / [`LiveModel::max_output_tokens`]
//!   / [`LiveModel::raw`] for callers that want them; folding them
//!   into `live_caps` would diverge from oracle precedence (a partial
//!   live-caps object replaces the full table record).
//!
//! ## Caching / failure semantics
//!
//! [`LiveModelResolver`] caches per credential (oracle cache-key
//! seeds, sha256-hashed; raw tokens are never stored) with the oracle
//! TTL per provider (kiro/github/kimchi/cursor 5 min, qoder/zed 1 h;
//! cline/clinepass/grok-cli/commandcode have no oracle cache and get
//! 5 min here). On fetch failure an expired entry is returned with
//! `stale: true` (stale-on-failure); with no entry the honest
//! [`LiveModelsError`] is returned — never fabricated caps — so the
//! caller falls back to the static catalog like the oracle's `null`.
//! An upstream success with zero models is
//! [`LiveModelsError::Empty`] for the same reason (oracle: `null`).
//!
//! Not replicated: the oracle 401/403 token-refresh-and-retry inside
//! the kiro/github/grok-cli resolvers — credential refresh lives in
//! the server's token-refresh layer, not this crate. A stale token
//! surfaces as [`LiveModelsError::Http`] with status 401/403; the
//! coordinator can refresh, update the credentials, and retry with
//! `force_refresh`. Proxy options (`proxyAwareFetch`) are likewise
//! the caller's transport concern; pass a preconfigured client via
//! [`LiveModelResolver::with_client`].

use crate::grok_tls_client::read_wreq_body_capped;
use openproxy_core::upstream_body::{MAX_UPSTREAM_BODY_BYTES, read_body_capped};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Providers with a live resolver (oracle `LIVE_MODEL_RESOLVERS` keys).
pub const LIVE_MODEL_PROVIDERS: &[&str] = &[
    "kiro",
    "qoder",
    "qoder-cn",
    "kimchi",
    "github",
    "clinepass",
    "cline",
    "grok-cli",
    "cursor",
    "zed",
    "commandcode",
];

/// Per-model live capabilities — mirror of the oracle `capabilities`
/// object the server passes as `live_caps: Option<&Value>` to
/// `v1_model_entry`. `None` fields are absent keys (partial caps are
/// the norm; the server fills token limits from the static table).
/// Unknown oracle keys ride in `extra` verbatim.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveModelCaps {
    pub vision: Option<bool>,
    pub pdf: Option<bool>,
    pub audio_input: Option<bool>,
    pub video_input: Option<bool>,
    pub image_output: Option<bool>,
    pub audio_output: Option<bool>,
    pub search: Option<bool>,
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    /// Kiro variant flags (`kiroModels.js:buildVariants`).
    pub thinking: Option<bool>,
    pub agentic: Option<bool>,
    pub context_window: Option<Value>,
    pub max_output: Option<Value>,
    pub upstream_provider: Option<String>,
    pub extra: Map<String, Value>,
}

impl LiveModelCaps {
    /// Parse an oracle `capabilities` object. Non-object → `None`.
    pub fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let mut caps = LiveModelCaps::default();
        for (k, val) in obj {
            match k.as_str() {
                "vision" => caps.vision = val.as_bool(),
                "pdf" => caps.pdf = val.as_bool(),
                "audioInput" => caps.audio_input = val.as_bool(),
                "videoInput" => caps.video_input = val.as_bool(),
                "imageOutput" => caps.image_output = val.as_bool(),
                "audioOutput" => caps.audio_output = val.as_bool(),
                "search" => caps.search = val.as_bool(),
                "tools" => caps.tools = val.as_bool(),
                "reasoning" => caps.reasoning = val.as_bool(),
                "thinking" => caps.thinking = val.as_bool(),
                "agentic" => caps.agentic = val.as_bool(),
                "contextWindow" => caps.context_window = Some(val.clone()),
                "maxOutput" => caps.max_output = Some(val.clone()),
                "upstreamProvider" => {
                    caps.upstream_provider = val.as_str().map(str::to_string);
                    if caps.upstream_provider.is_none() {
                        caps.extra.insert(k.clone(), val.clone());
                    }
                }
                _ => {
                    caps.extra.insert(k.clone(), val.clone());
                }
            }
            // A known boolean key with a non-boolean value keeps its
            // raw value in `extra` rather than being dropped.
            let known_bool = matches!(
                k.as_str(),
                "vision"
                    | "pdf"
                    | "audioInput"
                    | "videoInput"
                    | "imageOutput"
                    | "audioOutput"
                    | "search"
                    | "tools"
                    | "reasoning"
                    | "thinking"
                    | "agentic"
            );
            if known_bool && !val.is_boolean() {
                caps.extra.insert(k.clone(), val.clone());
            }
        }
        Some(caps)
    }

    /// The exact JSON object to pass as the server's `live_caps`.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        let mut put_bool = |k: &str, v: Option<bool>| {
            if let Some(b) = v {
                m.insert(k.into(), Value::Bool(b));
            }
        };
        put_bool("vision", self.vision);
        put_bool("pdf", self.pdf);
        put_bool("audioInput", self.audio_input);
        put_bool("videoInput", self.video_input);
        put_bool("imageOutput", self.image_output);
        put_bool("audioOutput", self.audio_output);
        put_bool("search", self.search);
        put_bool("tools", self.tools);
        put_bool("reasoning", self.reasoning);
        put_bool("thinking", self.thinking);
        put_bool("agentic", self.agentic);
        if let Some(v) = &self.context_window {
            m.insert("contextWindow".into(), v.clone());
        }
        if let Some(v) = &self.max_output {
            m.insert("maxOutput".into(), v.clone());
        }
        if let Some(s) = &self.upstream_provider {
            m.insert("upstreamProvider".into(), Value::String(s.clone()));
        }
        for (k, v) in &self.extra {
            m.entry(k.clone()).or_insert_with(|| v.clone());
        }
        Value::Object(m)
    }
}

/// One live catalog row (oracle `{id, name, kind?, capabilities?,
/// contextLength?, maxOutputTokens?, ...}`).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveModel {
    pub id: String,
    pub name: String,
    /// Service kind when the resolver emits one (kimchi
    /// `llm`/`imageToText`); route.js `liveModelKindById`.
    pub kind: Option<String>,
    /// Oracle live caps; `None` = route.js has no `liveCapabilitiesById`
    /// entry for this model (table caps apply).
    pub capabilities: Option<LiveModelCaps>,
    pub context_length: Option<Value>,
    pub max_output_tokens: Option<Value>,
    /// The resolver's normalized row / upstream item, verbatim, for
    /// fields not lifted above (qoder `isVL`, cursor picker flags, …).
    pub raw: Value,
}

impl LiveModel {
    fn new(id: String, name: String, raw: Value) -> Self {
        LiveModel {
            id,
            name,
            kind: None,
            capabilities: None,
            context_length: None,
            max_output_tokens: None,
            raw,
        }
    }

    /// `Some(caps)` value for `v1_model_entry`'s `live_caps` argument.
    pub fn live_caps_value(&self) -> Option<Value> {
        self.capabilities.as_ref().map(LiveModelCaps::to_value)
    }
}

/// A resolved live catalog for one connection.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveCatalog {
    pub provider: String,
    pub models: Vec<LiveModel>,
    pub fetched_at_ms: i64,
    /// True when served from an expired cache entry after a failed
    /// refresh (stale-on-failure).
    pub stale: bool,
}

impl LiveCatalog {
    pub fn model_ids(&self) -> Vec<&str> {
        self.models.iter().map(|m| m.id.as_str()).collect()
    }

    /// model id → `live_caps` value, only for models carrying live
    /// caps (oracle `liveCapabilitiesById`).
    pub fn caps_by_id(&self) -> HashMap<String, Value> {
        self.models
            .iter()
            .filter_map(|m| m.live_caps_value().map(|c| (m.id.clone(), c)))
            .collect()
    }
}

/// Connection credentials in the oracle record shape
/// (`{provider, accessToken, apiKey, refreshToken, email,
/// displayName, providerSpecificData}`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveModelCredentials {
    pub provider: String,
    pub access_token: Option<String>,
    pub api_key: Option<String>,
    pub refresh_token: Option<String>,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub provider_specific_data: Value,
}

impl LiveModelCredentials {
    /// Build from a stored connection record (the shape route.js
    /// hands each resolver). Non-string credential fields are treated
    /// as absent, matching the oracle's truthiness checks.
    pub fn from_connection(conn: &Value) -> Self {
        let s = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        LiveModelCredentials {
            provider: s(conn, "provider").unwrap_or_default(),
            access_token: s(conn, "accessToken"),
            api_key: s(conn, "apiKey"),
            refresh_token: s(conn, "refreshToken"),
            email: s(conn, "email"),
            display_name: s(conn, "displayName"),
            provider_specific_data: conn
                .get("providerSpecificData")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new())),
        }
    }

    fn psd_str(&self, key: &str) -> Option<String> {
        self.provider_specific_data
            .get(key)
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    }
}

/// Resolver options.
#[derive(Debug, Clone, Default)]
pub struct LiveModelsOptions {
    /// Bypass a fresh cache entry. A failed
    /// forced refresh still serves the stale entry when one exists.
    pub force_refresh: bool,
    /// Origin override (`scheme://host[:port]`) replacing the oracle
    /// endpoint origin while preserving path+query — for loopback
    /// mock upstreams in tests and self-hosted gateways. `None` =
    /// oracle endpoints. Also folded into the cache key.
    pub base_url_override: Option<String>,
    /// Per-request timeout override; `None` = oracle timeout per
    /// provider (5–30 s; 15 s where the oracle sets none).
    pub timeout: Option<Duration>,
}

/// Honest resolver failure — the caller falls back to the static
/// catalog. No variant carries fabricated models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveModelsError {
    /// Provider id has no live resolver.
    UnsupportedProvider(String),
    /// Required credential field absent (oracle early `null`).
    MissingCredentials(String),
    /// Upstream answered non-2xx. 401/403 = stale token; refresh and
    /// retry with `force_refresh` (see module docs).
    Http {
        provider: String,
        status: u16,
        body: String,
    },
    /// Transport failure (DNS/TLS/timeout/connection).
    Transport(String),
    /// Upstream answered 2xx with an unusable body.
    Parse(String),
    /// Upstream success but zero models.
    Empty(String),
}

impl std::fmt::Display for LiveModelsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LiveModelsError::UnsupportedProvider(p) => {
                write!(f, "no live model resolver for provider {p}")
            }
            LiveModelsError::MissingCredentials(m) => write!(f, "missing credentials: {m}"),
            LiveModelsError::Http {
                provider,
                status,
                body,
            } => write!(f, "{provider} live models HTTP {status}: {body}"),
            LiveModelsError::Transport(m) => write!(f, "live models transport: {m}"),
            LiveModelsError::Parse(m) => write!(f, "live models parse: {m}"),
            LiveModelsError::Empty(p) => write!(f, "{p} live catalog returned no models"),
        }
    }
}

impl std::error::Error for LiveModelsError {}

type LiveResult<T> = Result<T, LiveModelsError>;

fn now_ms() -> i64 {
    crate::entropy::now_ms() as i64
}

fn sha256_hex(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Replace `url`'s origin with `base` (path+query preserved).
fn rewrite_origin(url: &str, base: Option<&str>) -> String {
    let Some(base) = base else {
        return url.to_string();
    };
    let base = base.trim_end_matches('/');
    match url.find("://") {
        Some(i) => match url[i + 3..].find('/') {
            Some(j) => format!("{base}{}", &url[i + 3 + j..]),
            None => base.to_string(),
        },
        None => url.to_string(),
    }
}

struct CacheEntry {
    expires_at_ms: i64,
    catalog: LiveCatalog,
}

/// Live catalog resolver with per-credential TTL cache +
/// stale-on-failure. Hold one in server state and reuse it; the
/// cache is interior-mutable and `Send + Sync`.
pub struct LiveModelResolver {
    client: reqwest::Client,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl Default for LiveModelResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveModelResolver {
    pub fn new() -> Self {
        LiveModelResolver {
            client: reqwest::Client::new(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Resolver over a caller-configured client (proxy/TLS policy).
    /// Cursor still uses its own HTTP/2-capable client (see
    /// `fetch_cursor`).
    pub fn with_client(client: reqwest::Client) -> Self {
        LiveModelResolver {
            client,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn clear_cache(&self) {
        self.cache.lock().expect("live models cache").clear();
    }

    /// Resolve the live catalog for one connection. Dispatches on
    /// `creds.provider`.
    pub async fn resolve(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<LiveCatalog> {
        let provider = creds.provider.as_str();
        if !LIVE_MODEL_PROVIDERS.contains(&provider) {
            return Err(LiveModelsError::UnsupportedProvider(provider.to_string()));
        }
        let key = cache_key(creds, options);
        if !options.force_refresh
            && let Some(entry) = self.cache.lock().expect("live models cache").get(&key)
            && entry.expires_at_ms > now_ms()
        {
            return Ok(entry.catalog.clone());
        }
        match self.fetch(creds, options).await {
            Ok(models) if !models.is_empty() => {
                let catalog = LiveCatalog {
                    provider: provider.to_string(),
                    models,
                    fetched_at_ms: now_ms(),
                    stale: false,
                };
                self.cache.lock().expect("live models cache").insert(
                    key,
                    CacheEntry {
                        expires_at_ms: now_ms() + ttl_ms(provider),
                        catalog: catalog.clone(),
                    },
                );
                Ok(catalog)
            }
            Ok(_) => self.stale_or(&key, LiveModelsError::Empty(provider.to_string())),
            Err(e) => self.stale_or(&key, e),
        }
    }

    /// Stale-on-failure: an expired cache entry beats an error.
    fn stale_or(&self, key: &str, err: LiveModelsError) -> LiveResult<LiveCatalog> {
        if let Some(entry) = self.cache.lock().expect("live models cache").get(key) {
            let mut catalog = entry.catalog.clone();
            catalog.stale = true;
            return Ok(catalog);
        }
        Err(err)
    }

    async fn fetch(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        match creds.provider.as_str() {
            "kiro" => self.fetch_kiro(creds, options).await,
            "qoder" | "qoder-cn" => self.fetch_qoder(creds, options).await,
            "kimchi" => self.fetch_kimchi(creds, options).await,
            "github" => self.fetch_github(creds, options).await,
            "clinepass" => self.fetch_cline(creds, options, true).await,
            "cline" => self.fetch_cline(creds, options, false).await,
            "grok-cli" => self.fetch_grok_cli(creds, options).await,
            "cursor" => self.fetch_cursor(creds, options).await,
            "zed" => self.fetch_zed(creds, options).await,
            "commandcode" => self.fetch_commandcode(options).await,
            other => Err(LiveModelsError::UnsupportedProvider(other.to_string())),
        }
    }

    /// GET JSON with oracle-style non-2xx error (status + body head).
    async fn get_json(
        &self,
        provider: &str,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> LiveResult<Value> {
        let (status, body) = self
            .request(provider, "GET", url, headers, None, timeout)
            .await?;
        parse_json_body(provider, status, &body)
    }

    async fn request(
        &self,
        provider: &str,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> LiveResult<(u16, Vec<u8>)> {
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| LiveModelsError::Transport(e.to_string()))?;
        let mut req = self.client.request(method, url).timeout(timeout);
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| LiveModelsError::Transport(format!("{provider}: {e}")))?;
        let status = resp.status().as_u16();
        let bytes = read_body_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| LiveModelsError::Transport(format!("{provider}: {e}")))?;
        Ok((status, bytes.to_vec()))
    }
}

fn parse_json_body(provider: &str, status: u16, body: &[u8]) -> LiveResult<Value> {
    if !(200..300).contains(&status) {
        return Err(LiveModelsError::Http {
            provider: provider.to_string(),
            status,
            body: String::from_utf8_lossy(body).chars().take(200).collect(),
        });
    }
    serde_json::from_slice(body)
        .map_err(|e| LiveModelsError::Parse(format!("{provider}: invalid JSON: {e}")))
}

fn ttl_ms(provider: &str) -> i64 {
    match provider {
        // Oracle CACHE_TTL_MS: qoder/zed 1 h, kiro/github/kimchi/
        // cursor 5 min. cline/clinepass/grok-cli/commandcode have no
        // oracle cache; 5 min here (documented divergence).
        "qoder" | "qoder-cn" | "zed" => 60 * 60 * 1000,
        _ => 5 * 60 * 1000,
    }
}

fn timeout_for(provider: &str, options: &LiveModelsOptions) -> Duration {
    if let Some(t) = options.timeout {
        return t;
    }
    // Oracle FETCH_TIMEOUT_MS per resolver; grok-cli/commandcode/zed
    // set none — 15 s resolver default.
    Duration::from_millis(match provider {
        "kiro" => 30_000,
        "kimchi" => 20_000,
        "qoder" | "qoder-cn" => 15_000,
        "github" | "cursor" => 10_000,
        "cline" | "clinepass" => 5_000,
        _ => 15_000,
    })
}

/// Oracle cache-key seeds per provider, sha256-hashed (raw tokens
/// never stored), plus the origin override so mock/self-hosted
/// catalogs never collide with oracle-endpoint entries.
fn cache_key(creds: &LiveModelCredentials, options: &LiveModelsOptions) -> String {
    let psd = |k: &str| creds.psd_str(k).unwrap_or_default();
    let seed = match creds.provider.as_str() {
        "kiro" => first_nonempty(&[
            psd("profileArn"),
            psd("clientId"),
            creds.refresh_token.clone().unwrap_or_default(),
            creds.access_token.clone().unwrap_or_default(),
        ]),
        "qoder" | "qoder-cn" => first_nonempty(&[
            psd("userId"),
            creds.refresh_token.clone().unwrap_or_default(),
            creds.access_token.clone().unwrap_or_default(),
            creds.api_key.clone().unwrap_or_default(),
        ]),
        "kimchi" => first_nonempty(&[
            psd("userId"),
            psd("username"),
            creds.refresh_token.clone().unwrap_or_default(),
            creds.access_token.clone().unwrap_or_default(),
            creds.api_key.clone().unwrap_or_default(),
        ]),
        "github" => first_nonempty(&[
            psd("copilotToken"),
            creds.access_token.clone().unwrap_or_default(),
        ]),
        "cursor" => format!(
            "{}:{}",
            psd("machineId"),
            creds.access_token.clone().unwrap_or_default()
        ),
        "zed" => format!(
            "{}:{}",
            psd("userId"),
            creds.access_token.clone().unwrap_or_default()
        ),
        "commandcode" => "public".to_string(),
        _ => first_nonempty(&[
            creds.access_token.clone().unwrap_or_default(),
            creds.api_key.clone().unwrap_or_default(),
        ]),
    };
    let origin = options.base_url_override.as_deref().unwrap_or("");
    sha256_hex(&format!("{}:{origin}:{seed}", creds.provider))
}

fn first_nonempty(candidates: &[String]) -> String {
    candidates
        .iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "anonymous".to_string())
}

fn bearer(token: &str) -> (String, String) {
    ("Authorization".into(), format!("Bearer {token}"))
}

fn header(k: &str, v: &str) -> (String, String) {
    (k.into(), v.into())
}

/// JS truthiness for plain JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `Number(v)` for plain JSON (subset: number/string/bool/null).
fn js_number(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(f64::NAN),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Null) => 0.0,
        _ => f64::NAN,
    }
}

fn js_num_value(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Parsers (pure; oracle-faithful). Each takes the upstream JSON body
// (or raw array where noted) and returns live rows.
// ---------------------------------------------------------------------------

/// Kiro `ListAvailableModels` body → synthetic variants
/// (`kiroModels.js:buildVariants` + expansion loop): base,
/// `-thinking`, and (except `auto`) `-agentic`,
/// `-thinking-agentic`, each with `{thinking, agentic}` caps and
/// `contextLength = Number(tokenLimits.maxInputTokens) || 200000`.
pub fn parse_kiro_models(body: &Value) -> Vec<LiveModel> {
    let raw = body
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for m in &raw {
        if !m.is_object() {
            continue;
        }
        let Some(upstream) = str_field(m, "modelId").or_else(|| str_field(m, "id")) else {
            continue;
        };
        let display = kiro_display_name(m, &upstream);
        let ctx = {
            let n = js_number(m.get("tokenLimits").and_then(|t| t.get("maxInputTokens")));
            if n == 0.0 || n.is_nan() { 200_000.0 } else { n }
        };
        let safe = strip_kiro_suffixes(&upstream);
        let is_auto = safe == "auto";
        let mut variants: Vec<(String, String, bool, bool)> = vec![
            (safe.clone(), display.clone(), false, false),
            (
                format!("{safe}-thinking"),
                format!("{display} (Thinking)"),
                true,
                false,
            ),
        ];
        if !is_auto {
            variants.push((
                format!("{safe}-agentic"),
                format!("{display} (Agentic)"),
                false,
                true,
            ));
            variants.push((
                format!("{safe}-thinking-agentic"),
                format!("{display} (Thinking + Agentic)"),
                true,
                true,
            ));
        }
        for (id, name, thinking, agentic) in variants {
            let mut model = LiveModel::new(
                id.clone(),
                name.clone(),
                json!({
                    "id": id,
                    "name": name,
                    "capabilities": {"thinking": thinking, "agentic": agentic},
                    "contextLength": js_num_value(ctx),
                    "rateMultiplier": rate_multiplier_value(m),
                    "upstreamModelId": upstream,
                    "description": m.get("description").cloned().unwrap_or_else(|| json!("")),
                }),
            );
            model.capabilities = Some(LiveModelCaps {
                thinking: Some(thinking),
                agentic: Some(agentic),
                ..Default::default()
            });
            model.context_length = Some(js_num_value(ctx));
            out.push(model);
        }
    }
    out
}

fn rate_multiplier_value(m: &Value) -> Value {
    let r = js_number(m.get("rateMultiplier"));
    if r.is_finite() {
        js_num_value(r)
    } else {
        json!(1.0)
    }
}

fn strip_kiro_suffixes(id: &str) -> String {
    let mut out = id;
    if let Some(s) = out.strip_suffix("-agentic") {
        out = s;
    }
    if let Some(s) = out.strip_suffix("-thinking") {
        out = s;
    }
    out.to_string()
}

fn kiro_display_name(m: &Value, upstream: &str) -> String {
    // formatDisplayName(modelName, modelId, rateMultiplier)
    let base = str_field(m, "modelName")
        .unwrap_or_else(|| upstream.to_string())
        .trim()
        .to_string();
    let base = if base.is_empty() {
        "Kiro".to_string()
    } else {
        base
    };
    let rate = js_number(m.get("rateMultiplier"));
    if !rate.is_finite() || (rate - 1.0).abs() < 1e-9 || rate <= 0.0 {
        format!("Kiro {base}")
    } else {
        format!("Kiro {base} ({:.1}x credit)", rate)
    }
}

/// Qoder `/algo/api/v2/model/list` body → routable rows
/// (`qoderModels.js:fetchQoderCatalogRaw` + `routableQoderModels`,
/// the latter via the ported `qoder_models` module: static
/// smodel/cmodel fallbacks, visible + `enable:false` hidden keys).
/// Caps are `None` (oracle route strips to `{id, name}`); context /
/// `isVL` / `isReasoning` ride in `raw` + `context_length`.
pub fn parse_qoder_models(body: &Value) -> Vec<LiveModel> {
    let chat = body
        .get("chat")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut models: Vec<Value> = Vec::new();
    let mut raw_configs = Map::new();
    for entry in &chat {
        if !entry.is_object() {
            continue;
        }
        let Some(key) = str_field(entry, "key") else {
            continue;
        };
        raw_configs.insert(key.clone(), entry.clone());
        let display = str_field(entry, "display_name").unwrap_or_else(|| key.clone());
        let ctx = {
            let n = js_number(entry.get("max_input_tokens"));
            if n == 0.0 || n.is_nan() { 131_072.0 } else { n }
        };
        let max_out = {
            let n = js_number(entry.get("max_output_tokens"));
            if n.is_nan() { 0.0 } else { n }
        };
        models.push(json!({
            "id": key,
            "name": display,
            "contextLength": js_num_value(ctx),
            "isVL": entry.get("is_vl").is_some_and(js_truthy),
            "isReasoning": entry.get("is_reasoning").is_some_and(js_truthy),
            "maxOutputTokens": js_num_value(max_out),
            "description": entry.get("description").cloned().unwrap_or_else(|| json!("")),
        }));
    }
    let catalog = crate::qoder_models::QoderCatalog {
        models: Some(&models),
        raw_configs: Some(crate::qoder_models::RawConfigs::Map(&raw_configs)),
    };
    let routable = crate::qoder_models::routable_qoder_models(Some(&catalog)).unwrap_or_default();
    let by_id: HashMap<String, Value> = models
        .iter()
        .filter_map(|m| str_field(m, "id").map(|id| (id, m.clone())))
        .collect();
    routable
        .into_iter()
        .filter_map(|r| {
            let id = r.id.as_str()?.to_string();
            let name = r
                .name
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| id.clone());
            let raw = by_id
                .get(&id)
                .cloned()
                .unwrap_or_else(|| json!({"id": id, "name": name, "hidden": r.hidden}));
            let mut model = LiveModel::new(id, name, raw.clone());
            model.context_length = raw.get("contextLength").cloned();
            model.max_output_tokens = raw
                .get("maxOutputTokens")
                .filter(|v| js_number(Some(v)) > 0.0)
                .cloned();
            Some(model)
        })
        .collect()
}

/// Kimchi `/v1/models/metadata` body → normalized rows via the
/// ported `normalize_kimchi_model` (caps + kind included).
pub fn parse_kimchi_models(body: &Value) -> Vec<LiveModel> {
    let raw = body
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    raw.iter()
        .filter_map(crate::kimchi_models::normalize_kimchi_model)
        .filter_map(|m| {
            let id = str_field(&m, "id")?;
            let name = str_field(&m, "name").unwrap_or_else(|| id.clone());
            let mut model = LiveModel::new(id, name, m.clone());
            model.kind = str_field(&m, "kind");
            model.capabilities = m.get("capabilities").and_then(LiveModelCaps::from_value);
            model.context_length = m.get("contextLength").cloned();
            model.max_output_tokens = m.get("maxOutputTokens").cloned();
            Some(model)
        })
        .collect()
}

/// Copilot `GET /models` body → chat-capable, policy-enabled rows
/// (`copilotModels.js:expandCatalog`, per behavioral spec: skip
/// non-objects, `capabilities.type !== "chat"`, truthy `policy` with
/// `state !== "enabled"`, falsy/duplicate ids; `{id, name: name||id}`).
pub fn parse_copilot_models(body: &Value) -> Vec<LiveModel> {
    let raw = body
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen: Vec<Value> = Vec::new();
    let mut out = Vec::new();
    for m in &raw {
        if !m.is_object() {
            continue;
        }
        if m.get("capabilities").and_then(|c| c.get("type")) != Some(&json!("chat")) {
            continue;
        }
        if let Some(policy) = m.get("policy")
            && js_truthy(policy)
            && policy.get("state") != Some(&json!("enabled"))
        {
            continue;
        }
        let Some(id_val) = m.get("id").filter(|v| js_truthy(v)) else {
            continue;
        };
        if seen.contains(id_val) {
            continue;
        }
        seen.push(id_val.clone());
        let Some(id) = id_val.as_str().map(str::to_string) else {
            continue;
        };
        let name = str_field(m, "name").unwrap_or_else(|| id.clone());
        out.push(LiveModel::new(id, name, m.clone()));
    }
    out
}

/// Cline/ClinePass `/api/v1/models` body (+ optional recommended-
/// models `free[]` rows for cline) → rows
/// clinepass keeps only `cline-pass/*`;
/// cline keeps all and merges free-tier rows first-writer-wins.
pub fn parse_cline_models(
    body: &Value,
    free_tier: Option<&Value>,
    clinepass_only: bool,
) -> Vec<LiveModel> {
    let raw: Vec<Value> = match body {
        Value::Array(a) => a.clone(),
        _ => body
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    };
    let mut out: Vec<LiveModel> = Vec::new();
    for m in &raw {
        let Some(id) = m.get("id").and_then(Value::as_str) else {
            continue;
        };
        if clinepass_only {
            if !id.starts_with("cline-pass/") {
                continue;
            }
        } else if id.trim().is_empty() {
            continue;
        }
        let name = str_field(m, "name").unwrap_or_else(|| id.to_string());
        out.push(LiveModel::new(id.to_string(), name, m.clone()));
    }
    if !clinepass_only
        && let Some(free) = free_tier
            .and_then(|v| v.get("free"))
            .and_then(Value::as_array)
    {
        for m in free {
            let Some(id) = m.get("id").and_then(Value::as_str) else {
                continue;
            };
            if id.trim().is_empty() || out.iter().any(|x| x.id == id) {
                continue;
            }
            let name = str_field(m, "name").unwrap_or_else(|| id.to_string());
            out.push(LiveModel::new(id.to_string(), name, m.clone()));
        }
    }
    out
}

/// Grok CLI `/v1/models` body → rows via the ported
/// `parse_grok_cli_models` (item spread preserved; an upstream
/// `capabilities` object becomes live caps, as route.js would read).
pub fn parse_grok_cli_live_models(body: &Value) -> Vec<LiveModel> {
    crate::grok_cli_models::parse_grok_cli_models(body)
        .into_iter()
        .filter_map(|m| {
            let id = str_field(&m, "id")?;
            let name = str_field(&m, "name").unwrap_or_else(|| id.clone());
            let mut model = LiveModel::new(id, name, m.clone());
            model.capabilities = m.get("capabilities").and_then(LiveModelCaps::from_value);
            model.context_length = m.get("contextLength").cloned();
            model.max_output_tokens = m.get("maxOutputTokens").cloned();
            Some(model)
        })
        .collect()
}

/// Cursor `GetUsableModels` protobuf payload → rows via the ported
/// parser, with picker flags (`defaultOn`/`supportsAgent`/…) merged
/// into `raw` (`cursorModels.js:mergeCursorModelFlags`).
pub fn parse_cursor_models(payload: &[u8]) -> Vec<LiveModel> {
    let usable = crate::cursor_models::parse_cursor_usable_models_bytes(payload);
    let available = crate::cursor_models::parse_cursor_available_models_bytes(payload);
    usable
        .into_iter()
        .map(|m| {
            let mut raw = json!({"id": m.id, "name": m.name});
            if let Some(flags) = available.iter().find(|a| a.id == m.id)
                && let (Value::Object(raw_map), Value::Object(flag_map)) =
                    (&mut raw, flags.to_value())
            {
                for (k, v) in flag_map {
                    raw_map.insert(k, v);
                }
            }
            LiveModel::new(m.id, m.name, raw)
        })
        .collect()
}

/// Zed `/models` body → enabled rows via the ported `map_zed_model`;
/// caps `{tools: true}` iff `supportsTools` (route.js mapping).
pub fn parse_zed_models(body: &Value) -> Vec<LiveModel> {
    let raw = body
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    raw.into_iter()
        .filter_map(|m| crate::zed_auth::map_zed_model(m).ok())
        .filter(|m| m.is_object() && !m.get("isDisabled").is_some_and(js_truthy))
        .filter_map(|m| {
            let id = str_field(&m, "id")?;
            let name = str_field(&m, "name").unwrap_or_else(|| id.clone());
            let mut model = LiveModel::new(id, name, m.clone());
            if m.get("supportsTools").is_some_and(js_truthy) {
                model.capabilities = Some(LiveModelCaps {
                    tools: Some(true),
                    ..Default::default()
                });
            }
            model.context_length = m.get("contextLength").filter(|v| v.is_number()).cloned();
            model.max_output_tokens = m.get("maxOutputTokens").filter(|v| v.is_number()).cloned();
            Some(model)
        })
        .collect()
}

/// CommandCode public catalog body → visible rows
/// (`commandcodeModels.js:parseCommandCodeModels`, per behavioral
/// spec: `data[]`, truthy id, `!hidden`, name
/// `display.label || name || id`, `isVL` from `inputModalities`,
/// `isReasoning` from non-empty `reasoningEfforts`). Caps `None`
/// (route.js strips to `{id, name}`).
pub fn parse_commandcode_models(body: &Value) -> Vec<LiveModel> {
    let raw = body
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for m in &raw {
        let Some(id_val) = m.get("id").filter(|v| js_truthy(v)) else {
            continue;
        };
        if m.get("hidden").is_some_and(js_truthy) {
            continue;
        }
        let Some(id) = id_val.as_str().map(str::to_string) else {
            continue;
        };
        let name = m
            .get("display")
            .and_then(|d| str_field(d, "label"))
            .or_else(|| str_field(m, "name"))
            .unwrap_or_else(|| id.clone());
        let is_vl = m
            .get("inputModalities")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("image")));
        let is_reasoning = m
            .get("reasoningEfforts")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let raw = json!({
            "id": id,
            "name": name,
            "description": m.get("display")
                .and_then(|d| d.get("description"))
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or(Value::Null),
            "contextLength": m.get("context_length").cloned().unwrap_or(Value::Null),
            "maxOutputTokens": m.get("maxOutputTokens").cloned().unwrap_or(Value::Null),
            "isVL": is_vl,
            "isReasoning": is_reasoning,
        });
        let mut model = LiveModel::new(id, name, raw.clone());
        model.context_length = raw.get("contextLength").filter(|v| v.is_number()).cloned();
        model.max_output_tokens = raw
            .get("maxOutputTokens")
            .filter(|v| v.is_number())
            .cloned();
        out.push(model);
    }
    out
}

// ---------------------------------------------------------------------------
// Fetchers (oracle endpoints/headers; see module docs for refresh /
// proxy divergences).
// ---------------------------------------------------------------------------

impl LiveModelResolver {
    async fn fetch_kiro(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let token = creds
            .access_token
            .clone()
            .ok_or_else(|| LiveModelsError::MissingCredentials("kiro accessToken".into()))?;
        let profile_arn = creds.psd_str("profileArn").unwrap_or_default();
        let region = profile_arn
            .split(':')
            .nth(3)
            .filter(|s| !s.is_empty())
            .unwrap_or("us-east-1");
        let mut url =
            format!("https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR");
        if !profile_arn.is_empty() {
            url.push_str(&format!("&profileArn={}", urlencoding(&profile_arn)));
        }
        let url = rewrite_origin(&url, options.base_url_override.as_deref());
        // Fingerprint headers (kiroModels.js:buildKiroFingerprintHeaders).
        let seed = first_nonempty(&[
            creds.psd_str("clientId").unwrap_or_default(),
            creds.refresh_token.clone().unwrap_or_default(),
            profile_arn.clone(),
            token.clone(),
        ]);
        let machine_id = sha256_hex(&seed);
        let headers = vec![
            header(
                "User-Agent",
                &format!(
                    "aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js \
                     md/nodejs#22.21.1 api/codewhispererruntime#1.0.0 m/N,E \
                     KiroIDE-0.10.32-{machine_id}"
                ),
            ),
            header(
                "x-amz-user-agent",
                &format!("aws-sdk-js/1.0.0 KiroIDE-0.10.32-{machine_id}"),
            ),
            header("x-amzn-kiro-agent-mode", "vibe"),
            header("x-amzn-codewhisperer-optout", "true"),
            header("amz-sdk-request", "attempt=1; max=1"),
            header("amz-sdk-invocation-id", &crate::entropy::random_uuid()),
            header("Accept", "application/json"),
            bearer(&token),
        ];
        let body = self
            .get_json("kiro", &url, &headers, timeout_for("kiro", options))
            .await?;
        Ok(parse_kiro_models(&body))
    }

    async fn fetch_qoder(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let provider = creds.provider.clone();
        let region = crate::qoder_constants::qoder_region_of(&json!(provider));
        let region_v = json!(region.as_str());
        let timeout = timeout_for(&provider, options);
        let base = options.base_url_override.as_deref();

        // PAT (pt-...) → job token exchange + userId lookup
        // (qoderModels.js:resolveQoderCredentials). Non-PAT passes
        // through; userId must already be in providerSpecificData.
        let raw_token = creds.api_key.clone().or_else(|| creds.access_token.clone());
        let (access_token, user_id) = match raw_token {
            Some(t) if crate::qoder_models::is_qoder_pat(&t) => {
                let exchange_url = rewrite_origin(
                    &crate::qoder_constants::qoder_job_token_exchange_url(&region_v),
                    base,
                );
                let headers = vec![
                    header("Content-Type", "application/json"),
                    header("Accept", "application/json"),
                    header("User-Agent", "qodercli/1.0.0"),
                    header("Cosy-Version", "1.0.0"),
                    header("Cosy-ClientType", "5"),
                ];
                let payload = json!({"personal_token": t}).to_string().into_bytes();
                let (status, body) = self
                    .request(
                        &provider,
                        "POST",
                        &exchange_url,
                        &headers,
                        Some(payload),
                        timeout,
                    )
                    .await?;
                let data = parse_json_body(&provider, status, &body)?;
                let job_token = str_field(&data, "token").ok_or_else(|| {
                    LiveModelsError::Parse("qoder PAT exchange returned no job token".into())
                })?;
                // userId for COSY signing; failure → stored userId.
                let userinfo_url = rewrite_origin(
                    &crate::qoder_constants::qoder_user_info_url(&region_v),
                    base,
                );
                let fetched_user = self
                    .get_json(
                        &provider,
                        &userinfo_url,
                        &[
                            bearer(&job_token),
                            header("Accept", "application/json"),
                            header("User-Agent", "qodercli/1.0.0"),
                        ],
                        timeout,
                    )
                    .await
                    .ok()
                    .and_then(|u| {
                        str_field(&u, "id")
                            .or_else(|| str_field(&u, "userId"))
                            .or_else(|| str_field(&u, "user_id"))
                    });
                let user_id = fetched_user
                    .or_else(|| creds.psd_str("userId"))
                    .unwrap_or_default();
                (job_token, user_id)
            }
            Some(t) => (t, creds.psd_str("userId").unwrap_or_default()),
            None => {
                return Err(LiveModelsError::MissingCredentials(
                    "qoder accessToken/apiKey".into(),
                ));
            }
        };
        if user_id.is_empty() {
            return Err(LiveModelsError::MissingCredentials(
                "qoder providerSpecificData.userId".into(),
            ));
        }

        // Inference base: jt- job tokens on intl must hit api2
        // (qoder_inference_base); the signed URL is the oracle URL,
        // the origin override only rewrites where it is sent.
        let creds_v = json!({
            "provider": provider,
            "accessToken": access_token,
            "apiKey": creds.api_key,
        });
        let inference = crate::qoder_constants::qoder_inference_base(&creds_v, Some(&region_v))
            .map_err(LiveModelsError::Parse)?;
        let oracle_url = format!("{inference}/algo/api/v2/model/list");
        let cosy_creds = json!({
            "userId": user_id,
            "authToken": access_token,
            "name": creds.display_name.clone().unwrap_or_default(),
            "email": creds.email.clone().unwrap_or_default(),
            "machineId": creds.psd_str("machineId").unwrap_or_default(),
        });
        let cosy = crate::qoder_cosy::build_cosy_headers(
            json!({"$buffer": []}),
            json!(oracle_url),
            cosy_creds,
            None,
        )
        .map_err(LiveModelsError::Parse)?;
        let mut headers = vec![
            header("Accept", "application/json"),
            header("Accept-Encoding", "identity"),
        ];
        if let Value::Object(map) = cosy {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    headers.push((k, s.to_string()));
                }
            }
        }
        let url = rewrite_origin(&oracle_url, base);
        let body = self.get_json(&provider, &url, &headers, timeout).await?;
        if body.get("chat").and_then(Value::as_array).is_none() {
            return Err(LiveModelsError::Parse(
                "qoder model list: missing chat array".into(),
            ));
        }
        Ok(parse_qoder_models(&body))
    }

    async fn fetch_kimchi(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let token = creds
            .access_token
            .clone()
            .or_else(|| creds.api_key.clone())
            .or_else(|| creds.psd_str("apiKey"))
            .ok_or_else(|| {
                LiveModelsError::MissingCredentials("kimchi accessToken/apiKey".into())
            })?;
        let endpoint = creds.psd_str("kimchiEndpoint");
        let url = crate::kimchi_models::build_kimchi_models_url(endpoint.as_deref());
        let url = rewrite_origin(&url, options.base_url_override.as_deref());
        let headers = vec![
            header("Accept", "application/json"),
            bearer(&token),
            header("User-Agent", "kimchi/0.1.40"),
        ];
        let body = self
            .get_json("kimchi", &url, &headers, timeout_for("kimchi", options))
            .await?;
        Ok(parse_kimchi_models(&body))
    }

    async fn fetch_github(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let token = creds
            .psd_str("copilotToken")
            .or_else(|| creds.access_token.clone())
            .ok_or_else(|| {
                LiveModelsError::MissingCredentials("github copilotToken/accessToken".into())
            })?;
        let url = rewrite_origin(
            "https://api.githubcopilot.com/models",
            options.base_url_override.as_deref(),
        );
        // copilotModels.js:buildHeaders (versions from registry/github.js).
        let headers = vec![
            bearer(&token),
            header("Content-Type", "application/json"),
            header("Copilot-Integration-Id", "vscode-chat"),
            header("editor-version", "vscode/1.110.0"),
            header("editor-plugin-version", "copilot-chat/0.38.0"),
            header("user-agent", "GitHubCopilotChat/0.38.0"),
            header("x-github-api-version", "2025-04-01"),
        ];
        let body = self
            .get_json("github", &url, &headers, timeout_for("github", options))
            .await?;
        Ok(parse_copilot_models(&body))
    }

    async fn fetch_cline(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
        clinepass_only: bool,
    ) -> LiveResult<Vec<LiveModel>> {
        let provider = if clinepass_only { "clinepass" } else { "cline" };
        let (token, is_api_key) = match (&creds.api_key, &creds.access_token) {
            (Some(k), _) => (k.clone(), true),
            (None, Some(t)) => (t.clone(), false),
            (None, None) => {
                return Err(LiveModelsError::MissingCredentials(format!(
                    "{provider} accessToken/apiKey"
                )));
            }
        };
        let timeout = timeout_for(provider, options);
        let base = options.base_url_override.as_deref();
        let url = rewrite_origin("https://api.cline.bot/api/v1/models", base);
        let headers = if is_api_key {
            vec![header("Accept", "application/json"), bearer(&token)]
        } else {
            cline_headers(&token)
        };
        let body = self.get_json(provider, &url, &headers, timeout).await?;
        // Free tier is additive: a dead feed never fails the catalog
        // (clinepassModels.js:fetchClineFreeTierModels).
        let free = if clinepass_only {
            None
        } else {
            let free_url = rewrite_origin(
                "https://api.cline.bot/api/v1/ai/cline/recommended-models",
                base,
            );
            self.get_json(
                provider,
                &free_url,
                &[header("Accept", "application/json")],
                timeout,
            )
            .await
            .ok()
        };
        Ok(parse_cline_models(&body, free.as_ref(), clinepass_only))
    }

    async fn fetch_grok_cli(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let token = creds
            .access_token
            .clone()
            .ok_or_else(|| LiveModelsError::MissingCredentials("grok-cli accessToken".into()))?;
        let url = rewrite_origin(
            "https://cli-chat-proxy.grok.com/v1/models",
            options.base_url_override.as_deref(),
        );
        // grokCliModels.js:buildHeaders (config/grokCli.js constants).
        let mut headers = vec![
            bearer(&token),
            header("Accept", "application/json"),
            header("User-Agent", "grok-shell/1.0.44 (linux; x86_64)"),
            header("x-xai-token-auth", "xai-grok-cli"),
            header("x-grok-client-version", "1.0.44"),
            header("x-grok-client-identifier", "grok-shell"),
            header("x-grok-client-mode", "headless"),
        ];
        if let Some(email) = creds.psd_str("email") {
            headers.push(header("x-email", &email));
        }
        if let Some(uid) = creds
            .psd_str("userId")
            .or_else(|| creds.psd_str("principalId"))
        {
            headers.push(header("x-userid", &uid));
        }
        let body = self
            .get_json("grok-cli", &url, &headers, timeout_for("grok-cli", options))
            .await?;
        Ok(parse_grok_cli_live_models(&body))
    }

    async fn fetch_cursor(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let token = creds
            .access_token
            .clone()
            .ok_or_else(|| LiveModelsError::MissingCredentials("cursor accessToken".into()))?;
        let machine_id = creds.psd_str("machineId").ok_or_else(|| {
            LiveModelsError::MissingCredentials("cursor providerSpecificData.machineId".into())
        })?;
        let url = rewrite_origin(
            "https://agent.api5.cursor.sh/agent.v1.AgentService/GetUsableModels",
            options.base_url_override.as_deref(),
        );
        let ghost = creds
            .provider_specific_data
            .get("ghostMode")
            .is_none_or(|v| *v != Value::Bool(false));
        let headers = cursor_headers(&token, &machine_id, ghost)?;
        // agent.api5.cursor.sh is HTTP/2-only (oracle uses Node
        // http2); reqwest here has no http2 feature, so Cursor goes
        // through the in-crate wreq client (ALPN h2 on https,
        // http/1.1 for loopback mocks).
        let timeout = timeout_for("cursor", options);
        let client = wreq::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| LiveModelsError::Transport(format!("cursor: {e}")))?;
        let mut req = client.post(&url);
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| LiveModelsError::Transport(format!("cursor: {e}")))?;
        let status = resp.status().as_u16();
        let bytes = read_wreq_body_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| LiveModelsError::Transport(format!("cursor: {e}")))?;
        if status != 200 {
            return Err(LiveModelsError::Http {
                provider: "cursor".into(),
                status,
                body: String::from_utf8_lossy(&bytes).chars().take(200).collect(),
            });
        }
        Ok(parse_cursor_models(&bytes))
    }

    async fn fetch_zed(
        &self,
        creds: &LiveModelCredentials,
        options: &LiveModelsOptions,
    ) -> LiveResult<Vec<LiveModel>> {
        let token = creds
            .access_token
            .clone()
            .ok_or_else(|| LiveModelsError::MissingCredentials("zed accessToken".into()))?;
        let timeout = timeout_for("zed", options);
        let base = options.base_url_override.as_deref();
        let system_id = creds.psd_str("systemId");
        let mut auth_headers = vec![header("Accept", "application/json"), bearer(&token)];
        if let Some(sid) = &system_id {
            auth_headers.push(header("x-zed-system-id", sid));
        }

        // Organization: explicit psd, else /client/users/me
        // (zedAuth.js:fetchZedLlmToken + resolveZedOrganizationId).
        let mut org = creds
            .psd_str("organizationId")
            .or_else(|| creds.psd_str("defaultOrganizationId"));
        if org.is_none() {
            let url = rewrite_origin("https://cloud.zed.dev/client/users/me", base);
            let user = self.get_json("zed", &url, &auth_headers, timeout).await?;
            org = crate::zed_auth::resolve_zed_organization_id(
                json!({"providerSpecificData": creds.provider_specific_data}),
                Some(user),
            )
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.is_empty());
        }
        let org =
            org.ok_or_else(|| LiveModelsError::MissingCredentials("zed organization".into()))?;

        // LLM token (zedAuth.js:fetchZedLlmToken), then /models with
        // one refresh retry on 401/expired/outdated markers
        // (zedLlmFetch + shouldRefreshZedLlmToken).
        for attempt in 0..2 {
            let llm_token = self
                .zed_llm_token(&org, &auth_headers, base, timeout)
                .await?;
            let url = rewrite_origin("https://cloud.zed.dev/models", base);
            let headers = vec![
                header("Accept", "application/json"),
                header("x-zed-client-supports-x-ai", "true"),
                bearer(&llm_token),
            ];
            let (status, body) = self
                .request("zed", "GET", &url, &headers, None, timeout)
                .await?;
            if status == 401 && attempt == 0 {
                continue;
            }
            let data = parse_json_body("zed", status, &body)?;
            return Ok(parse_zed_models(&data));
        }
        unreachable!("zed retry loop returns or continues once")
    }

    async fn zed_llm_token(
        &self,
        org: &str,
        auth_headers: &[(String, String)],
        base: Option<&str>,
        timeout: Duration,
    ) -> LiveResult<String> {
        let url = rewrite_origin("https://cloud.zed.dev/client/llm_tokens", base);
        let mut headers = auth_headers.to_vec();
        headers.push(header("Content-Type", "application/json"));
        let payload = json!({"organization_id": org}).to_string().into_bytes();
        let (status, body) = self
            .request("zed", "POST", &url, &headers, Some(payload), timeout)
            .await?;
        let data = parse_json_body("zed", status, &body)?;
        // token: string | [string] | {value}
        let token = match data.get("token") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Array(a)) => a.first().and_then(Value::as_str).map(str::to_string),
            Some(Value::Object(o)) => o.get("value").and_then(Value::as_str).map(str::to_string),
            _ => None,
        };
        token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| LiveModelsError::Parse("zed did not return an LLM token".into()))
    }

    async fn fetch_commandcode(&self, options: &LiveModelsOptions) -> LiveResult<Vec<LiveModel>> {
        // Public catalog, no auth (commandcodeModels.js); transport
        // identity headers from registry/commandcode.js.
        let url = rewrite_origin(
            "https://api.commandcode.ai/provider/v1/models?view=client",
            options.base_url_override.as_deref(),
        );
        let headers = vec![
            header("User-Agent", "cli"),
            header("x-command-code-version", "1.88.5"),
            header("x-cli-environment", "production"),
            header("x-cli-surface", "cli"),
            header("x-taste-learning", "false"),
        ];
        let body = self
            .get_json(
                "commandcode",
                &url,
                &headers,
                timeout_for("commandcode", options),
            )
            .await?;
        Ok(parse_commandcode_models(&body))
    }
}

/// `buildClineHeaders` (shared/clineAuth.js) for OAuth tokens:
/// WorkOS normalization + identity headers. Version/platform values
/// mirror the oracle's package/process reads as constants here.
fn cline_headers(token: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        header("HTTP-Referer", "https://cline.bot"),
        header("X-Title", "Cline"),
        header("User-Agent", "9Router/0.0.0"),
        header("X-PLATFORM", std::env::consts::OS),
        header("X-PLATFORM-VERSION", "unknown"),
        header("X-CLIENT-TYPE", "9router"),
        header("X-CLIENT-VERSION", "0.0.0"),
        header("X-CORE-VERSION", "0.0.0"),
        header("X-IS-MULTIROOT", "false"),
        header("Accept", "application/json"),
    ];
    let auth = cline_authorization_header(token);
    if !auth.is_empty() {
        headers.push(header("Authorization", &auth));
    }
    headers
}

/// `getClineAuthorizationHeader` (shared/clineAuth.js): `workos:`
/// prefix kept, WorkOS-JWT shape gains it, else trimmed token.
fn cline_authorization_header(token: &str) -> String {
    let t = token.trim();
    if t.is_empty() {
        return String::new();
    }
    let normalized = if t.to_lowercase().starts_with("workos:") {
        t.to_string()
    } else if is_workos_jwt(t) {
        format!("workos:{t}")
    } else {
        t.to_string()
    };
    format!("Bearer {normalized}")
}

fn is_workos_jwt(t: &str) -> bool {
    // ^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+
    let Some(rest) = t.strip_prefix("eyJ") else {
        return false;
    };
    let b64 = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let (head, tail) = match rest.split_once('.') {
        Some(p) => p,
        None => return false,
    };
    !head.is_empty() && head.chars().all(b64) && tail.chars().take_while(|c| b64(*c)).count() > 0
}

/// `buildCursorHeaders` (utils/cursorChecksum.js) minus the Connect
/// framing headers the unary call deletes, plus the proto
/// accept/content-type `fetchCursorCatalog` sets.
fn cursor_headers(
    access_token: &str,
    machine_id: &str,
    ghost_mode: bool,
) -> LiveResult<Vec<(String, String)>> {
    let clean = access_token
        .split_once("::")
        .map(|(_, rest)| rest)
        .unwrap_or(access_token);
    let clean_v = json!(clean);
    let session_id =
        crate::cursor_checksum::generate_session_id(&clean_v).map_err(LiveModelsError::Parse)?;
    let client_key = crate::cursor_checksum::generate_hashed_64_hex(&clean_v, None)
        .map_err(LiveModelsError::Parse)?;
    let checksum =
        crate::cursor_checksum::generate_cursor_checksum(&json!(machine_id), now_ms() as f64)
            .map_err(LiveModelsError::Parse)?;
    Ok(vec![
        bearer(clean),
        header("accept", "application/proto"),
        header("content-type", "application/proto"),
        header("user-agent", "connect-es/1.6.1"),
        header(
            "x-amzn-trace-id",
            &format!("Root={}", crate::entropy::random_uuid()),
        ),
        header("x-client-key", &client_key),
        header("x-cursor-checksum", &checksum),
        header("x-cursor-client-version", "3.12.17"),
        header(
            "x-cursor-client-commit",
            "0fb762053c34788bb7760d5673f8a6d4c8589d50",
        ),
        header("x-cursor-client-type", "ide"),
        header("x-cursor-client-os", cursor_os()),
        header("x-cursor-client-arch", cursor_arch()),
        header("x-cursor-client-device-type", "desktop"),
        header("x-cursor-config-version", &crate::entropy::random_uuid()),
        header("x-cursor-timezone", "UTC"),
        header("x-ghost-mode", if ghost_mode { "true" } else { "false" }),
        header("x-request-id", &crate::entropy::random_uuid()),
        header("x-session-id", &session_id),
    ])
}

fn cursor_os() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    }
}

fn cursor_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        _ => "x64",
    }
}

/// `URLSearchParams` value encoding (form-urlencoding subset).
fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex as StdMutex};

    // ---- loopback mock upstream -------------------------------------------
    // Routes matched by path substring, first match wins; responses
    // mutable so stale-on-failure can flip a route to 500 mid-test.
    type MockRoute = (String, u16, Vec<u8>);

    struct Mock {
        base: String,
        routes: Arc<StdMutex<Vec<MockRoute>>>,
        requests: Arc<StdMutex<Vec<String>>>,
    }

    impl Mock {
        fn start(routes: Vec<(&str, u16, Vec<u8>)>) -> Mock {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let routes = Arc::new(StdMutex::new(
                routes
                    .into_iter()
                    .map(|(p, s, b)| (p.to_string(), s, b))
                    .collect::<Vec<_>>(),
            ));
            let requests = Arc::new(StdMutex::new(Vec::new()));
            let (r2, q2) = (routes.clone(), requests.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let (r3, q3) = (r2.clone(), q2.clone());
                    std::thread::spawn(move || {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        // Read head, then body per Content-Length.
                        let head_end = loop {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    if let Some(pos) = find(&buf, b"\r\n\r\n") {
                                        break pos + 4;
                                    }
                                }
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                        let content_length: usize = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse().ok())
                            })
                            .unwrap_or(0);
                        while buf.len() < head_end + content_length {
                            match stream.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        }
                        q3.lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&buf).to_string());
                        let path = head
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("")
                            .to_string();
                        let (status, body) = r3
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|(p, _, _)| path.contains(p.as_str()))
                            .map(|(_, s, b)| (*s, b.clone()))
                            .unwrap_or((404, b"{}".to_vec()));
                        let resp = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&body);
                    });
                }
            });
            Mock {
                base: format!("http://{addr}"),
                routes,
                requests,
            }
        }

        fn set_route(&self, path: &str, status: u16, body: Vec<u8>) {
            let mut routes = self.routes.lock().unwrap();
            routes.retain(|(p, _, _)| p != path);
            routes.insert(0, (path.to_string(), status, body));
        }

        fn request_count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        fn saw(&self, needle: &str) -> bool {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.contains(needle))
        }

        fn options(&self) -> LiveModelsOptions {
            LiveModelsOptions {
                base_url_override: Some(self.base.clone()),
                ..Default::default()
            }
        }
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn creds(provider: &str, conn: Value) -> LiveModelCredentials {
        let mut conn = conn;
        conn["provider"] = json!(provider);
        LiveModelCredentials::from_connection(&conn)
    }

    // ---- parser tests (all provider families) ------------------------------

    #[test]
    fn parse_kiro_variants_caps_and_auto() {
        let body = json!({"models": [
            {"modelId": "claude-sonnet-4", "modelName": "Claude Sonnet 4",
             "rateMultiplier": 2.0, "tokenLimits": {"maxInputTokens": 1000000}},
            {"modelId": "auto", "modelName": "Auto"},
            {"bogus": true},
        ]});
        let models = parse_kiro_models(&body);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "claude-sonnet-4",
                "claude-sonnet-4-thinking",
                "claude-sonnet-4-agentic",
                "claude-sonnet-4-thinking-agentic",
                "auto",
                "auto-thinking",
            ]
        );
        assert_eq!(
            models[1].live_caps_value(),
            Some(json!({"thinking": true, "agentic": false}))
        );
        assert_eq!(models[0].context_length, Some(json!(1000000)));
        assert_eq!(models[4].context_length, Some(json!(200000))); // default
        assert!(models[0].name.contains("(2.0x credit)"));
    }

    #[test]
    fn parse_qoder_routable_hidden_and_context() {
        let body = json!({"chat": [
            {"key": "qmodel", "display_name": "Qwen", "max_input_tokens": 262144,
             "max_output_tokens": 8192, "is_vl": true, "is_reasoning": true},
            {"key": "hidden-one", "display_name": "Hidden", "enable": false},
        ]});
        let models = parse_qoder_models(&body);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"qmodel"), "{ids:?}");
        assert!(ids.contains(&"hidden-one"), "hidden routable: {ids:?}");
        let q = models.iter().find(|m| m.id == "qmodel").unwrap();
        assert_eq!(q.context_length, Some(json!(262144)));
        assert_eq!(q.max_output_tokens, Some(json!(8192)));
        assert_eq!(q.raw["isVL"], json!(true));
        assert!(q.capabilities.is_none(), "oracle strips qoder caps");
    }

    #[test]
    fn parse_kimchi_caps_and_kind() {
        let body = json!({"models": [
            {"slug": "kimi-k2", "display_name": "Kimi K2", "provider": "moonshot",
             "reasoning": true, "input_modalities": ["text", "image"],
             "limits": {"context_window": 256000, "max_output_tokens": 16384}},
            {"no_id": true},
        ]});
        let models = parse_kimchi_models(&body);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].kind.as_deref(), Some("imageToText"));
        assert_eq!(
            models[0].live_caps_value(),
            Some(json!({
                "vision": true, "reasoning": true,
                "contextWindow": 256000, "maxOutput": 16384,
                "upstreamProvider": "moonshot",
            }))
        );
    }

    #[test]
    fn parse_copilot_filters_chat_policy_dupes() {
        let body = json!({"data": [
            {"id": "gpt-5.5", "name": "GPT-5.5", "capabilities": {"type": "chat"},
             "policy": {"state": "enabled"}},
            {"id": "embed-1", "capabilities": {"type": "embeddings"}},
            {"id": "disabled-1", "capabilities": {"type": "chat"},
             "policy": {"state": "disabled"}},
            {"id": "gpt-5.5", "capabilities": {"type": "chat"}},
            {"id": "no-policy", "capabilities": {"type": "chat"}},
        ]});
        let models = parse_copilot_models(&body);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-5.5", "no-policy"]);
        assert!(models.iter().all(|m| m.capabilities.is_none()));
    }

    #[test]
    fn parse_clinepass_prefix_and_cline_free_merge() {
        let body = json!({"data": [
            {"id": "cline-pass/glm-5", "name": "GLM 5"},
            {"id": "z-ai/glm-5.3-flash"},
            {"id": "  "},
        ]});
        let pass = parse_cline_models(&body, None, true);
        assert_eq!(pass.len(), 1);
        assert_eq!(pass[0].id, "cline-pass/glm-5");
        let free = json!({"free": [
            {"id": "cline-free/kimi", "name": "Kimi Free"},
            {"id": "z-ai/glm-5.3-flash", "name": "Dupe"},
        ]});
        let all = parse_cline_models(&body, Some(&free), false);
        let ids: Vec<&str> = all.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["cline-pass/glm-5", "z-ai/glm-5.3-flash", "cline-free/kimi"]
        );
    }

    #[test]
    fn parse_grok_cli_context_and_caps_passthrough() {
        let body = json!({"data": [
            {"id": "grok-4", "context_length": 500000, "max_output_tokens": 64000,
             "capabilities": {"vision": true, "tools": true}},
            {"id": "grok-code-fast-1"},
        ]});
        let models = parse_grok_cli_live_models(&body);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].context_length, Some(json!(500000)));
        assert_eq!(
            models[0].live_caps_value(),
            Some(json!({"vision": true, "tools": true}))
        );
        assert!(models[1].capabilities.is_none());
    }

    fn proto_field_str(num: u32, s: &str) -> Vec<u8> {
        let mut out = vec![((num << 3) | 2) as u8, s.len() as u8];
        out.extend_from_slice(s.as_bytes());
        out
    }

    fn proto_field_msg(num: u32, inner: &[u8]) -> Vec<u8> {
        let mut out = vec![((num << 3) | 2) as u8, inner.len() as u8];
        out.extend_from_slice(inner);
        out
    }

    fn cursor_payload() -> Vec<u8> {
        let mut detail = proto_field_str(1, "claude-sonnet-4-5");
        detail.extend(proto_field_str(4, "Claude Sonnet 4.5"));
        let mut avail = proto_field_str(1, "claude-sonnet-4-5");
        avail.extend([0x10, 0x01]); // field 2 varint defaultOn=true
        avail.extend([0x28, 0x01]); // field 5 varint supportsAgent=true
        let mut payload = proto_field_msg(1, &detail);
        payload.extend(proto_field_msg(2, &avail));
        payload
    }

    #[test]
    fn parse_cursor_protobuf_and_flags() {
        let models = parse_cursor_models(&cursor_payload());
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-sonnet-4-5");
        assert_eq!(models[0].name, "Claude Sonnet 4.5");
        assert_eq!(models[0].raw["defaultOn"], json!(true));
        assert_eq!(models[0].raw["supportsAgent"], json!(true));
        assert!(models[0].capabilities.is_none());
    }

    #[test]
    fn parse_zed_tools_caps_and_disabled_filter() {
        let body = json!({"models": [
            {"id": "claude-sonnet-4-5", "display_name": "Claude Sonnet 4.5",
             "supports_tools": true, "max_token_count": 200000,
             "max_output_tokens": 64000},
            {"id": "old-model", "is_disabled": true, "supports_tools": true},
            {"id": "text-only", "supports_tools": false},
        ]});
        let models = parse_zed_models(&body);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude-sonnet-4-5", "text-only"]);
        assert_eq!(models[0].live_caps_value(), Some(json!({"tools": true})));
        assert_eq!(models[0].context_length, Some(json!(200000)));
        assert!(models[1].capabilities.is_none());
    }

    #[test]
    fn parse_commandcode_hidden_vl_reasoning() {
        let body = json!({"data": [
            {"id": "deepseek/deepseek-v4-pro",
             "display": {"label": "DeepSeek V4 Pro", "description": "d"},
             "context_length": 1000000, "maxOutputTokens": 384000,
             "inputModalities": ["text", "image"],
             "reasoningEfforts": ["low", "high"]},
            {"id": "stealth/free", "hidden": true},
            {"id": "", "hidden": false},
        ]});
        let models = parse_commandcode_models(&body);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "DeepSeek V4 Pro");
        assert_eq!(models[0].context_length, Some(json!(1000000)));
        assert_eq!(models[0].raw["isVL"], json!(true));
        assert_eq!(models[0].raw["isReasoning"], json!(true));
        assert!(models[0].capabilities.is_none());
    }

    #[test]
    fn caps_round_trip_and_catalog_caps_by_id() {
        let caps = LiveModelCaps::from_value(&json!({
            "vision": true, "tools": false, "contextWindow": 200000,
            "thinkingFormat": "openai", "weird": {"x": 1},
        }))
        .unwrap();
        assert_eq!(caps.vision, Some(true));
        assert_eq!(caps.tools, Some(false));
        assert_eq!(caps.extra["thinkingFormat"], json!("openai"));
        assert_eq!(caps.to_value()["weird"], json!({"x": 1}));
        assert!(LiveModelCaps::from_value(&json!("nope")).is_none());
    }

    // ---- loopback fetch tests ----------------------------------------------

    #[tokio::test]
    async fn loopback_clinepass_cache_stale_and_errors() {
        let mock = Mock::start(vec![(
            "/api/v1/models",
            200,
            json!({"data": [{"id": "cline-pass/glm-5", "name": "GLM 5"}]})
                .to_string()
                .into_bytes(),
        )]);
        let resolver = LiveModelResolver::new();
        let c = creds("clinepass", json!({"apiKey": "sk-test"}));
        let catalog = resolver.resolve(&c, &mock.options()).await.unwrap();
        assert_eq!(catalog.model_ids(), ["cline-pass/glm-5"]);
        assert!(!catalog.stale);
        assert!(
            mock.saw("authorization: Bearer sk-test") || mock.saw("Authorization: Bearer sk-test")
        );
        // Fresh cache: no second upstream request.
        let again = resolver.resolve(&c, &mock.options()).await.unwrap();
        assert_eq!(again.model_ids(), ["cline-pass/glm-5"]);
        assert_eq!(mock.request_count(), 1);
        // Upstream dies; forced refresh serves stale.
        mock.set_route("/api/v1/models", 500, b"boom".to_vec());
        let mut opts = mock.options();
        opts.force_refresh = true;
        let stale = resolver.resolve(&c, &opts).await.unwrap();
        assert!(stale.stale);
        assert_eq!(stale.model_ids(), ["cline-pass/glm-5"]);
        // No cache + failure = honest error, no fabricated models.
        resolver.clear_cache();
        let err = resolver.resolve(&c, &opts).await.unwrap_err();
        assert!(matches!(err, LiveModelsError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn loopback_kimchi_github_commandcode_grok() {
        let mock = Mock::start(vec![
            (
                "/v1/models/metadata",
                200,
                json!({"models": [{"slug": "kimi-k2", "reasoning": true,
                    "input_modalities": ["text"],
                    "limits": {"context_window": 256000}}]})
                .to_string()
                .into_bytes(),
            ),
            (
                "/models?view=client",
                200,
                json!({"data": [{"id": "zai-org/GLM-5.2"}]})
                    .to_string()
                    .into_bytes(),
            ),
            (
                "/v1/models",
                200,
                json!({"data": [{"id": "grok-4", "context_length": 500000}]})
                    .to_string()
                    .into_bytes(),
            ),
            (
                "/models",
                200,
                json!({"data": [{"id": "gpt-5.5",
                    "capabilities": {"type": "chat"}}]})
                .to_string()
                .into_bytes(),
            ),
        ]);
        let resolver = LiveModelResolver::new();
        let kimchi = resolver
            .resolve(
                &creds("kimchi", json!({"accessToken": "tok"})),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(
            kimchi.caps_by_id()["kimi-k2"]["contextWindow"],
            json!(256000)
        );
        let github = resolver
            .resolve(
                &creds(
                    "github",
                    json!({"accessToken": "gh",
                           "providerSpecificData": {"copilotToken": "cop"}}),
                ),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(github.model_ids(), ["gpt-5.5"]);
        assert!(mock.saw("Bearer cop"));
        let cc = resolver
            .resolve(&creds("commandcode", json!({})), &mock.options())
            .await
            .unwrap();
        assert_eq!(cc.model_ids(), ["zai-org/GLM-5.2"]);
        let grok = resolver
            .resolve(
                &creds("grok-cli", json!({"accessToken": "xai-tok"})),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(grok.model_ids(), ["grok-4"]);
        assert!(mock.saw("x-xai-token-auth: xai-grok-cli"));
    }

    #[tokio::test]
    async fn loopback_kiro_and_cline_free_tier() {
        let mock = Mock::start(vec![
            (
                "/ListAvailableModels",
                200,
                json!({"models": [{"modelId": "auto", "modelName": "Auto"}]})
                    .to_string()
                    .into_bytes(),
            ),
            (
                "/api/v1/ai/cline/recommended-models",
                200,
                json!({"free": [{"id": "cline-free/kimi"}]})
                    .to_string()
                    .into_bytes(),
            ),
            (
                "/api/v1/models",
                200,
                json!({"data": [{"id": "z-ai/glm-5.3-flash"}]})
                    .to_string()
                    .into_bytes(),
            ),
        ]);
        let resolver = LiveModelResolver::new();
        let kiro = resolver
            .resolve(
                &creds(
                    "kiro",
                    json!({"accessToken": "tok",
                           "providerSpecificData":
                             {"profileArn": "arn:aws:codewhisperer:eu-west-1:1:profile/X"}}),
                ),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(kiro.model_ids(), ["auto", "auto-thinking"]);
        assert!(mock.saw("profileArn=arn%3Aaws%3Acodewhisperer%3Aeu-west-1"));
        // OAuth token gains the workos: prefix (clineAuth.js).
        let cline = resolver
            .resolve(
                &creds(
                    "cline",
                    json!({"accessToken": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig"}),
                ),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(cline.model_ids(), ["z-ai/glm-5.3-flash", "cline-free/kimi"]);
        assert!(mock.saw("Bearer workos:eyJ"));
    }

    #[tokio::test]
    async fn loopback_qoder_pat_exchange_and_cosysigned_list() {
        let mock = Mock::start(vec![
            (
                "/api/v1/jobToken/exchange",
                200,
                json!({"token": "jt-test", "expires_in": 86400000})
                    .to_string()
                    .into_bytes(),
            ),
            (
                "/api/v1/userinfo",
                200,
                json!({"id": "user-1"}).to_string().into_bytes(),
            ),
            (
                "/algo/api/v2/model/list",
                200,
                json!({"chat": [{"key": "qmodel", "display_name": "Qwen",
                    "max_input_tokens": 131072}]})
                .to_string()
                .into_bytes(),
            ),
        ]);
        let resolver = LiveModelResolver::new();
        let catalog = resolver
            .resolve(
                &creds("qoder", json!({"apiKey": "pt-test"})),
                &mock.options(),
            )
            .await
            .unwrap();
        assert!(catalog.model_ids().contains(&"qmodel"));
        assert!(mock.saw("personal_token"));
        assert!(
            mock.saw("cosy-key") || mock.saw("Cosy-Key"),
            "COSY-signed list request"
        );
    }

    #[tokio::test]
    async fn loopback_zed_org_token_models() {
        let mock = Mock::start(vec![
            (
                "/client/llm_tokens",
                200,
                json!({"token": "llm-tok"}).to_string().into_bytes(),
            ),
            (
                "/models",
                200,
                json!({"models": [{"id": "claude-sonnet-4-5",
                    "supports_tools": true, "max_token_count": 200000}]})
                .to_string()
                .into_bytes(),
            ),
        ]);
        let resolver = LiveModelResolver::new();
        let catalog = resolver
            .resolve(
                &creds(
                    "zed",
                    json!({"accessToken": "zed-tok",
                           "providerSpecificData": {"organizationId": "org-1"}}),
                ),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(catalog.model_ids(), ["claude-sonnet-4-5"]);
        assert_eq!(
            catalog.caps_by_id()["claude-sonnet-4-5"],
            json!({"tools": true})
        );
        assert!(mock.saw("organization_id"));
        assert!(mock.saw("Bearer llm-tok"));
    }

    #[tokio::test]
    async fn loopback_cursor_proto_post() {
        let mock = Mock::start(vec![(
            "/agent.v1.AgentService/GetUsableModels",
            200,
            cursor_payload(),
        )]);
        let resolver = LiveModelResolver::new();
        let catalog = resolver
            .resolve(
                &creds(
                    "cursor",
                    json!({"accessToken": "user::tok",
                           "providerSpecificData": {"machineId": "machine-1"}}),
                ),
                &mock.options(),
            )
            .await
            .unwrap();
        assert_eq!(catalog.model_ids(), ["claude-sonnet-4-5"]);
        assert!(mock.saw("application/proto"));
        assert!(mock.saw("Bearer tok"), "clean token after ::");
    }

    #[tokio::test]
    async fn unsupported_and_missing_credentials_are_honest_errors() {
        let resolver = LiveModelResolver::new();
        let err = resolver
            .resolve(
                &creds("openai", json!({"apiKey": "k"})),
                &Default::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, LiveModelsError::UnsupportedProvider(_)));
        let err = resolver
            .resolve(&creds("kiro", json!({})), &Default::default())
            .await
            .unwrap_err();
        assert!(matches!(err, LiveModelsError::MissingCredentials(_)));
        let err = resolver
            .resolve(
                &creds("cursor", json!({"accessToken": "t"})),
                &Default::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, LiveModelsError::MissingCredentials(_)));
    }
}
