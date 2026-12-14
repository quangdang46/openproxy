//! Strong-ETag / gzip conditional responses for large GET JSON,
//! generalizing the `/v1/models` pattern (commit 25ad806,
//! `v1_models_cache::ModelsBody`) to the other big catalog /
//! providers / usage payloads.
//!
//! Measured on a fresh DB (identity -> gzip):
//! `/api/models` 399,289 -> 34,626 B, `/v1beta/models`
//! 320,611 -> 22,541 B, `/api/catalog` 99,953 -> 14,499 B,
//! `/api/pricing` 9,273 -> 1,691 B, `/api/cli-tools/all-statuses`
//! 2,219 -> 520 B. The remaining allowlisted endpoints are small
//! on an empty DB but grow with operator data (provider
//! connections, usage rows/logs, combos), so the middleware
//! applies the same treatment only once a body reaches
//! [`GZIP_MIN_BYTES`]; below that the response is untouched.
//!
//! Two application points, one body type:
//! - Static embedded-catalog bodies (`/api/catalog`,
//!   `/v1beta/models`) are built once into a [`ConditionalJsonBody`]
//!   in a `OnceLock` by their handlers, so polls never re-serialize,
//!   re-hash, or re-compress — same as the cached `/v1/models` body.
//! - Dynamic dashboard bodies go through
//!   [`conditional_json_middleware`], an exact-path allowlist. The
//!   handler still builds the body per request (auth and freshness
//!   are unchanged); the middleware only adds validators /
//!   compression to the finished bytes, and a matching
//!   `If-None-Match` turns the transfer into a bodyless 304. The
//!   gzip variant is memoized in a bounded content-addressed cache
//!   (`GzipCache`, keyed by body length + full SHA-256), so a
//!   dashboard polling an unchanged body re-hashes (cheap, and the
//!   source of the ETag) but does not re-compress. Identity and
//!   304 responses never touch the cache.
//!
//! Safety rules:
//! - The middleware layer sits *inside* the dashboard guard, so
//!   authentication/authorization runs before any 304 is issued —
//!   an unauthenticated revalidation gets the guard's 401, never a
//!   304 confirming a body it may not see.
//! - `Cache-Control: private, no-cache` + `Vary` over every auth
//!   header the guard/handlers read (`Cookie`, `Authorization`,
//!   `X-Api-Key`, `X-Goog-Api-Key`, `X-9r-Cli-Token`): a private
//!   cache may store the body but must revalidate, and variants
//!   are keyed per credential, so one user's body is never served
//!   to another from cache.
//! - Allowlist only. Secret-bearing or raw-row GETs are excluded
//!   even though they can grow: `/api/keys` (full key material),
//!   `/api/settings` (already `no-store`), `/api/provider-nodes`
//!   and `/api/proxy-pools` (raw rows may carry credentials),
//!   auth/oauth, DB backup export, SSE streams, and GETs that
//!   fetch upstream (`suggested-models`, per-provider models,
//!   quota/usage-by-connection, TTS voices, kilo free-models).
//! - The gzip cache is consulted only after the guard and handler
//!   have produced this request's body, and only by that body's
//!   hash — never by path, query, or credential. A hit therefore
//!   reuses the compressed form of byte-identical content the
//!   caller was already authorized to receive in full; changed
//!   content hashes to a different key and misses, so there is no
//!   stale-entry invalidation to get wrong and no way for a hit
//!   to answer (or 304) ahead of authentication. Only gzip bytes
//!   are retained, bounded by `GZIP_CACHE_MAX_ENTRIES` /
//!   `GZIP_CACHE_MAX_BYTES` with LRU eviction, and only for the
//!   allowlisted credential-stripped paths above.
//! - Responses that already carry `ETag`, `Content-Encoding`,
//!   `Cache-Control`, `Set-Cookie`, or `Content-Disposition`, are
//!   not 200 `application/json`, have unknown/oversized length
//!   (streaming), or answer a `Range` request pass through
//!   byte-identical.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use sha2::Digest as _;

/// Below this size gzip framing/CPU costs more than it saves;
/// identity is served even to gzip-accepting clients, and the
/// middleware leaves such responses entirely untouched.
pub(crate) const GZIP_MIN_BYTES: usize = 1024;

/// Middleware buffering cap. Allowlisted bodies are already fully
/// materialized JSON; this only bounds the extra gzip copy. A
/// larger body (pathological connection/usage table) is served
/// identity exactly as before.
const MAX_CONDITIONAL_BYTES: u64 = 16 * 1024 * 1024;

/// Bounds for the dynamic-body gzip cache. A dashboard polls on
/// the order of a dozen allowlisted endpoints (some in a few
/// query variants) whose gzip forms are typically 0.5–35 KiB, so
/// 32 entries / 8 MiB retained covers the working set with wide
/// margin while capping the memory a pathological usage/log
/// table can pin. A single gzip form over
/// `GZIP_CACHE_MAX_ENTRY_BYTES` is served but not retained, so
/// one huge body cannot evict the whole working set.
const GZIP_CACHE_MAX_ENTRIES: usize = 32;
const GZIP_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
const GZIP_CACHE_MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;

/// Auth/negotiation variance for dashboard (`/api/*`) bodies: the
/// session cookie, bearer/API-key headers, and the CLI token the
/// guard accepts. Query-string variance is in the URL itself.
pub(crate) const VARY_DASHBOARD: &str =
    "Accept-Encoding, Cookie, Authorization, X-Api-Key, X-Goog-Api-Key, X-9r-Cli-Token";

/// Auth/negotiation variance for public-LLM (`/v1beta/*`) bodies.
pub(crate) const VARY_API_KEY: &str =
    "Accept-Encoding, Authorization, X-Api-Key, X-Goog-Api-Key, X-9r-Cli-Token";

/// Exact GET paths the middleware may make conditional. See the
/// module docs for what is deliberately absent and why.
const CONDITIONAL_PATHS: &[&str] = &[
    // Catalog / models (state-shaped variants of the static list).
    "/api/models",
    "/api/models/alias",
    "/api/models/availability",
    "/api/models/catalog-sync",
    "/api/models/custom",
    "/api/models/disabled",
    "/api/models/favorites",
    "/api/pricing",
    "/api/tags",
    // Providers / combos (credential-stripped shapes only).
    "/api/combos",
    "/api/combos/presets",
    "/api/providers",
    "/api/providers/client",
    // Usage aggregates and logs (not the SSE stream, not the
    // upstream quota fetch under /api/usage/{connectionId}).
    "/api/usage/chart",
    "/api/usage/daily",
    "/api/usage/history",
    "/api/usage/logs",
    "/api/usage/providers",
    "/api/usage/request-details",
    "/api/usage/request-logs",
    "/api/usage/stats",
    // Status/log aggregates that grow with activity.
    "/api/cache/stats",
    "/api/cli-tools/all-statuses",
    "/api/compression/stats",
    "/api/observability/logs",
    "/api/pxpipe/logs",
    "/api/pxpipe/stats",
];

fn is_conditional_path(path: &str) -> bool {
    CONDITIONAL_PATHS.contains(&path)
}

/// Content address of one dynamic body: identity length plus the
/// full SHA-256 (the ETag exposes only its first 16 bytes; the
/// cache key keeps all 32 so a hit is byte-identical content,
/// not merely a shared tag prefix).
type GzipCacheKey = (usize, [u8; 32]);

struct GzipCacheEntry {
    gzip: Arc<[u8]>,
    /// Monotonic use counter for LRU eviction.
    last_used: u64,
}

/// Bounded LRU memo of gzip variants for dynamic bodies, keyed
/// by content hash. Bounds are fields (not just the constants)
/// so tests can exercise eviction with a tiny cache. Eviction is
/// a linear scan for the oldest entry — at most
/// `GZIP_CACHE_MAX_ENTRIES` entries, so no linked-list LRU is
/// warranted.
struct GzipCache {
    entries: HashMap<GzipCacheKey, GzipCacheEntry>,
    /// Sum of retained gzip lengths; kept in sync on
    /// insert/replace/evict.
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
    max_entry_bytes: usize,
}

impl GzipCache {
    fn new(max_entries: usize, max_bytes: usize, max_entry_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            max_entries,
            max_bytes,
            max_entry_bytes,
        }
    }

    fn get(&mut self, key: &GzipCacheKey) -> Option<Arc<[u8]>> {
        let entry = self.entries.get_mut(key)?;
        self.tick += 1;
        entry.last_used = self.tick;
        Some(Arc::clone(&entry.gzip))
    }

    /// Retain `gzip` under `key`, evicting least-recently-used
    /// entries until both bounds hold. Oversized single entries
    /// (and a zero entry bound) are simply not retained; the
    /// caller still serves the bytes it computed.
    fn insert(&mut self, key: GzipCacheKey, gzip: Arc<[u8]>) {
        if self.max_entries == 0 || gzip.len() > self.max_entry_bytes || gzip.len() > self.max_bytes
        {
            return;
        }
        self.tick += 1;
        let last_used = self.tick;
        if let Some(old) = self.entries.insert(key, GzipCacheEntry { gzip, last_used }) {
            self.total_bytes -= old.gzip.len();
        }
        self.total_bytes += self.entries[&key].gzip.len();
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            // The just-inserted entry is most-recently-used, so
            // it is never the victim while any other entry (or a
            // satisfiable bound) remains.
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&victim) {
                self.total_bytes -= evicted.gzip.len();
            }
        }
    }
}

/// Process-wide cache for middleware (dynamic) bodies. Static
/// bodies keep their own per-body `OnceLock` and never enter
/// this cache, so they cannot evict the dynamic working set.
fn dynamic_gzip_cache() -> &'static Mutex<GzipCache> {
    static CACHE: OnceLock<Mutex<GzipCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(GzipCache::new(
            GZIP_CACHE_MAX_ENTRIES,
            GZIP_CACHE_MAX_BYTES,
            GZIP_CACHE_MAX_ENTRY_BYTES,
        ))
    })
}

/// Cache lookup around a compression closure. The lock is held
/// only for the map operations, never during compression, so a
/// slow encode cannot stall hits for other bodies; two
/// concurrent misses on the same body may both compress, and the
/// second insert replaces the first with equivalent bytes (same
/// input, same encoder settings). A poisoned lock is recovered
/// rather than failing the request: the cache is a pure memo,
/// so its contents are always safe to keep using.
fn cached_gzip_with(
    cache: &Mutex<GzipCache>,
    key: GzipCacheKey,
    compute: impl FnOnce() -> Arc<[u8]>,
) -> Arc<[u8]> {
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit;
    }
    let gzip = compute();
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, Arc::clone(&gzip));
    gzip
}

fn gzip_encode(identity: &[u8]) -> Arc<[u8]> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing to a Vec cannot fail; there is no fallback
    // representation to serve under a gzip label.
    encoder.write_all(identity).expect("gzip encode into Vec");
    Arc::from(encoder.finish().expect("gzip finish into Vec"))
}

/// One serialized JSON body plus its validators/variants.
///
/// ETags are strong and per-variant: `"<len>-<sha256[..16] hex>"`
/// for identity and the same with a `-gzip` suffix for the gzip
/// representation, since their bytes differ. The tag is a pure
/// function of the body bytes, so it is stable across restarts for
/// the same body and changes exactly when the body does — no
/// separate invalidation to keep in sync. `If-None-Match` is
/// evaluated against the variant that would be selected for this
/// request's `Accept-Encoding` (RFC 9110 §13.1.2), so a client
/// that switches encodings re-fetches once.
pub(crate) struct ConditionalJsonBody {
    identity: Arc<[u8]>,
    /// Computed on first gzip-accepting request, then shared.
    /// Used by static/cached bodies (once per process); dynamic
    /// middleware bodies use `dynamic_gzip_cache` instead,
    /// since the body object itself is per-request.
    gzip: OnceLock<Arc<[u8]>>,
    /// Full body digest: source of the ETag and, for dynamic
    /// bodies, the gzip-cache key.
    digest: [u8; 32],
    /// Memoize the gzip variant in the shared bounded cache
    /// (dynamic middleware bodies only).
    shared_gzip_cache: bool,
    /// Quoted identity ETag; the gzip tag inserts `-gzip`.
    etag: String,
    vary: &'static str,
    /// Expose ETag/Content-Encoding to cross-origin readers
    /// (public-LLM routes that already send `ACAO: *`).
    expose_validators: bool,
}

impl ConditionalJsonBody {
    pub(crate) fn from_vec(body: Vec<u8>, vary: &'static str) -> Self {
        Self::new(body, vary, false)
    }

    /// A per-request dynamic body (middleware path): its gzip
    /// variant is memoized by content hash in the shared bounded
    /// cache, so repeat polls of an unchanged body skip
    /// compression. The ETag is derived from the same digest, so
    /// validator and cached variant can never disagree.
    pub(crate) fn from_dynamic_vec(body: Vec<u8>, vary: &'static str) -> Self {
        Self::new(body, vary, true)
    }

    fn new(body: Vec<u8>, vary: &'static str, shared_gzip_cache: bool) -> Self {
        let digest: [u8; 32] = sha2::Sha256::digest(&body).into();
        let mut etag = format!("\"{}-", body.len());
        for byte in &digest[..16] {
            etag.push_str(&format!("{byte:02x}"));
        }
        etag.push('"');
        Self {
            identity: Arc::from(body),
            gzip: OnceLock::new(),
            digest,
            shared_gzip_cache,
            etag,
            vary,
            expose_validators: false,
        }
    }

    pub(crate) fn expose_validators(mut self) -> Self {
        self.expose_validators = true;
        self
    }

    #[cfg(test)]
    pub(crate) fn identity(&self) -> &Arc<[u8]> {
        &self.identity
    }

    pub(crate) fn etag_for(&self, gzip: bool) -> String {
        if gzip {
            format!("{}-gzip\"", &self.etag[..self.etag.len() - 1])
        } else {
            self.etag.clone()
        }
    }

    pub(crate) fn gzip_bytes(&self) -> Arc<[u8]> {
        if self.shared_gzip_cache {
            // Keyed by this request's already-authorized body
            // content (see module docs): a hit is the compressed
            // form of byte-identical bytes, a changed body is a
            // different key and recomputes.
            return cached_gzip_with(
                dynamic_gzip_cache(),
                (self.identity.len(), self.digest),
                || gzip_encode(&self.identity),
            );
        }
        Arc::clone(self.gzip.get_or_init(|| gzip_encode(&self.identity)))
    }

    /// Build the response for one request: 304 when
    /// `If-None-Match` matches the selected variant, else 200
    /// with the gzip variant when accepted (and worth it), else
    /// the exact identity bytes. `Cache-Control: private,
    /// no-cache` lets clients store the body but forces
    /// revalidation, which is what makes the ETag useful without
    /// ever serving a stale or cross-user body.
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
        headers.insert(header::VARY, HeaderValue::from_static(self.vary));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        if self.expose_validators {
            // ETag/Content-Encoding are not CORS-safelisted
            // response headers; expose them so cross-origin
            // pollers can revalidate too.
            headers.insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static("ETag, Content-Encoding"),
            );
        }
        resp
    }
}

/// Whether `Accept-Encoding` permits gzip: an explicit `gzip`
/// entry wins (including `gzip;q=0` refusal), else a `*` entry
/// with q>0 permits it. Absent header = identity only, preserving
/// the pre-compression bytes for clients that never asked.
/// Server preference: any q>0 gzip acceptance selects gzip.
pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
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
pub(crate) fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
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

/// Middleware: make allowlisted large GET JSON responses
/// conditional/compressed. Everything else — other methods,
/// other paths, `Range` requests, non-200 / non-JSON / streaming
/// / already-validated / `no-store` / cookie-setting responses,
/// and bodies under [`GZIP_MIN_BYTES`] — passes through
/// untouched. Must be layered inside the dashboard guard so auth
/// precedes any 304 (see module docs).
pub(crate) async fn conditional_json_middleware(req: Request, next: Next) -> Response {
    let eligible_request = req.method() == Method::GET
        && is_conditional_path(req.uri().path())
        && !req.headers().contains_key(header::RANGE);
    if !eligible_request {
        return next.run(req).await;
    }
    let request_headers = req.headers().clone();
    let resp = next.run(req).await;

    let headers = resp.headers();
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        });
    let already_shaped = [
        header::ETAG,
        header::CONTENT_ENCODING,
        header::CACHE_CONTROL,
        header::SET_COOKIE,
        header::CONTENT_DISPOSITION,
    ]
    .iter()
    .any(|name| headers.contains_key(name));
    // Exact size only: a streaming body (unknown length) is never
    // buffered here.
    let exact_len = http_body::Body::size_hint(resp.body()).exact();
    let eligible_response = resp.status() == StatusCode::OK
        && is_json
        && !already_shaped
        && exact_len
            .is_some_and(|len| len >= GZIP_MIN_BYTES as u64 && len <= MAX_CONDITIONAL_BYTES);
    if !eligible_response {
        return resp;
    }

    let (parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_CONDITIONAL_BYTES as usize).await else {
        // The body was declared exact-size JSON but failed to
        // materialize; there is no identity fallback left to
        // serve, so surface a plain 500 instead of a truncation.
        let mut resp = Response::new(axum::body::Body::from(
            "{\"error\":\"Failed to read response body\"}",
        ));
        *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        return resp;
    };
    let conditional = ConditionalJsonBody::from_dynamic_vec(bytes.to_vec(), VARY_DASHBOARD);
    let mut out = conditional.respond(&request_headers);
    // Preserve handler headers (CORS etc.) that the conditional
    // response does not own; content-length is dropped so hyper
    // recomputes it for the identity/gzip/304 variant actually
    // sent.
    for (name, value) in &parts.headers {
        if matches!(
            *name,
            header::CONTENT_TYPE
                | header::CONTENT_LENGTH
                | header::CONTENT_ENCODING
                | header::ETAG
                | header::VARY
                | header::CACHE_CONTROL
        ) {
            continue;
        }
        out.headers_mut().append(name.clone(), value.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt as _;

    async fn body_bytes(resp: Response) -> Vec<u8> {
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    fn gunzip(bytes: &[u8]) -> Vec<u8> {
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(bytes), &mut decoded).unwrap();
        decoded
    }

    /// Repetitive JSON well above the gzip threshold.
    fn large_json() -> Vec<u8> {
        let mut body = b"{\"items\":[".to_vec();
        for i in 0..200 {
            body.extend_from_slice(
                format!("{{\"id\":\"item-{i}\",\"kind\":\"model\"}},").as_bytes(),
            );
        }
        body.extend_from_slice(b"]}");
        body
    }

    #[test]
    fn allowlist_excludes_secret_bearing_and_streaming_paths() {
        for path in [
            "/api/models",
            "/api/pricing",
            "/api/providers",
            "/api/providers/client",
            "/api/usage/stats",
            "/api/usage/logs",
            "/api/combos",
        ] {
            assert!(is_conditional_path(path), "{path} allowlisted");
        }
        for path in [
            // Full key material / raw credential rows / no-store.
            "/api/keys",
            "/api/keys/abc",
            "/api/settings",
            "/api/provider-nodes",
            "/api/proxy-pools",
            // Auth, backups, streams, upstream fetches.
            "/api/auth/status",
            "/api/db-backups/export",
            "/api/usage/stream",
            "/api/usage/conn-1",
            "/api/providers/suggested-models",
            "/api/providers/openai/models",
            "/api/providers/web-login",
            "/api/media-providers/tts/voices",
            // Already conditional in-handler.
            "/v1/models",
            "/v1beta/models",
            "/api/catalog",
        ] {
            assert!(!is_conditional_path(path), "{path} excluded");
        }
    }

    #[tokio::test]
    async fn middleware_gzip_304_and_passthrough_rules() {
        let large = large_json();
        let app = Router::new()
            .route(
                "/api/providers",
                get({
                    let large = large.clone();
                    move || {
                        let large = large.clone();
                        async move {
                            let mut resp = Response::new(axum::body::Body::from(large));
                            resp.headers_mut().insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            resp.headers_mut().insert(
                                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                                HeaderValue::from_static("*"),
                            );
                            resp
                        }
                    }
                })
                .post({
                    let large = large.clone();
                    move || {
                        let large = large.clone();
                        async move {
                            let mut resp = Response::new(axum::body::Body::from(large));
                            resp.headers_mut().insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            resp
                        }
                    }
                }),
            )
            .route(
                "/api/keys",
                get({
                    let large = large.clone();
                    move || {
                        let large = large.clone();
                        async move {
                            let mut resp = Response::new(axum::body::Body::from(large));
                            resp.headers_mut().insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            resp
                        }
                    }
                }),
            )
            .route(
                "/api/combos",
                get(|| async { axum::Json(serde_json::json!({"combos": []})) }),
            )
            .route(
                "/api/pricing",
                get({
                    let large = large.clone();
                    move || {
                        let large = large.clone();
                        async move {
                            // Handler already set Cache-Control:
                            // middleware must not override it.
                            let mut resp = Response::new(axum::body::Body::from(large));
                            resp.headers_mut().insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            resp.headers_mut().insert(
                                header::CACHE_CONTROL,
                                HeaderValue::from_static("no-store"),
                            );
                            resp
                        }
                    }
                }),
            )
            .layer(axum::middleware::from_fn(conditional_json_middleware));

        let get_req = |uri: &str, pairs: &[(&str, &str)]| {
            let mut builder = axum::http::Request::builder().method("GET").uri(uri);
            for (name, value) in pairs {
                builder = builder.header(*name, *value);
            }
            builder.body(axum::body::Body::empty()).unwrap()
        };

        // Identity: exact bytes, strong ETag, private/no-cache,
        // Vary over auth headers, handler CORS preserved.
        let resp = app
            .clone()
            .oneshot(get_req("/api/providers", &[]))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        let etag = resp
            .headers()
            .get(header::ETAG)
            .expect("ETag on large providers body")
            .to_str()
            .unwrap()
            .to_string();
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-cache"
        );
        let vary = resp.headers().get(header::VARY).unwrap().to_str().unwrap();
        for field in ["Accept-Encoding", "Cookie", "Authorization", "X-Api-Key"] {
            assert!(vary.contains(field), "Vary missing {field}: {vary}");
        }
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "*",
            "handler headers preserved"
        );
        assert_eq!(body_bytes(resp).await, large);

        // Gzip variant round-trips and carries its own ETag.
        let resp = app
            .clone()
            .oneshot(get_req("/api/providers", &[("accept-encoding", "gzip")]))
            .await
            .unwrap();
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
        assert!(gz.len() < large.len(), "compressed smaller");
        assert_eq!(gunzip(&gz), large, "gzip round-trip identical");

        // Revalidation: matching tag -> bodyless 304 with
        // validators + preserved CORS; stale tag -> full 200.
        let resp = app
            .clone()
            .oneshot(get_req("/api/providers", &[("if-none-match", &etag)]))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(resp.headers().get(header::ETAG).unwrap(), etag.as_str());
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "*",
            "CORS rides on 304 too"
        );
        assert!(body_bytes(resp).await.is_empty(), "304 has no body");
        let resp = app
            .clone()
            .oneshot(get_req(
                "/api/providers",
                &[("accept-encoding", "gzip"), ("if-none-match", &gzip_etag)],
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
        let resp = app
            .clone()
            .oneshot(get_req("/api/providers", &[("if-none-match", "\"stale\"")]))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_bytes(resp).await, large);

        // Passthrough: non-allowlisted path, POST, small body,
        // handler Cache-Control, and Range requests are untouched
        // (no ETag, identity bytes even when gzip is accepted).
        for (method, uri, pairs) in [
            ("GET", "/api/keys", vec![("accept-encoding", "gzip")]),
            ("POST", "/api/providers", vec![("accept-encoding", "gzip")]),
            (
                "GET",
                "/api/providers",
                vec![("accept-encoding", "gzip"), ("range", "bytes=0-99")],
            ),
            ("GET", "/api/pricing", vec![("accept-encoding", "gzip")]),
        ] {
            let mut builder = axum::http::Request::builder().method(method).uri(uri);
            for (name, value) in &pairs {
                builder = builder.header(*name, *value);
            }
            let resp = app
                .clone()
                .oneshot(builder.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{method} {uri}");
            assert!(
                resp.headers().get(header::ETAG).is_none(),
                "{method} {uri} untouched"
            );
            assert!(
                resp.headers().get(header::CONTENT_ENCODING).is_none(),
                "{method} {uri} identity"
            );
            assert_eq!(body_bytes(resp).await, large, "{method} {uri} bytes");
        }
        let resp = app
            .clone()
            .oneshot(get_req("/api/combos", &[("accept-encoding", "gzip")]))
            .await
            .unwrap();
        assert!(
            resp.headers().get(header::ETAG).is_none(),
            "small body untouched"
        );
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(body_bytes(resp).await, b"{\"combos\":[]}");
    }

    #[test]
    fn gzip_cache_hit_skips_recompute_and_bounds_evict_lru() {
        use std::cell::Cell;

        let key = |n: u8| (100usize, [n; 32]);
        let computes = Cell::new(0usize);
        let compute = |byte: u8, len: usize| {
            computes.set(computes.get() + 1);
            Arc::<[u8]>::from(vec![byte; len])
        };

        // Hit: same content key returns the retained Arc without
        // recomputing; a different key computes afresh.
        let cache = Mutex::new(GzipCache::new(2, 1024, 1024));
        let first = cached_gzip_with(&cache, key(1), || compute(1, 10));
        let again = cached_gzip_with(&cache, key(1), || compute(9, 10));
        assert!(Arc::ptr_eq(&first, &again), "hit reuses retained bytes");
        assert_eq!(computes.get(), 1, "hit does not recompute");
        let _ = cached_gzip_with(&cache, key(2), || compute(2, 10));
        assert_eq!(computes.get(), 2, "new content key misses");

        // Entry bound + LRU: touching key 1 makes key 2 the
        // victim when key 3 arrives.
        let _ = cached_gzip_with(&cache, key(1), || compute(9, 10));
        let _ = cached_gzip_with(&cache, key(3), || compute(3, 10));
        {
            let cache = cache.lock().unwrap();
            assert_eq!(cache.entries.len(), 2, "entry bound holds");
            assert!(cache.entries.contains_key(&key(1)), "recently used kept");
            assert!(!cache.entries.contains_key(&key(2)), "LRU evicted");
            assert!(cache.entries.contains_key(&key(3)), "new entry kept");
            assert_eq!(cache.total_bytes, 20);
        }

        // Byte bound: two 6-byte entries cannot both fit in 10.
        let cache = Mutex::new(GzipCache::new(10, 10, 10));
        let _ = cached_gzip_with(&cache, key(1), || compute(1, 6));
        let _ = cached_gzip_with(&cache, key(2), || compute(2, 6));
        {
            let cache = cache.lock().unwrap();
            assert!(cache.total_bytes <= 10, "byte bound holds");
            assert!(
                !cache.entries.contains_key(&key(1)),
                "LRU evicted for bytes"
            );
            assert!(cache.entries.contains_key(&key(2)));
        }
        // Replacing a key (concurrent-miss race) re-accounts its
        // size instead of double-counting.
        let _ = cached_gzip_with(&cache, key(3), || compute(3, 4));
        cache
            .lock()
            .unwrap()
            .insert(key(2), Arc::<[u8]>::from(vec![2u8; 2]));
        {
            let cache = cache.lock().unwrap();
            assert_eq!(cache.total_bytes, 6, "replace adjusts total");
            assert_eq!(cache.entries.len(), 2);
        }

        // Oversized single entry: served, never retained, so the
        // next poll recomputes rather than pinning it.
        let cache = Mutex::new(GzipCache::new(10, 100, 4));
        let before = computes.get();
        let served = cached_gzip_with(&cache, key(7), || compute(7, 5));
        assert_eq!(served.len(), 5, "oversized still served");
        let _ = cached_gzip_with(&cache, key(7), || compute(7, 5));
        assert_eq!(computes.get(), before + 2, "oversized not retained");
        assert!(cache.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn dynamic_gzip_cache_is_keyed_by_content() {
        // Unique marker so no other test's body shares this key.
        let mut body = b"{\"marker\":\"round35-gzip-cache\",\"items\":[".to_vec();
        for i in 0..200 {
            body.extend_from_slice(format!("{{\"id\":\"item-{i}\"}},").as_bytes());
        }
        body.extend_from_slice(b"]}");

        let a = ConditionalJsonBody::from_dynamic_vec(body.clone(), VARY_DASHBOARD);
        let b = ConditionalJsonBody::from_dynamic_vec(body.clone(), VARY_DASHBOARD);
        assert_eq!(a.etag_for(true), b.etag_for(true), "same body, same ETag");
        let gz_a = a.gzip_bytes();
        assert!(
            Arc::ptr_eq(&gz_a, &b.gzip_bytes()),
            "same body reuses cached gzip"
        );
        assert_eq!(gunzip(&gz_a), body);

        // Invalidation by content: a changed body is a different
        // key/ETag and compresses to its own bytes, without
        // clobbering the previous body's entry.
        let mut changed = body.clone();
        changed[40] = b'X';
        let c = ConditionalJsonBody::from_dynamic_vec(changed.clone(), VARY_DASHBOARD);
        assert_ne!(c.etag_for(true), a.etag_for(true), "changed body, new ETag");
        let gz_c = c.gzip_bytes();
        assert!(!Arc::ptr_eq(&gz_a, &gz_c));
        assert_eq!(gunzip(&gz_c), changed, "changed body serves its own bytes");
        let a_again = ConditionalJsonBody::from_dynamic_vec(body, VARY_DASHBOARD);
        assert!(
            Arc::ptr_eq(&gz_a, &a_again.gzip_bytes()),
            "prior entry survives a different body"
        );
    }

    /// Middleware level: an unchanged dynamic body revalidates /
    /// re-serves from the cache, a changed body invalidates by
    /// content (old tag gets a full 200), and a non-allowlisted
    /// credential path never enters the cache.
    #[tokio::test]
    async fn middleware_cache_content_change_and_credential_path_excluded() {
        let current = Arc::new(Mutex::new(large_json()));
        let mut keys_body = b"{\"keys\":[{\"key\":\"round35-not-cached-".to_vec();
        keys_body.extend_from_slice(&vec![b'k'; 4096]);
        keys_body.extend_from_slice(b"\"}]}");
        let app = Router::new()
            .route(
                "/api/providers",
                get({
                    let current = Arc::clone(&current);
                    move || {
                        let body = current.lock().unwrap().clone();
                        async move {
                            let mut resp = Response::new(axum::body::Body::from(body));
                            resp.headers_mut().insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            resp
                        }
                    }
                }),
            )
            .route(
                "/api/keys",
                get({
                    let keys_body = keys_body.clone();
                    move || {
                        let keys_body = keys_body.clone();
                        async move {
                            let mut resp = Response::new(axum::body::Body::from(keys_body));
                            resp.headers_mut().insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            resp
                        }
                    }
                }),
            )
            .layer(axum::middleware::from_fn(conditional_json_middleware));
        let get_req = |uri: &str, pairs: &[(&str, &str)]| {
            let mut builder = axum::http::Request::builder().method("GET").uri(uri);
            for (name, value) in pairs {
                builder = builder.header(*name, *value);
            }
            builder.body(axum::body::Body::empty()).unwrap()
        };

        let resp = app
            .clone()
            .oneshot(get_req("/api/providers", &[("accept-encoding", "gzip")]))
            .await
            .unwrap();
        let gzip_etag = resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let gz = body_bytes(resp).await;

        // Repeat poll: identical validator and bytes.
        let resp = app
            .clone()
            .oneshot(get_req("/api/providers", &[("accept-encoding", "gzip")]))
            .await
            .unwrap();
        assert_eq!(
            resp.headers().get(header::ETAG).unwrap(),
            gzip_etag.as_str()
        );
        assert_eq!(body_bytes(resp).await, gz, "repeat poll identical gzip");

        // Body changes: the old tag no longer revalidates, and
        // the 200 carries the new body's bytes under a new tag.
        let mut changed = large_json();
        changed.extend_from_slice(b" ");
        *current.lock().unwrap() = changed.clone();
        let resp = app
            .clone()
            .oneshot(get_req(
                "/api/providers",
                &[("accept-encoding", "gzip"), ("if-none-match", &gzip_etag)],
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "stale tag after change");
        assert_ne!(
            resp.headers().get(header::ETAG).unwrap(),
            gzip_etag.as_str(),
            "new ETag after change"
        );
        assert_eq!(gunzip(&body_bytes(resp).await), changed);

        // Credential path: untouched, and its body hash never
        // enters the shared cache.
        let resp = app
            .clone()
            .oneshot(get_req("/api/keys", &[("accept-encoding", "gzip")]))
            .await
            .unwrap();
        assert!(resp.headers().get(header::ETAG).is_none());
        assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(body_bytes(resp).await, keys_body);
        let probe = ConditionalJsonBody::from_vec(keys_body.clone(), VARY_DASHBOARD);
        assert!(
            !dynamic_gzip_cache()
                .lock()
                .unwrap()
                .entries
                .contains_key(&(keys_body.len(), probe.digest)),
            "credential-path body not retained in gzip cache"
        );
    }

    /// Full-router integration: the real large endpoints gain
    /// ETag/gzip/304, and an unauthenticated revalidation is a
    /// guard 401 — never a 304 (middleware inside the guard).
    #[tokio::test]
    async fn router_large_endpoints_conditional_and_auth_first() {
        let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        store
            .update_settings(&serde_json::json!({"requireLogin": false, "requireApiKey": false}))
            .unwrap();
        // Seed usage rows with distinct models so /api/usage/stats
        // aggregates past the gzip threshold.
        for i in 0..60 {
            store
                .kv_set(
                    "usageDetails",
                    &format!("row-{i}"),
                    &serde_json::json!({
                        "timestamp": "2026-12-14T00:00:00Z",
                        "provider": "openai",
                        "model": format!("model-{i}"),
                        "endpoint": "/v1/chat/completions",
                        "promptTokens": 10,
                        "completionTokens": 5,
                        "cost": 0.01,
                    }),
                )
                .unwrap();
        }
        let app = crate::build_router_with_state(None, Some(store));

        let get = |app: Router, uri: &'static str, pairs: Vec<(String, String)>| async move {
            let mut builder = axum::http::Request::builder().method("GET").uri(uri);
            for (name, value) in &pairs {
                builder = builder.header(name.as_str(), value.as_str());
            }
            app.oneshot(builder.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap()
        };

        for uri in [
            "/api/models",
            "/api/catalog",
            "/v1beta/models",
            "/api/pricing",
            "/api/usage/stats",
            "/api/cli-tools/all-statuses",
        ] {
            let resp = get(app.clone(), uri, vec![]).await;
            assert_eq!(resp.status(), StatusCode::OK, "{uri}");
            assert!(
                resp.headers().get(header::CONTENT_ENCODING).is_none(),
                "{uri} identity without Accept-Encoding"
            );
            let etag = resp
                .headers()
                .get(header::ETAG)
                .unwrap_or_else(|| panic!("{uri} ETag"))
                .to_str()
                .unwrap()
                .to_string();
            assert_eq!(
                resp.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-cache",
                "{uri} cache-control"
            );
            let vary = resp
                .headers()
                .get(header::VARY)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            assert!(vary.contains("Accept-Encoding"), "{uri} Vary: {vary}");
            assert!(
                vary.contains("Authorization"),
                "{uri} Vary auth variance: {vary}"
            );
            let identity = body_bytes(resp).await;
            assert!(
                identity.len() >= GZIP_MIN_BYTES,
                "{uri} body {} above threshold",
                identity.len()
            );
            // Identity bytes are still valid JSON, unchanged shape.
            serde_json::from_slice::<serde_json::Value>(&identity)
                .unwrap_or_else(|e| panic!("{uri} identity JSON: {e}"));

            let resp = get(
                app.clone(),
                uri,
                vec![("accept-encoding".into(), "gzip".into())],
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "{uri} gzip");
            assert_eq!(
                resp.headers().get(header::CONTENT_ENCODING).unwrap(),
                "gzip",
                "{uri} gzip encoding"
            );
            let gz = body_bytes(resp).await;
            assert!(
                gz.len() < identity.len(),
                "{uri} gzip {} < identity {}",
                gz.len(),
                identity.len()
            );
            assert_eq!(gunzip(&gz), identity, "{uri} gzip round-trip");

            let resp = get(
                app.clone(),
                uri,
                vec![("if-none-match".into(), etag.clone())],
            )
            .await;
            assert_eq!(resp.status(), StatusCode::NOT_MODIFIED, "{uri} 304");
            assert!(body_bytes(resp).await.is_empty(), "{uri} 304 empty");
        }

        // Small dynamic bodies stay untouched.
        let resp = get(
            app.clone(),
            "/api/providers",
            vec![("accept-encoding".into(), "gzip".into())],
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers().get(header::ETAG).is_none(),
            "empty providers list below threshold untouched"
        );

        // Auth first: default requireLogin, no cookie, wildcard
        // revalidation must be the guard's 401, not a 304 — even
        // though the open requests above have primed the shared
        // gzip cache with these bodies' hashes. The cache is only
        // consulted on a body the guard already let through.
        let locked_store =
            Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let locked = crate::build_router_with_state(None, Some(locked_store));
        for uri in ["/api/models", "/api/usage/stats", "/api/providers"] {
            let resp = get(
                locked.clone(),
                uri,
                vec![("if-none-match".into(), "*".into())],
            )
            .await;
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{uri} unauthenticated revalidation is 401, not 304"
            );
            // Same for the gzip variant a cache hit would serve.
            let resp = get(
                locked.clone(),
                uri,
                vec![
                    ("accept-encoding".into(), "gzip".into()),
                    ("if-none-match".into(), "*".into()),
                ],
            )
            .await;
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{uri} unauthenticated gzip revalidation is 401, not 304"
            );
        }
    }
}
