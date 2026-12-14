//! Exact-key cache for the unfiltered LLM `/v1/models` list
//! (`crate::build_v1_llm_models`, oracle `buildModelsList(["llm"])`).
//!
//! Rebuilding the list walks the ~1031-row static catalog and runs
//! capability + thinking-level resolution per model (~350 ms/call
//! measured), yet every input is
//! either static (embedded catalog/registry) or a small DB record.
//! This module snapshots those DB inputs once per request, derives
//! an exact cache key from them, and serves the previous build when
//! the key is byte-identical. There is no TTL and no mutation-site
//! invalidation hook to forget: any provider/combo/custom-model/
//! disabled/alias/node/key-access/settings change changes the
//! snapshot, hence the key, hence the next request rebuilds. That
//! also covers writes that bypass the route handlers entirely
//! (DB restore, direct store writes, another process sharing the
//! SQLite file).
//!
//! Correctness rules:
//! - The snapshot taken for the key is the same snapshot handed to
//!   the uncached build, so a mutation racing the request cannot be
//!   cached under the pre-mutation key (no TOCTOU window).
//! - The key is the serialized snapshot itself, compared byte for
//!   byte — no hash, so no collision can serve a stale list.
//! - Connection rows are projected to the fields the build (and
//!   the live/compatible fetchers it may call) actually reads.
//!   Volatile traffic fields (`lastError`, `modelLock_*`,
//!   `testStatus`, backoff, …) are excluded so ordinary chat
//!   traffic does not bust the cache; every excluded field is
//!   unread by the build, so excluding it cannot stale the output.
//! - Builds that would consult the network (live-catalog resolver
//!   for a live provider without explicit `enabledModels`, or the
//!   compatible-node `/models` fetch) bypass the cache entirely:
//!   their output depends on upstream state no local snapshot can
//!   key. Those paths still benefit from the memoized pure
//!   capability/thinking-level resolution in `models_routes`.
//! - The synced models.dev catalog overlay
//!   (`model-catalog.json`, read by `models_routes::full_capabilities`)
//!   is keyed by path + mtime + length, matching the overlay's own
//!   mtime cache semantics.
//! - Per-key filtering stays outside the cache and reads the key
//!   record fresh on every request; API keys and settings are
//!   nevertheless part of the key (conservative: a key-access or
//!   settings change also forces a rebuild).
//!
//! The serialized body (~513 KiB) is also served with a strong
//! `ETag` and a precompressed gzip variant (see [`ModelsBody`]):
//! polling clients revalidate with `If-None-Match` and get a
//! bodyless 304, and gzip-accepting clients get the compressed
//! bytes computed once per cache entry instead of per request.
//! Clients that send neither header get the exact identity bytes
//! as before. The restricted (per-key filtered) and
//! network-bypass paths build their body per request but run it
//! through the same [`ModelsBody::respond`], so they get the same
//! conditional/compression semantics with a content-derived ETag.

use std::collections::HashSet;
use std::io::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};
use sha2::Digest as _;

use crate::AppState;

/// Every DB input `build_v1_llm_models_uncached` reads, read once.
/// Error handling mirrors the pre-cache build: a failed read is the
/// same empty default the build used to substitute, so a DB error
/// keys (and builds) exactly like an empty table, and recovery
/// changes the key.
pub(crate) struct ModelsSnapshot {
    pub(crate) combos: Vec<Value>,
    pub(crate) disabled: Value,
    pub(crate) custom_models: Vec<Value>,
    pub(crate) model_aliases: Value,
    pub(crate) nodes: Vec<Value>,
    /// Active connections only, in store order (priority-sorted);
    /// the build's first-connection-per-provider selection depends
    /// on this order, and the key preserves it.
    pub(crate) connections: Vec<Value>,
    /// Key-only inputs (not read by the build): conservative
    /// invalidation for settings / key-access changes.
    settings: Value,
    api_keys: Vec<Value>,
}

impl ModelsSnapshot {
    pub(crate) fn read(store: &openproxy_db::sqlite_store::SqliteStore) -> Self {
        Self {
            combos: store.get_combos().unwrap_or_default(),
            disabled: store.get_disabled_models().unwrap_or_else(|_| json!({})),
            custom_models: store.get_custom_models().unwrap_or_default(),
            model_aliases: store.get_model_aliases().unwrap_or_else(|_| json!({})),
            nodes: store.get_provider_nodes(None).unwrap_or_default(),
            connections: store
                .get_provider_connections(None, Some(true))
                .unwrap_or_default(),
            settings: store.get_settings().unwrap_or(Value::Null),
            api_keys: store.get_api_keys().unwrap_or_default(),
        }
    }

    /// Exact cache key: serialized projection of everything the
    /// output can depend on. Byte equality == same inputs.
    fn cache_key(&self, skip_dynamic_fetch: bool) -> Vec<u8> {
        let key = json!({
            "skipDynamicFetch": skip_dynamic_fetch,
            "combos": self.combos,
            "disabled": self.disabled,
            "customModels": self.custom_models,
            "modelAliases": self.model_aliases,
            "nodes": self.nodes,
            "connections": self.connections.iter().map(project_connection).collect::<Vec<_>>(),
            "settings": self.settings,
            "apiKeys": self.api_keys,
            "catalogOverlay": catalog_overlay_stamp(
                &openproxy_providers::catalog_sync::default_catalog_file(),
            ),
            "liveBaseUrl": std::env::var("OPENPROXY_LIVE_MODELS_BASE_URL").unwrap_or_default(),
        });
        serde_json::to_vec(&key).unwrap_or_default()
    }

    /// `false` when the build would consult the network (see module
    /// docs): live-catalog resolution or the compatible-node fetch.
    /// Mirrors the build's gates — first active connection per
    /// provider, explicit `enabledModels` suppresses both fetches.
    fn cacheable(&self, skip_dynamic_fetch: bool) -> bool {
        let mut seen_providers: HashSet<&str> = HashSet::new();
        for conn in &self.connections {
            let Some(provider_id) = conn
                .get("provider")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !seen_providers.insert(provider_id) {
                continue;
            }
            let psd = conn.get("providerSpecificData");
            let has_enabled = psd
                .and_then(|p| p.get("enabledModels"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if has_enabled {
                continue;
            }
            if openproxy_providers::live_models::LIVE_MODEL_PROVIDERS.contains(&provider_id) {
                return false;
            }
            // Compatible-node fetch fires only when the connection
            // contributes no model ids of its own; a static-catalog
            // provider always contributes, and the fetcher itself
            // no-ops without an API key / base URL. Custom/alias ids
            // can also suppress it — ignoring those only costs a
            // bypass, never correctness.
            let is_compatible =
                openproxy_core::constants::is_openai_compatible_provider(provider_id)
                    || openproxy_core::constants::is_anthropic_compatible_provider(provider_id);
            if is_compatible && !skip_dynamic_fetch {
                let has_key = conn
                    .get("apiKey")
                    .and_then(Value::as_str)
                    .is_some_and(|k| !k.trim().is_empty());
                let has_base = psd
                    .and_then(|p| p.get("baseUrl"))
                    .and_then(Value::as_str)
                    .is_some_and(|b| !b.trim().is_empty());
                let static_alias =
                    openproxy_core::constants::get_provider_alias_value(json!(provider_id))
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_else(|| provider_id.to_string());
                let providers = static_catalog_providers();
                if has_key
                    && has_base
                    && !providers.contains(provider_id)
                    && !providers.contains(static_alias.as_str())
                {
                    return false;
                }
            }
        }
        true
    }
}

/// The connection fields the models build reads, directly or via
/// `LiveModelCredentials::from_connection` / `fetch_compatible_model_ids`:
/// `provider`, `priority` (selection order), credentials, and the
/// whole `providerSpecificData` (`enabledModels`, `prefix`,
/// `baseUrl`, plus resolver-specific keys). Everything else on the
/// row (error/lock/usage state) is unread by the build.
fn project_connection(conn: &Value) -> Value {
    let field = |name: &str| conn.get(name).cloned().unwrap_or(Value::Null);
    json!({
        "provider": field("provider"),
        "priority": field("priority"),
        "apiKey": field("apiKey"),
        "accessToken": field("accessToken"),
        "refreshToken": field("refreshToken"),
        "email": field("email"),
        "displayName": field("displayName"),
        "providerSpecificData": field("providerSpecificData"),
    })
}

/// `(path, mtime_ms, len)` of the synced catalog overlay, or a
/// missing marker. Same invalidation granularity as the overlay's
/// own mtime cache in `models_routes`.
fn catalog_overlay_stamp(path: &std::path::Path) -> Value {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(-1);
            json!({
                "path": path.display().to_string(),
                "mtimeMs": mtime_ms,
                "len": meta.len(),
            })
        }
        Err(_) => json!({ "path": path.display().to_string(), "missing": true }),
    }
}

/// Static catalog rows, built once per process (the embedded
/// snapshot never changes at runtime).
pub(crate) fn static_catalog() -> &'static [Value] {
    static ROWS: OnceLock<Vec<Value>> = OnceLock::new();
    ROWS.get_or_init(openproxy_http_api::catalog::ai_models)
}

fn static_catalog_providers() -> &'static HashSet<String> {
    static PROVIDERS: OnceLock<HashSet<String>> = OnceLock::new();
    PROVIDERS.get_or_init(|| {
        static_catalog()
            .iter()
            .filter_map(|r| r.get("provider").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    })
}

/// The model list is `Arc`-shared: cloning the ~1031-entry tree
/// on every cache hit cost as much as serializing it (~13 ms under
/// load in release profiling), negating half the win.
pub(crate) type ModelsList = (Arc<Vec<Value>>, Vec<Value>, Value, Vec<Value>);

/// Single-entry cache: one process serves one DB in production, and
/// the exact key keeps multi-store tests correct (they may thrash,
/// never stale). The lock is held only for lookup/store, never
/// across the build, so concurrent misses may both rebuild and the
/// last store wins — both results are identical for the same key.
static CACHE: Mutex<Option<(Vec<u8>, ModelsList)>> = Mutex::new(None);

fn lookup(key: &[u8]) -> Option<ModelsList> {
    let guard = CACHE.lock().ok()?;
    match guard.as_ref() {
        Some((cached_key, cached)) if cached_key == key => Some(cached.clone()),
        _ => None,
    }
}

fn store(key: Vec<u8>, built: &ModelsList) {
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((key, built.clone()));
    }
}

/// Cached `build_v1_llm_models`: snapshot → exact-key lookup →
/// rebuild from that same snapshot on a miss (or bypass when the
/// build would hit the network).
pub(crate) async fn build_v1_llm_models_cached(
    state: &AppState,
    skip_dynamic_fetch: bool,
) -> ModelsList {
    let snapshot = ModelsSnapshot::read(&state.store);
    if !snapshot.cacheable(skip_dynamic_fetch) {
        return crate::build_v1_llm_models_uncached(&snapshot, skip_dynamic_fetch).await;
    }
    let key = snapshot.cache_key(skip_dynamic_fetch);
    if let Some(cached) = lookup(&key) {
        return cached;
    }
    let built = crate::build_v1_llm_models_uncached(&snapshot, skip_dynamic_fetch).await;
    store(key, &built);
    built
}

/// Serialized unrestricted `/v1/models` body, cached under the
/// same exact key as the list. Re-serializing the ~1031-entry /
/// ~512 KiB tree on every poll cost as much as the rest of the
/// cached request combined; the bytes are a pure function of the
/// list, so they share its invalidation exactly. The cached
/// [`ModelsBody`] also carries the ETag and (lazily, once) the
/// gzip variant, so conditional/compressed polls never re-hash or
/// re-compress. `None` when the build would consult the network
/// (caller falls back to the list path). Per-key restricted
/// filtering must NOT use this — it serves the full list.
type CachedBody = Option<(Vec<u8>, Arc<ModelsBody>)>;
static BODY_CACHE: Mutex<CachedBody> = Mutex::new(None);

pub(crate) async fn v1_models_body_cached(
    state: &AppState,
    skip_dynamic_fetch: bool,
) -> Option<Arc<ModelsBody>> {
    let snapshot = ModelsSnapshot::read(&state.store);
    if !snapshot.cacheable(skip_dynamic_fetch) {
        return None;
    }
    let key = snapshot.cache_key(skip_dynamic_fetch);
    if let Ok(guard) = BODY_CACHE.lock() {
        if let Some((cached_key, cached)) = guard.as_ref() {
            if *cached_key == key {
                return Some(Arc::clone(cached));
            }
        }
    }
    let list = match lookup(&key) {
        Some(cached) => cached,
        None => {
            let built = crate::build_v1_llm_models_uncached(&snapshot, skip_dynamic_fetch).await;
            store(key.clone(), &built);
            built
        }
    };
    let mut body = b"{\"object\":\"list\",\"data\":".to_vec();
    body.extend_from_slice(&serde_json::to_vec(&*list.0).unwrap_or_else(|_| b"[]".to_vec()));
    body.push(b'}');
    let body = Arc::new(ModelsBody::from_vec(body));
    if let Ok(mut guard) = BODY_CACHE.lock() {
        *guard = Some((key, Arc::clone(&body)));
    }
    Some(body)
}

/// Below this size gzip framing/CPU costs more than it saves
/// (restricted per-key bodies can be tiny); identity is served
/// even to gzip-accepting clients. The unrestricted catalog body
/// is ~513 KiB, far above the threshold.
const GZIP_MIN_BYTES: usize = 1024;

/// Request headers the `/v1/models` representation depends on,
/// besides the URL: content negotiation, the API-key headers the
/// per-key filter reads (`models_routes::restricted_key_allow`),
/// and the internal dynamic-fetch skip flag. Sent as `Vary` on
/// 200 and 304 alike so shared/private caches key variants
/// correctly. (A query-string key varies the URL itself.)
const VARY: &str =
    "Accept-Encoding, Authorization, X-Api-Key, X-Goog-Api-Key, X-9r-Internal-Models-Fetch";

/// One serialized `/v1/models` body plus its validators/variants.
///
/// ETags are strong and per-variant: `"<len>-<sha256[..16] hex>"`
/// for identity and the same with a `-gzip` suffix for the gzip
/// representation, since their bytes differ. The tag is a pure
/// function of the body bytes, so it is stable across cache
/// evictions/restarts for the same catalog and changes exactly
/// when the body does — no separate invalidation to keep in sync.
/// `If-None-Match` is evaluated against the variant that would be
/// selected for this request's `Accept-Encoding` (RFC 9110
/// §13.1.2), so a client that switches encodings re-fetches once.
pub(crate) struct ModelsBody {
    identity: Arc<[u8]>,
    /// Computed on first gzip-accepting request, then shared.
    /// For the cached unrestricted body that is once per catalog
    /// change; for per-request bodies it is that request only.
    gzip: OnceLock<Arc<[u8]>>,
    /// Quoted identity ETag; the gzip tag inserts `-gzip`.
    etag: String,
}

impl ModelsBody {
    pub(crate) fn from_vec(body: Vec<u8>) -> Self {
        let digest = sha2::Sha256::digest(&body);
        let mut etag = format!("\"{}-", body.len());
        for byte in &digest[..16] {
            etag.push_str(&format!("{byte:02x}"));
        }
        etag.push('"');
        Self {
            identity: Arc::from(body),
            gzip: OnceLock::new(),
            etag,
        }
    }

    #[cfg(test)]
    pub(crate) fn identity(&self) -> &Arc<[u8]> {
        &self.identity
    }

    fn etag_for(&self, gzip: bool) -> String {
        if gzip {
            format!("{}-gzip\"", &self.etag[..self.etag.len() - 1])
        } else {
            self.etag.clone()
        }
    }

    fn gzip_bytes(&self) -> Arc<[u8]> {
        Arc::clone(self.gzip.get_or_init(|| {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            // Writing to a Vec cannot fail; there is no fallback
            // representation to serve under a gzip label.
            encoder
                .write_all(&self.identity)
                .expect("gzip encode into Vec");
            Arc::from(encoder.finish().expect("gzip finish into Vec"))
        }))
    }

    /// Build the response for one request: 304 when
    /// `If-None-Match` matches the selected variant, else 200
    /// with the gzip variant when accepted (and worth it), else
    /// the exact identity bytes. `Cache-Control: private,
    /// no-cache` lets clients store the body but forces
    /// revalidation, which is what makes the ETag useful without
    /// ever serving a stale catalog; `private` because the
    /// representation depends on the caller's API key.
    pub(crate) fn respond(&self, request_headers: &HeaderMap) -> Response {
        let gzip = self.identity.len() >= GZIP_MIN_BYTES && accepts_gzip(request_headers);
        let etag = self.etag_for(gzip);
        let not_modified = if_none_match_matches(request_headers, &etag);
        let mut resp = if not_modified {
            let mut resp = Response::new(axum::body::Body::empty());
            *resp.status_mut() = StatusCode::NOT_MODIFIED;
            resp
        } else if gzip {
            let mut resp = Response::new(axum::body::Body::from(bytes::Bytes::from_owner(
                self.gzip_bytes(),
            )));
            resp.headers_mut()
                .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            resp
        } else {
            let mut resp = Response::new(axum::body::Body::from(bytes::Bytes::from_owner(
                Arc::clone(&self.identity),
            )));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            resp
        };
        let headers = resp.headers_mut();
        headers.insert(
            header::ETAG,
            HeaderValue::from_str(&etag).expect("etag is ASCII"),
        );
        headers.insert(header::VARY, HeaderValue::from_static(VARY));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        // ETag/Content-Encoding are not CORS-safelisted response
        // headers; expose them so cross-origin pollers can
        // revalidate too (the route already sends ACAO: *).
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("ETag, Content-Encoding"),
        );
        resp
    }
}

/// Whether `Accept-Encoding` permits gzip: an explicit `gzip`
/// entry wins (including `gzip;q=0` refusal), else a `*` entry
/// with q>0 permits it. Absent header = identity only, preserving
/// the pre-compression bytes for clients that never asked.
/// Server preference: any q>0 gzip acceptance selects gzip.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut wildcard: Option<f32> = None;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else { continue };
        for entry in value.split(',') {
            let mut parts = entry.split(';');
            let token = parts.next().unwrap_or_default().trim();
            let mut q = 1.0f32;
            for param in parts {
                if let Some(v) = param.trim().strip_prefix("q=") {
                    q = v.trim().parse().unwrap_or(1.0);
                }
            }
            if token.eq_ignore_ascii_case("gzip") {
                return q > 0.0;
            }
            if token == "*" {
                wildcard = Some(q);
            }
        }
    }
    wildcard.is_some_and(|q| q > 0.0)
}

/// Weak comparison per RFC 9110 §13.1.2: `*` matches any current
/// representation, `W/` prefixes are ignored, and the quoted
/// opaque tags must be byte-identical.
fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    for value in headers.get_all(header::IF_NONE_MATCH) {
        let Ok(value) = value.to_str() else { continue };
        for entry in value.split(',') {
            let entry = entry.trim();
            if entry == "*" {
                return true;
            }
            let opaque = entry.strip_prefix("W/").unwrap_or(entry);
            if opaque == etag {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_state(tag: &str) -> (std::path::PathBuf, AppState) {
        let dir = std::env::temp_dir().join(format!(
            "openproxy-models-cache-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.db");
        let store = openproxy_db::sqlite_store::SqliteStore::open(&db).unwrap();
        (
            db,
            AppState {
                store: Arc::new(store),
                data_dir: None,
            },
        )
    }

    fn ids(data: &[Value]) -> Vec<&str> {
        data.iter()
            .filter_map(|e| e.get("id").and_then(Value::as_str))
            .collect()
    }

    fn key_of(state: &AppState) -> Vec<u8> {
        ModelsSnapshot::read(&state.store).cache_key(false)
    }

    #[tokio::test]
    async fn cached_output_is_identical_to_uncached() {
        let (_db, state) = test_state("identical");
        let first = build_v1_llm_models_cached(&state, false).await;
        let second = build_v1_llm_models_cached(&state, false).await;
        let snapshot = ModelsSnapshot::read(&state.store);
        let uncached = crate::build_v1_llm_models_uncached(&snapshot, false).await;
        assert!(!first.0.is_empty());
        assert_eq!(first, second, "cache hit must return the same list");
        assert_eq!(first, uncached, "cached list must equal a fresh build");
    }

    #[tokio::test]
    async fn cached_body_matches_list_and_invalidates() {
        let (_db, state) = test_state("body");
        let body = v1_models_body_cached(&state, false).await.unwrap();
        let again = v1_models_body_cached(&state, false).await.unwrap();
        assert!(Arc::ptr_eq(&body, &again), "hit serves the same bytes");
        // Byte-identical to serializing the (cached) list.
        let list = build_v1_llm_models_cached(&state, false).await;
        let mut expected = b"{\"object\":\"list\",\"data\":".to_vec();
        expected.extend_from_slice(&serde_json::to_vec(&*list.0).unwrap());
        expected.push(b'}');
        assert_eq!(&**body.identity(), expected.as_slice());
        // A mutation changes the key, hence the body.
        let combo = state
            .store
            .create_combo(
                "combo-body",
                "cache-body-combo",
                None,
                &json!(["openai/gpt-4o"]),
                "2026-12-13T00:00:00Z",
            )
            .unwrap();
        let after = v1_models_body_cached(&state, false).await.unwrap();
        assert!(!Arc::ptr_eq(&body, &after));
        assert!(
            after
                .identity()
                .windows(b"cache-body-combo".len())
                .any(|w| w == b"cache-body-combo"),
            "new combo in body"
        );
        state
            .store
            .delete_combo(combo["id"].as_str().unwrap())
            .unwrap();
        let after = v1_models_body_cached(&state, false).await.unwrap();
        assert!(
            !after
                .identity()
                .windows(b"cache-body-combo".len())
                .any(|w| w == b"cache-body-combo"),
            "deleted combo out of body"
        );
    }

    #[tokio::test]
    async fn combo_mutations_invalidate() {
        let (_db, state) = test_state("combo");
        let before = build_v1_llm_models_cached(&state, false).await;
        assert!(!ids(&before.0).contains(&"cache-test-combo"));
        let combo = state
            .store
            .create_combo(
                "combo-1",
                "cache-test-combo",
                None,
                &json!(["openai/gpt-4o"]),
                "2026-12-12T00:00:00Z",
            )
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(ids(&after.0).contains(&"cache-test-combo"), "create");
        state
            .store
            .update_combo(
                combo["id"].as_str().unwrap(),
                "cache-test-combo-2",
                None,
                &json!(["openai/gpt-4o"]),
                "2026-12-12T00:00:01Z",
            )
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(ids(&after.0).contains(&"cache-test-combo-2"), "update");
        assert!(!ids(&after.0).contains(&"cache-test-combo"), "update");
        state
            .store
            .delete_combo(combo["id"].as_str().unwrap())
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(!ids(&after.0).contains(&"cache-test-combo-2"), "delete");
    }

    #[tokio::test]
    async fn connection_mutations_invalidate() {
        let (_db, state) = test_state("connection");
        let _ = build_v1_llm_models_cached(&state, false).await;
        let conn = state
            .store
            .create_provider_connection(&json!({
                "provider": "cache-test-provider",
                "authType": "apikey",
                "name": "cache-test",
                "apiKey": "test-key",
                "isActive": true,
                "providerSpecificData": {"enabledModels": ["cache-model-1"]},
            }))
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            ids(&after.0).contains(&"cache-test-provider/cache-model-1"),
            "create: {:?}",
            ids(&after.0)
                .iter()
                .filter(|id| id.contains("cache"))
                .collect::<Vec<_>>()
        );
        // enabledModels update swaps the contributed model.
        state
            .store
            .update_provider_connection(
                conn["id"].as_str().unwrap(),
                &json!({"providerSpecificData": {"enabledModels": ["cache-model-2"]}}),
            )
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(ids(&after.0).contains(&"cache-test-provider/cache-model-2"));
        assert!(!ids(&after.0).contains(&"cache-test-provider/cache-model-1"));
        // Deactivation removes the connection from the snapshot.
        state
            .store
            .update_provider_connection(conn["id"].as_str().unwrap(), &json!({"isActive": false}))
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(!ids(&after.0).contains(&"cache-test-provider/cache-model-2"));
        // Volatile traffic fields must NOT bust the cache: same key.
        state
            .store
            .update_provider_connection(conn["id"].as_str().unwrap(), &json!({"isActive": true}))
            .unwrap();
        let key_before = key_of(&state);
        state
            .store
            .update_provider_connection(
                conn["id"].as_str().unwrap(),
                &json!({"lastError": "boom", "testStatus": "unavailable", "backoffLevel": 3}),
            )
            .unwrap();
        assert_eq!(key_before, key_of(&state), "volatile fields excluded");
        state
            .store
            .delete_provider_connection(conn["id"].as_str().unwrap())
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(!ids(&after.0).contains(&"cache-test-provider/cache-model-2"));
    }

    #[tokio::test]
    async fn custom_disabled_and_alias_mutations_invalidate() {
        let (_db, state) = test_state("custom");
        let before = build_v1_llm_models_cached(&state, false).await;
        let some_id = ids(&before.0)
            .into_iter()
            .find(|id| id.contains('/'))
            .unwrap()
            .to_string();
        // Custom model create/delete (kv scope the route writes).
        state
            .store
            .kv_set(
                "customModels",
                "cache-custom-1",
                &json!({"id": "cache-custom-1", "providerAlias": "cacheprov", "type": "llm"}),
            )
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            ids(&after.0).contains(&"cacheprov/cache-custom-1"),
            "custom create"
        );
        state
            .store
            .kv_delete("customModels", "cache-custom-1")
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            !ids(&after.0).contains(&"cacheprov/cache-custom-1"),
            "custom delete"
        );
        // Disabled model removes a static entry; enabling restores it.
        let (provider, model) = some_id.split_once('/').unwrap();
        state
            .store
            .disable_models(provider, &[json!(model)])
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            !ids(&after.0).contains(&some_id.as_str()),
            "disable {some_id}"
        );
        state
            .store
            .enable_models(provider, Some(&json!(model)))
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            ids(&after.0).contains(&some_id.as_str()),
            "enable {some_id}"
        );
        // Model alias pointing at a connected provider adds its id;
        // use a connection so the alias merge path runs.
        state
            .store
            .create_provider_connection(&json!({
                "provider": "cache-alias-provider",
                "authType": "apikey",
                "name": "cache-alias",
                "apiKey": "test-key",
                "isActive": true,
                "providerSpecificData": {"enabledModels": ["base-model"]},
            }))
            .unwrap();
        let _ = build_v1_llm_models_cached(&state, false).await;
        state
            .store
            .set_model_alias("cache-alias-name", "cache-alias-provider/aliased-model")
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            ids(&after.0).contains(&"cache-alias-provider/aliased-model"),
            "alias create"
        );
        state.store.delete_model_alias("cache-alias-name").unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            !ids(&after.0).contains(&"cache-alias-provider/aliased-model"),
            "alias delete"
        );
    }

    #[tokio::test]
    async fn node_prefix_mutations_invalidate() {
        let (_db, state) = test_state("node");
        // Connection whose provider id is a provider-node id: the
        // node prefix becomes the output alias.
        let node = state
            .store
            .create_provider_node(&json!({
                "id": "openai-compatible-cache-node",
                "type": "openai-compatible",
                "name": "cache-node",
                "prefix": "cacheprefix",
                "apiType": "chat",
                "baseUrl": "https://example.invalid/v1",
            }))
            .unwrap();
        let node_id = node["id"].as_str().unwrap().to_string();
        state
            .store
            .create_provider_connection(&json!({
                "provider": node_id,
                "authType": "apikey",
                "name": "cache-node-conn",
                "apiKey": "test-key",
                "isActive": true,
                "providerSpecificData": {"enabledModels": ["node-model"]},
            }))
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            ids(&after.0).contains(&"cacheprefix/node-model"),
            "node create"
        );
        state
            .store
            .update_provider_node(&node_id, &json!({"prefix": "cacheprefix2"}))
            .unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            ids(&after.0).contains(&"cacheprefix2/node-model"),
            "node update"
        );
        assert!(
            !ids(&after.0).contains(&"cacheprefix/node-model"),
            "node update"
        );
        state.store.delete_provider_node(&node_id).unwrap();
        let after = build_v1_llm_models_cached(&state, false).await;
        assert!(
            !ids(&after.0).contains(&"cacheprefix2/node-model"),
            "node delete"
        );
    }

    #[tokio::test]
    async fn key_access_and_settings_changes_invalidate_key() {
        let (_db, state) = test_state("key-settings");
        let _ = build_v1_llm_models_cached(&state, false).await;
        let key_before = key_of(&state);
        let created = state
            .store
            .create_api_key(
                &json!("cache-key"),
                "machine",
                "sk-cache-test",
                "key-1",
                "2026-12-12T00:00:00Z",
                1,
                "[\"openai/gpt-4o\"]",
            )
            .unwrap();
        assert_ne!(key_before, key_of(&state), "key create");
        let key_before = key_of(&state);
        state
            .store
            .update_api_key(
                created["id"].as_str().unwrap(),
                None,
                Some(1),
                Some("[\"openai/gpt-4o-mini\"]".to_string()),
            )
            .unwrap();
        assert_ne!(key_before, key_of(&state), "key access update");
        let key_before = key_of(&state);
        state
            .store
            .delete_api_key(created["id"].as_str().unwrap())
            .unwrap();
        assert_ne!(key_before, key_of(&state), "key delete");
        let key_before = key_of(&state);
        state
            .store
            .update_settings(&json!({"cacheTestSetting": true}))
            .unwrap();
        assert_ne!(key_before, key_of(&state), "settings update");
        // Output is unchanged by those inputs, and still identical
        // to an uncached build after the forced rebuild.
        let after = build_v1_llm_models_cached(&state, false).await;
        let snapshot = ModelsSnapshot::read(&state.store);
        let uncached = crate::build_v1_llm_models_uncached(&snapshot, false).await;
        assert_eq!(after, uncached);
    }

    #[test]
    fn catalog_overlay_stamp_tracks_file_changes() {
        let dir = std::env::temp_dir().join(format!(
            "openproxy-models-cache-stamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("model-catalog.json");
        let missing = catalog_overlay_stamp(&file);
        std::fs::write(&file, "{\"models\":{}}").unwrap();
        let present = catalog_overlay_stamp(&file);
        assert_ne!(missing, present, "catalog file appearing");
        std::fs::write(&file, "{\"models\":{\"a\":{}},\"providers\":{}}").unwrap();
        assert_ne!(
            present,
            catalog_overlay_stamp(&file),
            "catalog rewrite (len)"
        );
        std::fs::remove_file(&file).unwrap();
        assert_eq!(missing, catalog_overlay_stamp(&file), "catalog removed");
    }

    #[test]
    fn network_dependent_builds_bypass_cache() {
        let (_db, state) = test_state("bypass");
        assert!(ModelsSnapshot::read(&state.store).cacheable(false));
        // Live provider without enabledModels: resolver may run.
        let live = state
            .store
            .create_provider_connection(&json!({
                "provider": "kimchi",
                "authType": "apikey",
                "name": "live",
                "apiKey": "test-key",
                "isActive": true,
            }))
            .unwrap();
        assert!(
            !ModelsSnapshot::read(&state.store).cacheable(false),
            "live provider bypasses"
        );
        // Explicit enabledModels suppresses the live resolver.
        state
            .store
            .update_provider_connection(
                live["id"].as_str().unwrap(),
                &json!({"providerSpecificData": {"enabledModels": ["m1"]}}),
            )
            .unwrap();
        assert!(
            ModelsSnapshot::read(&state.store).cacheable(false),
            "enabledModels makes it cacheable"
        );
        state
            .store
            .delete_provider_connection(live["id"].as_str().unwrap())
            .unwrap();
        // Compatible node with key+baseUrl and no static models:
        // dynamic fetch may run, unless the caller skips it.
        let node = state
            .store
            .create_provider_node(&json!({
                "id": "openai-compatible-cache-compat",
                "type": "openai-compatible",
                "name": "cache-compat",
                "prefix": "cachecompat",
                "apiType": "chat",
                "baseUrl": "https://example.invalid/v1",
            }))
            .unwrap();
        let node_id = node["id"].as_str().unwrap().to_string();
        state
            .store
            .create_provider_connection(&json!({
                "provider": node_id,
                "authType": "apikey",
                "name": "compat",
                "apiKey": "test-key",
                "isActive": true,
                "providerSpecificData": {"baseUrl": "https://example.invalid/v1"},
            }))
            .unwrap();
        let snapshot = ModelsSnapshot::read(&state.store);
        assert!(!snapshot.cacheable(false), "compatible-node fetch bypasses");
        assert!(snapshot.cacheable(true), "skip_dynamic_fetch is cacheable");
        assert_ne!(snapshot.cache_key(false), snapshot.cache_key(true));
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    async fn body_bytes(resp: Response) -> Vec<u8> {
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    fn sample_body() -> ModelsBody {
        // Repetitive JSON well above the gzip threshold, shaped
        // like the real catalog body.
        let mut body = b"{\"object\":\"list\",\"data\":[".to_vec();
        for i in 0..200 {
            body.extend_from_slice(
                format!("{{\"id\":\"provider/model-{i}\",\"object\":\"model\"}},").as_bytes(),
            );
        }
        body.extend_from_slice(b"]}");
        ModelsBody::from_vec(body)
    }

    #[test]
    fn etag_stable_for_same_body_and_changes_with_body() {
        let a = sample_body();
        let b = sample_body();
        assert_eq!(a.etag_for(false), b.etag_for(false), "same bytes, same tag");
        assert!(a.etag_for(false).starts_with('"') && a.etag_for(false).ends_with('"'));
        assert_ne!(a.etag_for(false), a.etag_for(true), "per-variant tags");
        assert!(a.etag_for(true).ends_with("-gzip\""));
        let changed = ModelsBody::from_vec(b"{\"object\":\"list\",\"data\":[]}".to_vec());
        assert_ne!(a.etag_for(false), changed.etag_for(false));
    }

    #[test]
    fn accept_encoding_negotiation() {
        assert!(!accepts_gzip(&headers(&[])), "absent = identity");
        assert!(accepts_gzip(&headers(&[("accept-encoding", "gzip")])));
        assert!(accepts_gzip(&headers(&[(
            "accept-encoding",
            "br, gzip;q=0.8, deflate"
        )])));
        assert!(accepts_gzip(&headers(&[("accept-encoding", "GZIP")])));
        assert!(accepts_gzip(&headers(&[("accept-encoding", "*")])));
        assert!(
            !accepts_gzip(&headers(&[("accept-encoding", "gzip;q=0, *;q=1")])),
            "explicit refusal beats wildcard"
        );
        assert!(!accepts_gzip(&headers(&[("accept-encoding", "*;q=0")])));
        assert!(!accepts_gzip(&headers(&[(
            "accept-encoding",
            "br, deflate"
        )])));
        assert!(
            accepts_gzip(&headers(&[
                ("accept-encoding", "br"),
                ("accept-encoding", "gzip"),
            ])),
            "multiple header lines"
        );
    }

    #[test]
    fn if_none_match_weak_comparison() {
        let etag = "\"123-abcdef\"";
        assert!(if_none_match_matches(
            &headers(&[("if-none-match", etag)]),
            etag
        ));
        assert!(if_none_match_matches(
            &headers(&[("if-none-match", "W/\"123-abcdef\"")]),
            etag
        ));
        assert!(if_none_match_matches(
            &headers(&[("if-none-match", "\"other\", \"123-abcdef\"")]),
            etag
        ));
        assert!(if_none_match_matches(
            &headers(&[("if-none-match", "*")]),
            etag
        ));
        assert!(!if_none_match_matches(
            &headers(&[("if-none-match", "\"123-abcdef-gzip\"")]),
            etag
        ));
        assert!(!if_none_match_matches(&headers(&[]), etag));
    }

    #[tokio::test]
    async fn respond_identity_gzip_round_trip_and_304() {
        let body = sample_body();
        // No Accept-Encoding: exact identity bytes, no encoding.
        let resp = body.respond(&headers(&[]));
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        let etag = resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(etag, body.etag_for(false));
        let vary = resp
            .headers()
            .get(header::VARY)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        for field in ["Accept-Encoding", "Authorization", "X-Api-Key"] {
            assert!(vary.contains(field), "Vary missing {field}: {vary}");
        }
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-cache"
        );
        assert_eq!(body_bytes(resp).await, &**body.identity());

        // Gzip: round-trips to the identical JSON bytes.
        let resp = body.respond(&headers(&[("accept-encoding", "gzip")]));
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            resp.headers().get(header::ETAG).unwrap().to_str().unwrap(),
            body.etag_for(true)
        );
        assert_eq!(resp.headers().get(header::VARY).unwrap(), vary.as_str());
        let gz = body_bytes(resp).await;
        assert!(gz.len() < body.identity().len(), "compressed smaller");
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(gz.as_slice()),
            &mut decoded,
        )
        .unwrap();
        assert_eq!(decoded, &**body.identity(), "gzip round-trip identical");

        // Conditional: matching tag (either variant, with its
        // encoding selected) is a bodyless 304 carrying the
        // validators; a stale tag is a full 200.
        for (pairs, tag) in [
            (vec![("if-none-match", etag.as_str())], etag.clone()),
            (
                vec![
                    ("accept-encoding", "gzip"),
                    ("if-none-match", body.etag_for(true).leak() as &str),
                ],
                body.etag_for(true),
            ),
        ] {
            let resp = body.respond(&headers(&pairs));
            assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
            assert_eq!(resp.headers().get(header::ETAG).unwrap(), tag.as_str());
            assert_eq!(resp.headers().get(header::VARY).unwrap(), vary.as_str());
            assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
            assert!(resp.headers().get(header::CONTENT_TYPE).is_none());
            assert!(body_bytes(resp).await.is_empty(), "304 has no body");
        }
        let resp = body.respond(&headers(&[("if-none-match", "\"stale\"")]));
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_bytes(resp).await, &**body.identity());

        // Small bodies stay identity even when gzip is accepted.
        let small = ModelsBody::from_vec(b"{\"object\":\"list\",\"data\":[]}".to_vec());
        let resp = small.respond(&headers(&[("accept-encoding", "gzip")]));
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(
            resp.headers().get(header::ETAG).unwrap().to_str().unwrap(),
            small.etag_for(false)
        );
    }

    #[tokio::test]
    async fn handler_etag_304_gzip_and_catalog_change() {
        let (_db, state) = test_state("handler-etag");
        let get = |state: AppState, pairs: Vec<(String, String)>| async move {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.append(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(&value).unwrap(),
                );
            }
            crate::v1_models_get(
                axum::extract::State(state),
                map,
                "/v1/models".parse().unwrap(),
            )
            .await
        };

        let resp = get(state.clone(), vec![]).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        let etag = resp
            .headers()
            .get(header::ETAG)
            .expect("ETag on /v1/models")
            .to_str()
            .unwrap()
            .to_string();
        let identity = body_bytes(resp).await;
        assert!(identity.len() > 100_000, "catalog body: {}", identity.len());

        // Revalidation with the same tag: 304, no body.
        let resp = get(state.clone(), vec![("if-none-match".into(), etag.clone())]).await;
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
        assert!(body_bytes(resp).await.is_empty());

        // Gzip variant decompresses to the identity bytes and
        // revalidates under its own tag.
        let resp = get(
            state.clone(),
            vec![("accept-encoding".into(), "gzip".into())],
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        let gzip_etag = resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(gzip_etag, etag);
        let gz = body_bytes(resp).await;
        assert!(
            gz.len() < identity.len() / 2,
            "gzip {} vs {}",
            gz.len(),
            identity.len()
        );
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(gz.as_slice()),
            &mut decoded,
        )
        .unwrap();
        assert_eq!(decoded, identity);
        let resp = get(
            state.clone(),
            vec![
                ("accept-encoding".into(), "gzip".into()),
                ("if-none-match".into(), gzip_etag),
            ],
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);

        // A catalog change (new combo) changes the ETag, and the
        // old tag no longer revalidates.
        state
            .store
            .create_combo(
                "combo-etag",
                "etag-test-combo",
                None,
                &json!(["openai/gpt-4o"]),
                "2026-12-14T00:00:00Z",
            )
            .unwrap();
        let resp = get(state.clone(), vec![("if-none-match".into(), etag.clone())]).await;
        assert_eq!(resp.status(), StatusCode::OK, "stale tag refetches");
        let new_etag = resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(new_etag, etag, "ETag changes with catalog");
        let changed = body_bytes(resp).await;
        assert!(
            changed
                .windows(b"etag-test-combo".len())
                .any(|w| w == b"etag-test-combo"),
            "new combo in refetched body"
        );
    }

    /// Sizes + responder timing for the real catalog body:
    /// `cargo test --release -p openproxy-server
    /// bench_v1_models_response -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "benchmark; run explicitly in release mode"]
    async fn bench_v1_models_response() {
        let (_db, state) = test_state("bench-response");
        let body = v1_models_body_cached(&state, false).await.unwrap();
        let identity_len = body.identity().len();
        let gzip_len = body.gzip_bytes().len();
        eprintln!(
            "bench: /v1/models identity {identity_len} B, gzip {gzip_len} B ({:.1}% of identity)",
            gzip_len as f64 * 100.0 / identity_len as f64
        );
        let n = 1000;
        for (label, pairs) in [
            ("identity 200", vec![]),
            (
                "gzip 200 (precompressed)",
                vec![("accept-encoding", "gzip")],
            ),
            (
                "identity 304",
                vec![("if-none-match", body.etag_for(false).leak() as &str)],
            ),
        ] {
            let map = headers(&pairs);
            let t = std::time::Instant::now();
            let mut total = 0usize;
            for _ in 0..n {
                let resp = body.respond(&map);
                total += resp.status().as_u16() as usize;
            }
            eprintln!(
                "bench: respond {label} {:.1} us/call (n={n}, total={total})",
                t.elapsed().as_secs_f64() * 1e6 / n as f64
            );
        }
        // One-off costs paid once per catalog change / first
        // gzip poll, for scale.
        let t = std::time::Instant::now();
        let fresh = ModelsBody::from_vec(body.identity().to_vec());
        eprintln!(
            "bench: etag hash {:.2} ms, gzip encode {:.2} ms (once per change)",
            t.elapsed().as_secs_f64() * 1000.0,
            {
                let t = std::time::Instant::now();
                std::hint::black_box(fresh.gzip_bytes());
                t.elapsed().as_secs_f64() * 1000.0
            }
        );
    }
}
