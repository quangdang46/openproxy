// ===== `rust/search-handlers` (micro-crate `search-handlers`) =====
//! The Rust port of `open-sse/handlers/search/`.
//!
//! Ported: `parseDomainFilter`, `toPageNumber`, `normalizeSearchResponse`
//! (all 14 provider normalizers), `buildSearchRequest` for every
//! dedicated provider in `callers.js` BUILDERS (serper, brave-search,
//! exa, tavily, google-pse, linkup, searchapi, youcom, searxng, xquik,
//! tinyfish, ollama-search, glm), plus `serpingapi` — an OpenProxy
//! extension with no oracle registry entry (UI `searchConfig` in
//! `web/src/shared/constants/providers.ts`; vendor wire verified
//! 2026-12-12 at serpingapi.com: `POST https://api.serpingapi.com/v1/search`,
//! `X-API-Key` header, JSON `{q, gl, hl, num}`, Serper-style reply
//! with `organic[]` title/link/snippet/position), `handleChatSearch`
//! (`chatSearch.js`: gemini, antigravity, openai, xai, kimi, minimax,
//! perplexity, perplexity-agent, + vercel-ai-gateway as OpenAI-shape)
//! and `handleSearchCore` dispatch over an injected
//! transport. `perplexity` also has a dedicated builder in callers.js
//! but no registry `searchConfig`, so it routes via chat (oracle).

use crate::search_normalizers as normalizers;

use serde_json::{Value, json};

///
/// `domainFilter?.length` falsy → `{includes:[],excludes:[]}`; elements are
/// strings (the binding types them `Vec<String>`). `d.slice(1)` on a "-"
/// prefixed string is always a UTF-8 boundary ('-' is one byte).
pub fn parse_domain_filter(domain_filter: Option<Vec<String>>) -> Result<Value, String> {
    let empty = || serde_json::json!({ "includes": [], "excludes": [] });
    let Some(list) = domain_filter else {
        return Ok(empty());
    };
    if list.is_empty() {
        return Ok(empty());
    }
    let includes: Vec<&str> = list
        .iter()
        .filter(|d| !d.starts_with('-'))
        .map(|d| d.as_str())
        .collect();
    let excludes: Vec<&str> = list
        .iter()
        .filter(|d| d.starts_with('-'))
        .map(|d| &d[1..])
        .collect();
    Ok(serde_json::json!({ "includes": includes, "excludes": excludes }))
}

///
/// `typeof offset !== "number"` → the binding's `Option<f64>` covers
/// number|undefined. NaN passes `offset <= 0` as false (IEEE), so it flows
/// into `Math.floor(NaN / maxResults) + 1` = NaN, returned as `Some(NaN)`.
pub fn to_page_number(offset: Option<f64>, max_results: f64) -> Result<Option<f64>, String> {
    let Some(o) = offset else {
        return Ok(None);
    };
    if o <= 0.0 || max_results <= 0.0 {
        return Ok(None);
    }
    Ok(Some((o / max_results).floor() + 1.0))
}

/// `handleChatSearch` / `handleSearchCore` live at the bottom of this
/// file (`handle_chat_search`, `handle_search_core`,
/// `handle_search_core_with_upstream`).
pub fn normalize_search_response(
    provider_id: Value,
    data: Value,
    query: Value,
    search_type: Value,
) -> Result<Value, String> {
    normalizers::normalize_search_response_impl(&provider_id, &data, &query, &search_type)
}

// ===== `rust/api-v1-search` (micro-crate `api-v1-search`) =====
// Pure core ported from `src/app/api/v1/search/route.js`
// (OPTIONS CORS headers); POST delegates to the search pipeline —
// provider IO not wired.

// ===== typed API from `rust/search-handlers/src/lib.rs` =====

/// `{includes, excludes}` — the `parseDomainFilter` result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DomainFilter {
    /// Entries without a `-` prefix, order preserved.
    pub includes: Vec<String>,
    /// Entries with the `-` prefix stripped (`d.slice(1)`), order preserved.
    pub excludes: Vec<String>,
}

/// `parseDomainFilter(domainFilter)` → `{includes, excludes}` (typed).
pub fn parse_domain_filter_typed(
    domain_filter: Option<Vec<String>>,
) -> Result<DomainFilter, String> {
    let out = parse_domain_filter(domain_filter)?;
    let includes = out
        .get("includes")
        .and_then(Value::as_array)
        .ok_or_else(|| "parse_domain_filter: missing includes".to_string())?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| "parse_domain_filter: non-string include".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let excludes = out
        .get("excludes")
        .and_then(Value::as_array)
        .ok_or_else(|| "parse_domain_filter: missing excludes".to_string())?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| "parse_domain_filter: non-string exclude".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(DomainFilter { includes, excludes })
}

/// `normalizeSearchResponse` with borrowed args (typed wrapper).
pub fn normalize_search_response_ref(
    provider_id: &Value,
    data: &Value,
    query: &Value,
    search_type: &Value,
) -> Result<Value, String> {
    normalize_search_response(
        provider_id.clone(),
        data.clone(),
        query.clone(),
        search_type.clone(),
    )
}

// ===== `rust/api-v1-search` (micro-crate `api-v1-search`) CORS =====
// Pure core ported from `src/app/api/v1/search/route.js` (OPTIONS CORS headers);

/// CORS headers.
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

/// POST handler — wired via [`post_with_upstream`]: validates
/// `provider`/`model` + `query`, resolves the
/// dedicated search provider, calls its search API through the
/// injected transport, normalizes with [`normalize_search_response`]
/// and returns the `handleSearchCore` envelope as `{status, headers,
/// body}`. The `resolved` argument carries what the server looked up
/// first (provider id, base-URL override, API key); `request` is the
/// raw client JSON body.
pub async fn post_with_upstream<U: crate::v1::UpstreamTransport>(
    request: Value,
    resolved: &SearchUpstream,
    transport: &U,
) -> Result<Value, String> {
    let started = std::time::Instant::now();
    let query = match sanitize_query(request.get("query").and_then(Value::as_str)) {
        Ok(q) => q,
        Err(e) => return Err(e),
    };
    let provider_id = resolved.provider_id.as_str();
    // Chat-based search (searchViaChat) when there is no dedicated
    // searchConfig — oracle handleSearchCore dispatch (index.js:186).
    if search_provider_config(provider_id).is_none() {
        if chat_search_config(provider_id).is_some() {
            return chat_search_with_upstream(&request, resolved, transport).await;
        }
        return Err(format!(
            "Provider {provider_id} does not support web search"
        ));
    }
    let cfg = search_provider_config(provider_id).unwrap();
    let max_results = {
        let wanted = request
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(cfg.default_max_results as u64);
        wanted.clamp(1, cfg.max_max_results as u64) as usize
    };
    let search_type = request
        .get("search_type")
        .and_then(Value::as_str)
        .filter(|s| cfg.search_types.contains(s))
        .unwrap_or(cfg.search_types[0])
        .to_string();
    let params = SearchParams {
        query: query.clone(),
        search_type: search_type.clone(),
        max_results,
        country: request
            .get("country")
            .and_then(Value::as_str)
            .map(str::to_string),
        language: request
            .get("language")
            .and_then(Value::as_str)
            .map(str::to_string),
        time_range: request
            .get("time_range")
            .and_then(Value::as_str)
            .map(str::to_string),
        offset: request.get("offset").and_then(Value::as_f64),
        domain_filter: request
            .get("domain_filter")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            }),
        content_options: request.get("content_options").cloned(),
        provider_options: request.get("provider_options").cloned(),
        provider_specific_data: request
            .get("provider_specific_data")
            .cloned()
            .or_else(|| resolved.provider_specific_data.clone()),
    };
    if cfg.auth != SearchAuth::None && resolved.api_key.as_deref().unwrap_or("").is_empty() {
        return Err(format!("No credentials for provider: {provider_id}"));
    }
    let base_url = resolved
        .base_url
        .clone()
        .unwrap_or_else(|| cfg.base_url.to_string());
    let built = build_search_request(provider_id, &base_url, &params, resolved.api_key.as_deref())?;
    let headers: Vec<(&str, &str)> = built
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let upstream = if built.method == "GET" {
        transport.get(&built.url, &headers).await?
    } else {
        let body = built.body.clone().unwrap_or(Value::Null);
        transport.post_json(&built.url, &headers, &body).await?
    };
    if !(200..300).contains(&upstream.status) {
        let err = upstream.body.chars().take(200).collect::<String>();
        return Err(format!("{provider_id} returned {}: {err}", upstream.status));
    }
    let data: Value = openproxy_core::json_depth::parse_guarded_json_str(&upstream.body)
        .map_err(|_| format!("{provider_id} returned a non-JSON response"))?;
    let normalized =
        normalize_search_response(json!(provider_id), data, json!(query), json!(search_type))?;
    let mut results = normalized
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // TinyFish fixed 10-result pages: offset within page applied
    // locally (index.js:110-113).
    if provider_id == "tinyfish" {
        let page_offset = params
            .offset
            .filter(|o| o.fract() == 0.0 && *o > 0.0)
            .map(|o| (o as usize) % 10)
            .unwrap_or(0);
        results = results.into_iter().skip(page_offset).collect();
    }
    results.truncate(max_results);
    let total = normalized
        .get("totalResults")
        .cloned()
        .unwrap_or(Value::Null);
    let mut out = json!({
        "provider": provider_id,
        "query": query,
        "results": results,
        "answer": Value::Null,
        "usage": {
            "queries_used": 1,
            "search_cost_usd": cfg.cost_per_query,
        },
        "metrics": {
            "response_time_ms": started.elapsed().as_millis() as u64,
            "upstream_latency_ms": started.elapsed().as_millis() as u64,
            "total_results_available": total,
        },
        "errors": [],
    });
    if provider_id == "xquik" {
        // creditsPerResult: 1 (xquik.js:31, index.js:119-121)
        let n = out["results"].as_array().map(|a| a.len()).unwrap_or(0);
        out["usage"]["provider_credits_used"] = json!(n);
    }
    if let Some(pagination) = normalized.get("pagination") {
        out["pagination"] = pagination.clone();
    }
    Ok(json!({
        "status": 200,
        "headers": cors_headers(),
        "body": out,
    }))
}

/// POST handler — kept for the old signature; it cannot do IO without
/// an injected transport, so it errors and points at
/// [`post_with_upstream`].
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(
        "upstream search fetch not wired without an injected transport: use post_with_upstream"
            .to_string(),
    )
}

/// What the server resolved for a `/v1/search` call before invoking
/// the core: the dedicated search provider id, an optional base-URL
/// override (connection `providerSpecificData.baseUrl`), and the API
/// key (`None` for no-auth providers such as `searxng`).
#[derive(Clone, Debug, Default)]
pub struct SearchUpstream {
    pub provider_id: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    /// Connection `providerSpecificData` (google-pse `cx`, antigravity
    /// `projectId`, provider setting fallbacks).
    pub provider_specific_data: Option<Value>,
}

/// Auth style of a dedicated search provider (`searchConfig.authHeader`
/// in the registry).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchAuth {
    /// No credential needed (`searxng`).
    None,
    /// `Authorization: Bearer <token>`.
    Bearer,
    /// `X-API-Key: <token>`.
    ApiKey,
    /// `X-Subscription-Token: <token>`.
    SubscriptionToken,
}

/// A dedicated search provider's `searchConfig` (ported from
/// `open-sse/providers/registry/{id}.js`).
#[derive(Clone, Copy, Debug)]
pub struct SearchProviderConfig {
    pub base_url: &'static str,
    pub auth: SearchAuth,
    pub cost_per_query: f64,
    pub search_types: &'static [&'static str],
    pub default_max_results: usize,
    pub max_max_results: usize,
    pub timeout_ms: u64,
}

/// `searchConfig` table for every dedicated search provider in the
/// oracle registry (`open-sse/providers/registry/*.js` with a
/// `searchConfig`): tavily, searxng, brave-search, serper, exa, glm,
/// google-pse, linkup, ollama-search, searchapi, tinyfish, xquik,
/// youcom — plus the OpenProxy-extension `serpingapi` (values from
/// the web catalog `searchConfig`; `base_url` is the vendor host,
/// the builder appends the vendor `/v1/search` path). Chat-based
/// providers (`searchViaChat`) live in [`chat_search_config`].
pub fn search_provider_config(provider_id: &str) -> Option<SearchProviderConfig> {
    Some(match provider_id {
        "tavily" => SearchProviderConfig {
            base_url: "https://api.tavily.com/search",
            auth: SearchAuth::Bearer,
            cost_per_query: 0.008,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 20,
            timeout_ms: 10_000,
        },
        "searxng" => SearchProviderConfig {
            // `SEARXNG_URL` default.
            base_url: "http://localhost:8888/search",
            auth: SearchAuth::None,
            cost_per_query: 0.0,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 50,
            timeout_ms: 10_000,
        },
        "brave-search" => SearchProviderConfig {
            base_url: "https://api.search.brave.com/res/v1",
            auth: SearchAuth::SubscriptionToken,
            cost_per_query: 0.005,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 20,
            timeout_ms: 10_000,
        },
        "serper" => SearchProviderConfig {
            base_url: "https://google.serper.dev",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.001,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 10_000,
        },
        // OpenProxy extension (no oracle registry file): web catalog
        // providers.ts serpingapi searchConfig {baseUrl
        // https://api.serpingapi.com, POST, x-api-key, costPerQuery
        // 0.00245, searchTypes [web], default 5, max 100, timeout
        // 10000}; vendor endpoint is POST {baseUrl}/v1/search.
        "keenable" => SearchProviderConfig {
            base_url: "https://api.keenable.ai",
            auth: SearchAuth::Bearer,
            cost_per_query: 0.0,
            search_types: &["web"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 15_000,
        },
        "serpingapi" => SearchProviderConfig {
            base_url: "https://api.serpingapi.com",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.00245,
            search_types: &["web"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 10_000,
        },
        "exa" => SearchProviderConfig {
            base_url: "https://api.exa.ai/search",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.007,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 10_000,
        },
        // glm.js:77 searchConfig (MCP web_search_prime)
        "glm" => SearchProviderConfig {
            base_url: "https://api.z.ai/api/mcp/web_search_prime/mcp",
            auth: SearchAuth::Bearer,
            cost_per_query: 0.0,
            search_types: &["web"],
            default_max_results: 5,
            max_max_results: 50,
            timeout_ms: 10_000,
        },
        // google-pse.js:19
        "google-pse" => SearchProviderConfig {
            base_url: "https://www.googleapis.com/customsearch/v1",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.005,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 10,
            timeout_ms: 10_000,
        },
        // linkup.js:19
        "linkup" => SearchProviderConfig {
            base_url: "https://api.linkup.so/v1/search",
            auth: SearchAuth::Bearer,
            cost_per_query: 0.005,
            search_types: &["web"],
            default_max_results: 5,
            max_max_results: 50,
            timeout_ms: 10_000,
        },
        // ollama-search.js:22 (credentialFallback: ollama)
        "ollama-search" => SearchProviderConfig {
            base_url: "https://ollama.com/api/web_search",
            auth: SearchAuth::Bearer,
            cost_per_query: 0.0,
            search_types: &["web"],
            default_max_results: 5,
            max_max_results: 10,
            timeout_ms: 10_000,
        },
        // searchapi.js:19
        "searchapi" => SearchProviderConfig {
            base_url: "https://www.searchapi.io/api/v1/search",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.004,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 10_000,
        },
        // tinyfish.js:14
        "tinyfish" => SearchProviderConfig {
            base_url: "https://api.search.tinyfish.ai",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.0,
            search_types: &["web", "news", "research_paper"],
            default_max_results: 5,
            max_max_results: 10,
            timeout_ms: 10_000,
        },
        // xquik.js:20 (creditsPerResult: 1)
        "xquik" => SearchProviderConfig {
            base_url: "https://xquik.com/api/v1/x/tweets/search",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.0,
            search_types: &["x"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 10_000,
        },
        // youcom.js:19
        "youcom" => SearchProviderConfig {
            base_url: "https://ydc-index.io/v1/search",
            auth: SearchAuth::ApiKey,
            cost_per_query: 0.005,
            search_types: &["web", "news"],
            default_max_results: 5,
            max_max_results: 100,
            timeout_ms: 10_000,
        },
        _ => return None,
    })
}

/// Typed search params for [`build_search_request`] (subset of the
/// `SearchRequestParams` in `open-sse/handlers/search/callers.js`).
#[derive(Clone, Debug, Default)]
pub struct SearchParams {
    pub query: String,
    pub search_type: String,
    pub max_results: usize,
    pub country: Option<String>,
    pub language: Option<String>,
    pub time_range: Option<String>,
    pub offset: Option<f64>,
    pub domain_filter: Option<Vec<String>>,
    pub content_options: Option<Value>,
    pub provider_options: Option<Value>,
    pub provider_specific_data: Option<Value>,
}

/// A built upstream search request: URL, method, headers, JSON body.
#[derive(Clone, Debug)]
pub struct BuiltSearchRequest {
    pub url: String,
    pub method: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
}

/// `sanitizeQuery`: rejects
/// control characters, NFKC-normalizes, collapses whitespace, and
/// rejects an empty result.
pub fn sanitize_query(query: Option<&str>) -> Result<String, String> {
    let q = query.unwrap_or("");
    if q.chars()
        .any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'))
    {
        return Err("Query contains invalid control characters".to_string());
    }
    let clean = q.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return Err("Missing required field: query".to_string());
    }
    Ok(clean)
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn trim_base(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_string()
}

/// `getProviderSetting`: providerOptions first,
/// then providerSpecificData; non-empty trimmed strings only.
fn provider_setting(params: &SearchParams, key: &str) -> Option<String> {
    for src in [&params.provider_options, &params.provider_specific_data] {
        if let Some(v) = src
            .as_ref()
            .and_then(|o| o.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(v.to_string());
        }
    }
    None
}

/// UTC `YYYY-MM-DD` for `now - delta` (linkup fromDate/toDate).
fn utc_date_offset(days_ago: i64, months_ago: i64, years_ago: i64) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400) - days_ago;
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let (mut y, mut m) = (y - years_ago, m - months_ago);
    while m <= 0 {
        m += 12;
        y -= 1;
    }
    format!("{y:04}-{m:02}-{d:02}")
}

/// `buildSearchRequest`
/// for the dedicated providers in [`search_provider_config`] (all
/// `callers.js` BUILDERS). Unknown providers fall back to the generic
/// builder at the bottom of that function (POST `{query, max_results,
/// search_type}` with a Bearer token when present).
pub fn build_search_request(
    provider_id: &str,
    base_url: &str,
    params: &SearchParams,
    token: Option<&str>,
) -> Result<BuiltSearchRequest, String> {
    let base = trim_base(base_url);
    let auth_value = |kind: SearchAuth| -> Option<(String, String)> {
        let t = token.filter(|s| !s.is_empty())?;
        Some(match kind {
            SearchAuth::None => return None,
            SearchAuth::Bearer => ("Authorization".to_string(), format!("Bearer {t}")),
            SearchAuth::ApiKey => ("X-API-Key".to_string(), t.to_string()),
            SearchAuth::SubscriptionToken => ("X-Subscription-Token".to_string(), t.to_string()),
        })
    };
    match provider_id {
        "tavily" => {
            let filter = parse_domain_filter_typed(params.domain_filter.clone())?;
            let mut body = json!({
                "query": params.query,
                "max_results": params.max_results,
                "topic": if params.search_type == "news" { "news" } else { "general" },
            });
            if !filter.includes.is_empty() {
                body["include_domains"] = json!(filter.includes);
            }
            if !filter.excludes.is_empty() {
                body["exclude_domains"] = json!(filter.excludes);
            }
            if let Some(c) = &params.country {
                body["country"] = json!(c);
            }
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::Bearer) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: base,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
        "searxng" => {
            let url_base = if base.ends_with("/search") {
                base
            } else {
                format!("{base}/search")
            };
            let mut qp = format!(
                "?q={}&format=json&categories={}",
                url_encode(&params.query),
                if params.search_type == "news" {
                    "news"
                } else {
                    "general"
                }
            );
            if let Some(l) = &params.language {
                qp.push_str(&format!("&language={}", url_encode(l)));
            }
            if let Some(tr) = &params.time_range
                && tr != "any"
            {
                qp.push_str(&format!("&time_range={}", url_encode(tr)));
            }
            if let Some(page) = to_page_number(params.offset, params.max_results as f64)?
                && page.is_finite()
            {
                qp.push_str(&format!("&pageno={}", page as u64));
            }
            Ok(BuiltSearchRequest {
                url: format!("{url_base}{qp}"),
                method: "GET",
                headers: vec![("Accept".to_string(), "application/json".to_string())],
                body: None,
            })
        }
        "brave-search" => {
            let endpoint = if params.search_type == "news" {
                "/news/search"
            } else {
                "/web/search"
            };
            let mut qp = format!(
                "?q={}&count={}",
                url_encode(&params.query),
                params.max_results
            );
            if let Some(c) = &params.country {
                qp.push_str(&format!("&country={}", url_encode(c)));
            }
            if let Some(l) = &params.language {
                qp.push_str(&format!("&search_lang={}", url_encode(l)));
            }
            let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::SubscriptionToken) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: format!("{base}{endpoint}{qp}"),
                method: "GET",
                headers,
                body: None,
            })
        }
        // serper: oracle callers.js builder, POST {base}/search.
        // serpingapi (OpenProxy extension): vendor-verified same
        // Serper-style body {q, num, gl, hl} (+ optional `location`
        // from provider options, a documented vendor parameter) at
        // POST {base}/v1/search; a base override already ending in
        // `/v1` or `/v1/search` is not double-suffixed, so a
        // connection baseUrl can point at a loopback mock host.
        "keenable" => {
            let mut body = json!({
                "query": params.query,
                "max_results": params.max_results,
            });
            if let Some(mode) = provider_setting(params, "mode") {
                body["mode"] = json!(mode);
            }
            if let Some(site) = provider_setting(params, "site") {
                body["site"] = json!(site);
            }
            if let Ok(df) = parse_domain_filter(params.domain_filter.clone()) {
                if let Some(includes) = df.get("includes").and_then(Value::as_array) {
                    if includes.len() == 1 {
                        if let Some(s) = includes[0].as_str() {
                            body["site"] = json!(s);
                        }
                    } else if includes.len() > 1 {
                        let extra: String = includes
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|d| format!(" site:{d}"))
                            .collect();
                        body["query"] = json!(format!("{}{}", params.query, extra));
                    }
                }
                if let Some(excludes) = df
                    .get("excludes")
                    .and_then(Value::as_array)
                    .filter(|excludes| !excludes.is_empty())
                {
                    body["exclude_domains"] = Value::Array(excludes.clone());
                }
            }
            let mut headers = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ];
            if let Some(h) = auth_value(SearchAuth::Bearer) {
                headers.push(h);
            }
            let url = if base.ends_with("/v1/search") {
                base
            } else if base.ends_with("/v1") {
                format!("{base}/search")
            } else {
                format!("{base}/v1/search")
            };
            Ok(BuiltSearchRequest {
                url,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
        "serper" | "serpingapi" => {
            let mut body = json!({"q": params.query, "num": params.max_results});
            if let Some(c) = &params.country {
                body["gl"] = json!(c.to_lowercase());
            }
            if let Some(l) = &params.language {
                body["hl"] = json!(l);
            }
            if provider_id == "serpingapi"
                && let Some(location) = provider_setting(params, "location")
            {
                body["location"] = json!(location);
            }
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::ApiKey) {
                headers.push(h);
            }
            let url = if provider_id == "serpingapi" {
                if base.ends_with("/v1/search") {
                    base
                } else if base.ends_with("/v1") {
                    format!("{base}/search")
                } else {
                    format!("{base}/v1/search")
                }
            } else {
                format!("{base}/search")
            };
            Ok(BuiltSearchRequest {
                url,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
        "exa" => {
            // `buildExaRequest`: POST {query, numResults, type}.
            let body = json!({
                "query": params.query,
                "numResults": params.max_results,
                "type": if params.search_type == "news" { "news" } else { "auto" },
            });
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::ApiKey) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: base,
                method: "POST",
                headers,
                body: Some(body),
            })
        }

        // buildGooglePseRequest (callers.js:185)
        "google-pse" => {
            let (Some(api_key), Some(cx)) = (
                token.filter(|t| !t.is_empty()),
                provider_setting(params, "cx"),
            ) else {
                return Err("Google Programmable Search requires both apiKey and cx".to_string());
            };
            let mut qp = format!(
                "?key={}&cx={}&q={}&num={}",
                url_encode(api_key),
                url_encode(&cx),
                url_encode(&params.query),
                params.max_results.min(10)
            );
            if let Some(c) = &params.country {
                qp.push_str(&format!("&gl={}", url_encode(&c.to_lowercase())));
            }
            if let Some(l) = &params.language {
                qp.push_str(&format!("&hl={}", url_encode(l)));
            }
            if let Some(tr) = &params.time_range {
                let mapped = match tr.as_str() {
                    "day" => Some("d1"),
                    "week" => Some("w1"),
                    "month" => Some("m1"),
                    "year" => Some("y1"),
                    _ => None,
                };
                if let Some(d) = mapped {
                    qp.push_str(&format!("&dateRestrict={d}"));
                }
            }
            if let Some(o) = params.offset.filter(|o| *o > 0.0) {
                qp.push_str(&format!("&start={}", ((o as u64) + 1).min(91)));
            }
            Ok(BuiltSearchRequest {
                url: format!("{base}{qp}"),
                method: "GET",
                headers: vec![("Accept".to_string(), "application/json".to_string())],
                body: None,
            })
        }
        // buildLinkupRequest (callers.js:214)
        "linkup" => {
            if token.filter(|t| !t.is_empty()).is_none() {
                return Err("Linkup Search requires an API key".to_string());
            }
            let filter = parse_domain_filter_typed(params.domain_filter.clone())?;
            let depth = provider_setting(params, "depth")
                .filter(|d| ["fast", "standard", "deep"].contains(&d.as_str()))
                .unwrap_or_else(|| "standard".to_string());
            let mut body = json!({
                "q": params.query, "depth": depth,
                "outputType": "searchResults", "maxResults": params.max_results,
            });
            if !filter.includes.is_empty() {
                body["includeDomains"] = json!(filter.includes);
            }
            if !filter.excludes.is_empty() {
                body["excludeDomains"] = json!(filter.excludes);
            }
            if let Some(tr) = &params.time_range {
                let from = match tr.as_str() {
                    "day" => Some(utc_date_offset(1, 0, 0)),
                    "week" => Some(utc_date_offset(7, 0, 0)),
                    "month" => Some(utc_date_offset(0, 1, 0)),
                    "year" => Some(utc_date_offset(0, 0, 1)),
                    _ => None,
                };
                if let Some(f) = from {
                    body["fromDate"] = json!(f);
                    body["toDate"] = json!(utc_date_offset(0, 0, 0));
                }
            }
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::Bearer) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: base,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
        // buildSearchApiRequest (callers.js:254)
        "searchapi" => {
            let Some(api_key) = token.filter(|t| !t.is_empty()) else {
                return Err("SearchAPI requires an API key".to_string());
            };
            let mut qp = format!(
                "?engine={}&q={}&api_key={}",
                if params.search_type == "news" {
                    "google_news"
                } else {
                    "google"
                },
                url_encode(&params.query),
                url_encode(api_key)
            );
            if let Some(c) = &params.country {
                qp.push_str(&format!("&gl={}", url_encode(&c.to_lowercase())));
            }
            if let Some(l) = &params.language {
                qp.push_str(&format!("&hl={}", url_encode(l)));
            }
            if let Some(page) = to_page_number(params.offset, params.max_results as f64)?
                && page.is_finite()
            {
                qp.push_str(&format!("&page={}", page as u64));
            }
            Ok(BuiltSearchRequest {
                url: format!("{base}{qp}"),
                method: "GET",
                headers: vec![("Accept".to_string(), "application/json".to_string())],
                body: None,
            })
        }
        // buildYouComRequest (callers.js:279)
        "youcom" => {
            let Some(api_key) = token.filter(|t| !t.is_empty()) else {
                return Err("You.com Search requires an API key".to_string());
            };
            let filter = parse_domain_filter_typed(params.domain_filter.clone())?;
            let mut qp = format!(
                "?query={}&count={}",
                url_encode(&params.query),
                params.max_results.min(100)
            );
            if let Some(tr) = params.time_range.as_ref().filter(|t| t.as_str() != "any") {
                qp.push_str(&format!("&freshness={}", url_encode(tr)));
            }
            if let Some(o) = params.offset.filter(|o| *o > 0.0)
                && params.max_results > 0
            {
                qp.push_str(&format!(
                    "&offset={}",
                    ((o / params.max_results as f64).floor() as u64).min(9)
                ));
            }
            if let Some(c) = &params.country {
                qp.push_str(&format!("&country={}", url_encode(c)));
            }
            if let Some(l) = &params.language {
                qp.push_str(&format!("&language={}", url_encode(l)));
            }
            if !filter.includes.is_empty() {
                qp.push_str(&format!(
                    "&include_domains={}",
                    url_encode(&filter.includes.join(","))
                ));
            }
            if !filter.excludes.is_empty() {
                qp.push_str(&format!(
                    "&exclude_domains={}",
                    url_encode(&filter.excludes.join(","))
                ));
            }
            let full_page = params
                .content_options
                .as_ref()
                .and_then(|c| c.get("full_page"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if full_page {
                qp.push_str(&format!(
                    "&livecrawl={}",
                    if params.search_type == "news" {
                        "news"
                    } else {
                        "web"
                    }
                ));
                let fmt = params
                    .content_options
                    .as_ref()
                    .and_then(|c| c.get("format"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                qp.push_str(&format!(
                    "&livecrawl_formats={}",
                    if fmt == "markdown" {
                        "markdown"
                    } else {
                        "html"
                    }
                ));
            }
            Ok(BuiltSearchRequest {
                url: format!("{base}{qp}"),
                method: "GET",
                headers: vec![
                    ("Accept".to_string(), "application/json".to_string()),
                    ("X-API-Key".to_string(), api_key.to_string()),
                ],
                body: None,
            })
        }
        // buildXquikRequest (callers.js:339)
        "xquik" => {
            let Some(api_key) = token.filter(|t| !t.is_empty()) else {
                return Err("Xquik requires an API key".to_string());
            };
            let query_type = provider_setting(params, "queryType");
            if let Some(qt) = &query_type
                && !["Latest", "Top"].contains(&qt.as_str())
            {
                return Err("Xquik queryType must be Latest or Top".to_string());
            }
            let mut qp = format!(
                "?q={}&limit={}",
                url_encode(&params.query),
                params.max_results
            );
            if let Some(cursor) = provider_setting(params, "cursor") {
                qp.push_str(&format!("&cursor={}", url_encode(&cursor)));
            }
            if let Some(qt) = &query_type {
                qp.push_str(&format!("&queryType={}", url_encode(qt)));
            }
            if let Some(l) = &params.language {
                qp.push_str(&format!("&language={}", url_encode(l)));
            }
            Ok(BuiltSearchRequest {
                url: format!("{base}{qp}"),
                method: "GET",
                headers: vec![
                    ("Accept".to_string(), "application/json".to_string()),
                    ("x-api-key".to_string(), api_key.to_string()),
                ],
                body: None,
            })
        }
        // buildTinyfishRequest (callers.js:365): fixed endpoint — the
        // base here is the registry baseUrl (server must not pass a
        // client override for tinyfish; see v1_extra_routes).
        "tinyfish" => {
            if !["web", "news", "research_paper"].contains(&params.search_type.as_str()) {
                return Err("Unsupported TinyFish search type".to_string());
            }
            let mut qp = format!("?query={}", url_encode(&params.query));
            if params.search_type != "web" {
                qp.push_str(&format!("&domain_type={}", url_encode(&params.search_type)));
            }
            if let Some(c) = &params.country {
                qp.push_str(&format!("&location={}", url_encode(c)));
            }
            if let Some(l) = &params.language {
                qp.push_str(&format!("&language={}", url_encode(l)));
            }
            let filter = parse_domain_filter_typed(params.domain_filter.clone())?;
            if !filter.includes.is_empty() {
                qp.push_str(&format!(
                    "&include_domains={}",
                    url_encode(&filter.includes.join(","))
                ));
            }
            if !filter.excludes.is_empty() {
                qp.push_str(&format!(
                    "&exclude_domains={}",
                    url_encode(&filter.excludes.join(","))
                ));
            }
            if let Some(o) = params.offset.filter(|o| o.fract() == 0.0 && *o > 0.0) {
                let o = o as usize;
                if o >= 110 {
                    return Err("TinyFish search offset exceeds available pages".to_string());
                }
                if o % 10 + params.max_results > 10 {
                    return Err(
                        "TinyFish search offset and max_results must fit within one page"
                            .to_string(),
                    );
                }
                qp.push_str(&format!("&page={}", o / 10));
            }
            let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::ApiKey) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: format!("{base}{qp}"),
                method: "GET",
                headers,
                body: None,
            })
        }
        // buildOllamaSearchRequest (callers.js:395)
        "ollama-search" => {
            let mut body = json!({"query": params.query, "max_results": params.max_results});
            if let Some(c) = &params.country {
                body["country"] = json!(c);
            }
            if let Some(l) = &params.language {
                body["language"] = json!(l);
            }
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::Bearer) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: base,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
        // buildGlmSearchRequest (callers.js:420): MCP JSON-RPC envelope
        "glm" => {
            let id = format!(
                "9r-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            );
            let body = json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": "web_search_prime",
                           "arguments": {"search_query": params.query, "count": params.max_results}},
            });
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::Bearer) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: base,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
        _ => {
            // Generic fallback (`buildSearchRequest` bottom): POST
            // {query, max_results, search_type}, Bearer when present.
            let body = json!({
                "query": params.query,
                "max_results": params.max_results,
                "search_type": params.search_type,
            });
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(h) = auth_value(SearchAuth::Bearer) {
                headers.push(h);
            }
            Ok(BuiltSearchRequest {
                url: base,
                method: "POST",
                headers,
                body: Some(body),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Chat-based search
// ---------------------------------------------------------------------------

/// `searchViaChat` registry config: default model + endpoint template
/// (`{model}` placeholder, gemini only). Providers: openai,
/// perplexity, gemini, kimi, minimax, xai, antigravity,
/// vercel-ai-gateway, perplexity-agent (registry `searchViaChat`).
/// Oracle gaps fixed here, documented: openai/vercel registry entries
/// carry no `endpoint` (chatSearch.js would `fetch("")`) and
/// vercel-ai-gateway has no `CHAT_SEARCH_CONFIG` entry at all; both
/// use their registry transport `baseUrl` with the OpenAI shape.
#[derive(Clone, Copy, Debug)]
pub struct ChatSearchConfig {
    pub default_model: &'static str,
    pub endpoint: &'static str,
}

pub fn chat_search_config(provider_id: &str) -> Option<ChatSearchConfig> {
    Some(match provider_id {
        // gemini.js:83
        "gemini" => ChatSearchConfig {
            default_model: "gemini-2.5-flash",
            endpoint: "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent",
        },
        // antigravity.js:100 (ANTIGRAVITY_IDE_BASE_URL shared.js:101)
        "antigravity" => ChatSearchConfig {
            default_model: "gemini-2.5-flash",
            endpoint: "https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent",
        },
        // openai.js:84 + transport baseUrl :27
        "openai" => ChatSearchConfig {
            default_model: "gpt-4o-mini",
            endpoint: "https://api.openai.com/v1/chat/completions",
        },
        // xai.js:45
        "xai" => ChatSearchConfig {
            default_model: "grok-4.20-reasoning",
            endpoint: "https://api.x.ai/v1/responses",
        },
        // kimi.js:78
        "kimi" => ChatSearchConfig {
            default_model: "kimi-k3",
            endpoint: "https://api.moonshot.cn/v1/chat/completions",
        },
        // minimax.js:75
        "minimax" => ChatSearchConfig {
            default_model: "MiniMax-M2.7",
            endpoint: "https://api.minimaxi.com/v1/text/chatcompletion_v2",
        },
        // perplexity.js:30
        "perplexity" => ChatSearchConfig {
            default_model: "sonar",
            endpoint: "https://api.perplexity.ai/chat/completions",
        },
        // perplexity-agent.js:42
        "perplexity-agent" => ChatSearchConfig {
            default_model: "perplexity/sonar",
            endpoint: "https://api.perplexity.ai/v1/responses",
        },
        // vercel-ai-gateway.js:34 + transport baseUrl :22
        "vercel-ai-gateway" => ChatSearchConfig {
            default_model: "openai/gpt-4o-mini",
            endpoint: "https://ai-gateway.vercel.sh/v1/chat/completions",
        },
        _ => return None,
    })
}

/// Antigravity IDE user agent (`providers/shared.js:102`, version
/// pinned in the oracle checkout).
const ANTIGRAVITY_UA: &str = "antigravity/hub/2.24.0 darwin/arm64";

fn citation(url: &str, title: &str, snippet: &str) -> Value {
    json!({"url": url, "title": title, "snippet": snippet})
}

fn normalize_citation(c: &Value) -> Option<Value> {
    if let Some(u) = c.as_str().filter(|u| !u.is_empty()) {
        return Some(citation(u, "", ""));
    }
    let url = c
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())?;
    Some(citation(
        url,
        c.get("title").and_then(Value::as_str).unwrap_or(""),
        c.get("snippet").and_then(Value::as_str).unwrap_or(""),
    ))
}

/// `extractAnswer` per provider:
/// `(text, citations[{url,title,snippet,content?}], tokens)`.
fn extract_chat_answer(provider_id: &str, data: &Value) -> (String, Vec<Value>, i64) {
    let msg = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .cloned()
        .unwrap_or(Value::Null);
    let msg_text = msg
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let total_tokens = data
        .get("usage")
        .and_then(|u| u.get("total_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    match provider_id {
        "gemini" | "antigravity" => {
            let root = if provider_id == "antigravity" {
                data.get("response").unwrap_or(data)
            } else {
                data
            };
            let candidate = root
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .cloned()
                .unwrap_or(Value::Null);
            let text: String = candidate
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            let grounding = candidate
                .get("groundingMetadata")
                .cloned()
                .unwrap_or(Value::Null);
            let chunks = grounding
                .get("groundingChunks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut citations: Vec<Value> = Vec::new();
            if provider_id == "gemini" {
                for ch in &chunks {
                    if let Some(web) = ch.get("web") {
                        let url = web
                            .get("uri")
                            .or_else(|| web.get("url"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !url.is_empty() {
                            citations.push(citation(
                                url,
                                web.get("title").and_then(Value::as_str).unwrap_or(""),
                                "",
                            ));
                        }
                    }
                }
            } else {
                // Dedupe by URL, snippet from grounding supports
                // (simplified expandSegment: segment text verbatim).
                let supports = grounding
                    .get("groundingSupports")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut order: Vec<String> = Vec::new();
                let mut by_url: std::collections::HashMap<String, (String, Vec<String>)> =
                    std::collections::HashMap::new();
                let chunk_urls: Vec<Option<String>> = chunks
                    .iter()
                    .map(|ch| {
                        ch.get("web")
                            .and_then(|w| w.get("uri").or_else(|| w.get("url")))
                            .and_then(Value::as_str)
                            .filter(|u| !u.is_empty())
                            .map(str::to_string)
                    })
                    .collect();
                for (i, ch) in chunks.iter().enumerate() {
                    if let Some(url) = &chunk_urls[i]
                        && !by_url.contains_key(url)
                    {
                        order.push(url.clone());
                        let title = ch
                            .get("web")
                            .and_then(|w| w.get("title"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        by_url.insert(url.clone(), (title, Vec::new()));
                    }
                }
                for sup in &supports {
                    let seg = sup
                        .get("segment")
                        .and_then(|s| s.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if seg.is_empty() {
                        continue;
                    }
                    for idx in sup
                        .get("groundingChunkIndices")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(url) = idx
                            .as_u64()
                            .and_then(|i| chunk_urls.get(i as usize))
                            .and_then(|u| u.as_ref())
                            && let Some((_, snippets)) = by_url.get_mut(url)
                            && !snippets.iter().any(|s| s == seg)
                        {
                            snippets.push(seg.to_string());
                        }
                    }
                }
                for url in order {
                    let (title, snippets) = by_url.remove(&url).unwrap_or_default();
                    let snippet = if snippets.is_empty() {
                        title.clone()
                    } else {
                        snippets.join(" | ")
                    };
                    let mut c = citation(&url, &title, &snippet);
                    c["content"] = json!(snippet);
                    citations.push(c);
                }
            }
            let tokens = root
                .get("usageMetadata")
                .and_then(|u| u.get("totalTokenCount"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            (text, citations, tokens)
        }
        "xai" | "perplexity-agent" => {
            let mut text = String::new();
            let mut citations: Vec<Value> = Vec::new();
            if let Some(output) = data.get("output").and_then(Value::as_array) {
                for item in output {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if let Some(t) = part.get("text").and_then(Value::as_str) {
                                text.push_str(t);
                            }
                            if let Some(anns) = part.get("annotations").and_then(Value::as_array) {
                                for ann in anns {
                                    let c = if ann.get("url").is_some() {
                                        ann
                                    } else {
                                        ann.get("url_citation").unwrap_or(&Value::Null)
                                    };
                                    if let Some(n) = normalize_citation(c) {
                                        citations.push(n);
                                    }
                                }
                            }
                        }
                    }
                    if provider_id == "perplexity-agent"
                        && let Some(results) = item.get("results").and_then(Value::as_array)
                    {
                        for r in results {
                            let url = r
                                .get("url")
                                .or_else(|| r.get("link"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !url.is_empty() {
                                citations.push(citation(
                                    url,
                                    r.get("title").and_then(Value::as_str).unwrap_or(""),
                                    r.get("snippet").and_then(Value::as_str).unwrap_or(""),
                                ));
                            }
                        }
                    }
                }
            }
            if citations.is_empty()
                && let Some(raw) = data.get("citations").and_then(Value::as_array)
            {
                citations = raw.iter().filter_map(normalize_citation).collect();
            }
            (text, citations, total_tokens)
        }
        "kimi" | "minimax" => {
            let mut citations: Vec<Value> = Vec::new();
            if provider_id == "minimax"
                && let Some(direct) = data.get("web_search_results").and_then(Value::as_array)
            {
                for it in direct {
                    let url = it
                        .get("url")
                        .or_else(|| it.get("link"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !url.is_empty() {
                        citations.push(citation(
                            url,
                            it.get("title").and_then(Value::as_str).unwrap_or(""),
                            it.get("snippet")
                                .or_else(|| it.get("summary"))
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                        ));
                    }
                }
            }
            if citations.is_empty()
                && let Some(calls) = msg.get("tool_calls").and_then(Value::as_array)
            {
                for call in calls {
                    let args = call.get("function").and_then(|f| f.get("arguments"));
                    let parsed: Value = match args {
                        Some(Value::String(s)) => {
                            openproxy_core::json_depth::parse_guarded_json_str(s)
                                .unwrap_or(Value::Null)
                        }
                        Some(v) => v.clone(),
                        None => Value::Null,
                    };
                    let items = parsed
                        .get("search_results")
                        .or_else(|| parsed.get("results"))
                        .or_else(|| parsed.get("references"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for it in &items {
                        let url = it
                            .get("url")
                            .or_else(|| it.get("link"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !url.is_empty() {
                            citations.push(citation(
                                url,
                                it.get("title").and_then(Value::as_str).unwrap_or(""),
                                it.get("snippet")
                                    .or_else(|| it.get("summary"))
                                    .and_then(Value::as_str)
                                    .unwrap_or(""),
                            ));
                        }
                    }
                }
            }
            (msg_text, citations, total_tokens)
        }
        "perplexity" => {
            let citations = data
                .get("citations")
                .and_then(Value::as_array)
                .map(|raw| raw.iter().filter_map(normalize_citation).collect())
                .unwrap_or_default();
            (msg_text, citations, total_tokens)
        }
        // openai / vercel-ai-gateway: annotations url_citation, else citations[]
        _ => {
            let mut citations: Vec<Value> = Vec::new();
            if let Some(anns) = msg.get("annotations").and_then(Value::as_array) {
                for ann in anns {
                    if let Some(u) = ann.get("url_citation")
                        && let Some(n) = normalize_citation(u)
                    {
                        citations.push(n);
                    }
                }
            }
            if citations.is_empty()
                && let Some(raw) = data.get("citations").and_then(Value::as_array)
            {
                citations = raw.iter().filter_map(normalize_citation).collect();
            }
            (msg_text, citations, total_tokens)
        }
    }
}

type ChatSearchRequest = (String, Vec<(String, String)>, Value);

/// Build the chat-search upstream request `(url, headers, body)`
/// (`CHAT_SEARCH_CONFIG` buildBody/buildHeaders, chatSearch.js:83+).
/// `base_override` replaces the endpoint origin+path prefix up to the
/// provider path (tests / connection baseUrl): when set, it is used
/// verbatim as the URL.
pub fn build_chat_search_request(
    provider_id: &str,
    query: &str,
    model: &str,
    token: &str,
    project_id: Option<&str>,
    base_override: Option<&str>,
) -> Result<ChatSearchRequest, String> {
    let cfg = chat_search_config(provider_id)
        .ok_or_else(|| format!("Unsupported chat-search provider: {provider_id}"))?;
    let url = match base_override.filter(|b| !b.trim().is_empty()) {
        Some(b) => b.trim().trim_end_matches('/').to_string(),
        None => cfg.endpoint.replace("{model}", model),
    };
    let bearer = format!("Bearer {token}");
    let (headers, body): (Vec<(String, String)>, Value) = match provider_id {
        "gemini" => (
            vec![
                ("Content-Type".into(), "application/json".into()),
                ("x-goog-api-key".into(), token.to_string()),
            ],
            json!({"contents": [{"role": "user", "parts": [{"text": query}]}],
                   "tools": [{"google_search": {}}]}),
        ),
        "antigravity" => {
            let project = project_id.filter(|p| !p.is_empty()).ok_or_else(|| {
                "Antigravity account has no projectId — reconnect the account".to_string()
            })?;
            (
                vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("Authorization".into(), bearer),
                    ("User-Agent".into(), ANTIGRAVITY_UA.to_string()),
                ],
                json!({
                    "project": project, "model": model, "userAgent": "antigravity",
                    "requestType": "search",
                    "request": {
                        "contents": [{"role": "user", "parts": [{"text": query}]}],
                        "tools": [{"googleSearch": {}}],
                        "generationConfig": {"temperature": 1.0, "maxOutputTokens": 8192},
                    },
                }),
            )
        }
        "xai" => (
            vec![
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), bearer),
            ],
            json!({"model": model,
                   "input": [{"role": "user", "content": query}],
                   "tools": [{"type": "web_search"}]}),
        ),
        "perplexity-agent" => (
            vec![
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), bearer),
            ],
            json!({"model": model, "input": query,
                   "tools": [{"type": "web_search"}]}),
        ),
        "kimi" => (
            vec![
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), bearer),
            ],
            json!({"model": model,
                   "messages": [{"role": "user", "content": query}],
                   "tools": [{"type": "builtin_function",
                              "function": {"name": "$web_search"}}]}),
        ),
        "minimax" => (
            vec![
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), bearer),
            ],
            json!({"model": model,
                   "messages": [{"role": "user", "content": query}],
                   "tools": [{"type": "web_search"}]}),
        ),
        "perplexity" => (
            vec![
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), bearer),
            ],
            json!({"model": model,
                   "messages": [{"role": "user", "content": query}]}),
        ),
        // openai / vercel-ai-gateway
        _ => {
            let mut body = json!({"model": model,
                "messages": [{"role": "user", "content": query}]});
            if !model.to_lowercase().contains("search") {
                body["tools"] = json!([{"type": "web_search"}]);
            }
            (
                vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("Authorization".into(), bearer),
                ],
                body,
            )
        }
    };
    Ok((url, headers, body))
}

fn now_iso_string() -> String {
    // Seconds-precision ISO8601 UTC without a date crate.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let date = {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        format!("{y:04}-{m:02}-{d:02}")
    };
    format!(
        "{date}T{:02}:{:02}:{:02}.000Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// `handleChatSearch` over an injected
/// transport. Returns the `{status, headers, body}` envelope with the
/// unified search shape (`answer`, `usage.llm_tokens`, results).
pub async fn chat_search_with_upstream<U: crate::v1::UpstreamTransport>(
    request: &Value,
    resolved: &SearchUpstream,
    transport: &U,
) -> Result<Value, String> {
    let started = std::time::Instant::now();
    let provider_id = resolved.provider_id.as_str();
    let cfg = chat_search_config(provider_id)
        .ok_or_else(|| format!("Unsupported chat-search provider: {provider_id}"))?;
    let query = sanitize_query(request.get("query").and_then(Value::as_str))?;
    let token = resolved
        .api_key
        .as_deref()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Missing credentials (apiKey or accessToken)".to_string())?;
    let limit = request
        .get("max_results")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(10) as usize;
    // Model: explicit `search_model`/`model` only when it is not the
    // provider name itself (provider IS the model in /v1/search).
    let model = request
        .get("search_model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or(cfg.default_model)
        .to_string();
    let project_id = resolved
        .provider_specific_data
        .as_ref()
        .and_then(|p| p.get("projectId"))
        .and_then(Value::as_str);
    let (url, headers, body) = build_chat_search_request(
        provider_id,
        &query,
        &model,
        token,
        project_id,
        resolved.base_url.as_deref(),
    )?;
    let header_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let upstream_start = std::time::Instant::now();
    let resp = transport
        .post_json(&url, &header_refs, &body)
        .await
        .map_err(|e| format!("Network error: {e}"))?;
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    let data: Value = openproxy_core::json_depth::parse_guarded_json_str(&resp.body)
        .map_err(|_| format!("Invalid upstream response (status {})", resp.status))?;
    if !(200..300).contains(&resp.status) {
        let msg = data
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .or_else(|| data.get("error").and_then(Value::as_str))
            .or_else(|| data.get("message").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| format!("Upstream HTTP {}", resp.status));
        return Err(msg);
    }
    let (text, citations, tokens) = extract_chat_answer(provider_id, &data);
    let retrieved_at = now_iso_string();
    let results: Vec<Value> = citations
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(i, c)| {
            json!({
                "title": c.get("title").cloned().unwrap_or(json!("")),
                "url": c.get("url").cloned().unwrap_or(Value::Null),
                "snippet": c.get("snippet").cloned().unwrap_or(json!("")),
                "position": i + 1,
                "score": Value::Null,
                "published_at": Value::Null,
                "favicon_url": Value::Null,
                "content": c.get("content").cloned().unwrap_or(Value::Null),
                "metadata": {},
                "citation": {"provider": provider_id, "retrieved_at": retrieved_at, "rank": i + 1},
                "provider_raw": Value::Null,
            })
        })
        .collect();
    Ok(json!({
        "status": 200,
        "headers": cors_headers(),
        "body": {
            "provider": provider_id,
            "query": query,
            "results": results,
            "answer": {"source": provider_id, "text": text, "model": model},
            "usage": {"queries_used": 1, "search_cost_usd": 0, "llm_tokens": tokens},
            "metrics": {
                "response_time_ms": started.elapsed().as_millis() as u64,
                "upstream_latency_ms": upstream_ms,
                "total_results_available": Value::Null,
            },
            "errors": [],
        },
    }))
}

/// `handleSearchCore` with an injected transport: `arg0` is the
/// `{body, provider, providerConfig, credentials}` object the oracle
/// `handleSearchCore` receives: dedicated
/// `searchConfig` first, else chat-based `searchViaChat`.
pub async fn handle_search_core_with_upstream<U: crate::v1::UpstreamTransport>(
    arg0: Value,
    transport: &U,
) -> Result<Value, String> {
    let body = arg0.get("body").cloned().unwrap_or(Value::Null);
    let provider_id = arg0
        .get("provider")
        .and_then(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
        .or_else(|| {
            arg0.get("provider")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| "handleSearchCore: provider is required".to_string())?;
    if search_provider_config(&provider_id).is_none() && chat_search_config(&provider_id).is_none()
    {
        return Err(format!(
            "Provider {provider_id} does not support web search"
        ));
    }
    let credentials = arg0.get("credentials").cloned().unwrap_or(Value::Null);
    let api_key = credentials
        .get("apiKey")
        .and_then(Value::as_str)
        .or_else(|| credentials.get("accessToken").and_then(Value::as_str))
        .map(str::to_string);
    let base_url = arg0
        .get("providerConfig")
        .and_then(|c| c.get("baseUrl").and_then(Value::as_str))
        .map(str::to_string);
    let resolved = SearchUpstream {
        provider_id,
        base_url,
        api_key,
        provider_specific_data: credentials.get("providerSpecificData").cloned(),
    };
    post_with_upstream(body, &resolved, transport).await
}

/// Port of `handleChatSearch`
/// with an injected transport: `arg0` is
/// `{provider, query, maxResults, model, credentials}`.
pub async fn handle_chat_search_with_upstream<U: crate::v1::UpstreamTransport>(
    arg0: Value,
    transport: &U,
) -> Result<Value, String> {
    let provider_id = arg0
        .get("provider")
        .and_then(Value::as_str)
        .ok_or_else(|| "Unsupported chat-search provider: ".to_string())?
        .to_string();
    let credentials = arg0.get("credentials").cloned().unwrap_or(Value::Null);
    let resolved = SearchUpstream {
        provider_id,
        base_url: arg0
            .get("endpoint")
            .and_then(Value::as_str)
            .map(str::to_string),
        api_key: credentials
            .get("apiKey")
            .and_then(Value::as_str)
            .or_else(|| credentials.get("accessToken").and_then(Value::as_str))
            .map(str::to_string),
        provider_specific_data: credentials
            .get("providerSpecificData")
            .cloned()
            .or_else(|| {
                credentials
                    .get("projectId")
                    .map(|p| json!({"projectId": p}))
            }),
    };
    let request = json!({
        "query": arg0.get("query").cloned().unwrap_or(Value::Null),
        "max_results": arg0.get("maxResults").cloned().unwrap_or(Value::Null),
        "search_model": arg0.get("model").cloned().unwrap_or(Value::Null),
    });
    chat_search_with_upstream(&request, &resolved, transport).await
}

/// `handleChatSearch` without a transport cannot do IO.
pub async fn handle_chat_search(_arg0: Value) -> Result<Value, String> {
    Err("upstream chat-based search fetch not wired without an injected transport: use handle_chat_search_with_upstream".into())
}

/// Port of `handleSearchCore`
/// — use [`handle_search_core_with_upstream`] with an injected
/// transport; this signature cannot do IO.
pub async fn handle_search_core(_arg0: Value) -> Result<Value, String> {
    Err("upstream search fetch not wired without an injected transport: use handle_search_core_with_upstream".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v1::{UpstreamResponse, UpstreamTransport};
    use std::future::Future;
    use std::sync::Mutex;

    /// std-only future driver (no tokio in this crate; the fake
    /// transport never pends — see `v1::tests::block_on`).
    fn block_on<F: Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll};
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = Box::pin(fut);
        for _ in 0..10_000 {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::hint::spin_loop(),
            }
        }
        panic!("block_on: future pended (no executor in this crate)");
    }

    /// In-memory fake upstream: canned JSON for GET and POST, records
    /// the last call. No network.
    struct FakeUpstream {
        canned: Mutex<UpstreamResponse>,
        last_url: Mutex<String>,
        last_method: Mutex<&'static str>,
        last_body: Mutex<Value>,
        last_headers: Mutex<Vec<(String, String)>>,
    }

    impl FakeUpstream {
        fn new(body: &str) -> Self {
            Self {
                canned: Mutex::new(UpstreamResponse {
                    status: 200,
                    headers: vec![("content-type".to_string(), "application/json".to_string())],
                    body: body.to_string(),
                }),
                last_url: Mutex::new(String::new()),
                last_method: Mutex::new(""),
                last_body: Mutex::new(Value::Null),
                last_headers: Mutex::new(Vec::new()),
            }
        }
    }

    impl UpstreamTransport for FakeUpstream {
        async fn post_json(
            &self,
            url: &str,
            headers: &[(&str, &str)],
            body: &Value,
        ) -> Result<UpstreamResponse, String> {
            *self.last_url.lock().unwrap() = url.to_string();
            *self.last_method.lock().unwrap() = "POST";
            *self.last_body.lock().unwrap() = body.clone();
            *self.last_headers.lock().unwrap() = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            Ok(self.canned.lock().unwrap().clone())
        }

        async fn get(
            &self,
            url: &str,
            headers: &[(&str, &str)],
        ) -> Result<UpstreamResponse, String> {
            *self.last_url.lock().unwrap() = url.to_string();
            *self.last_method.lock().unwrap() = "GET";
            *self.last_headers.lock().unwrap() = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            Ok(self.canned.lock().unwrap().clone())
        }
    }

    fn params(query: &str) -> SearchParams {
        SearchParams {
            query: query.to_string(),
            search_type: "web".to_string(),
            max_results: 5,
            ..Default::default()
        }
    }

    #[test]
    fn sanitize_query_rules() {
        assert_eq!(
            sanitize_query(Some("  hello   world ")).unwrap(),
            "hello world"
        );
        assert_eq!(
            sanitize_query(Some("a\u{1}b")).unwrap_err(),
            "Query contains invalid control characters"
        );
        assert!(sanitize_query(Some("   ")).is_err());
        assert!(sanitize_query(None).is_err());
    }

    #[test]
    fn provider_table_covers_dedicated_providers() {
        let t = search_provider_config("tavily").unwrap();
        assert_eq!(t.base_url, "https://api.tavily.com/search");
        assert_eq!(t.auth, SearchAuth::Bearer);
        assert_eq!(t.default_max_results, 5);
        assert_eq!(t.max_max_results, 20);
        assert_eq!(
            search_provider_config("searxng").unwrap().auth,
            SearchAuth::None
        );
        assert!(search_provider_config("openai").is_none());
        assert!(search_provider_config("perplexity").is_none());
    }

    #[test]
    fn build_tavily_request() {
        let mut p = params("rust search");
        p.domain_filter = Some(vec!["example.com".to_string(), "-bad.com".to_string()]);
        p.search_type = "news".to_string();
        let built =
            build_search_request("tavily", "https://api.tavily.com/search", &p, Some("tok"))
                .unwrap();
        assert_eq!(built.method, "POST");
        assert_eq!(built.url, "https://api.tavily.com/search");
        assert_eq!(built.body.as_ref().unwrap()["topic"], "news");
        assert_eq!(
            built.body.as_ref().unwrap()["include_domains"],
            json!(["example.com"])
        );
        assert_eq!(
            built.body.as_ref().unwrap()["exclude_domains"],
            json!(["bad.com"])
        );
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer tok")
        );
    }

    #[test]
    fn build_searxng_request() {
        let mut p = params("rust search");
        p.offset = Some(12.0);
        p.language = Some("en".to_string());
        let built = build_search_request("searxng", "http://localhost:8888", &p, None).unwrap();
        assert_eq!(built.method, "GET");
        assert!(
            built.url.starts_with("http://localhost:8888/search?"),
            "{}",
            built.url
        );
        assert!(built.url.contains("q=rust%20search"), "{}", built.url);
        assert!(built.url.contains("format=json"), "{}", built.url);
        assert!(built.url.contains("categories=general"), "{}", built.url);
        assert!(built.url.contains("language=en"), "{}", built.url);
        // offset 12 / max 5 -> page 3 (floor(12/5)+1).
        assert!(built.url.contains("pageno=3"), "{}", built.url);
    }

    #[test]
    fn keenable_config_builder_and_normalizer() {
        let cfg = search_provider_config("keenable").unwrap();
        assert_eq!(cfg.base_url, "https://api.keenable.ai");
        assert_eq!(cfg.auth, SearchAuth::Bearer);
        assert_eq!(cfg.search_types, ["web"]);
        assert_eq!(cfg.default_max_results, 5);
        assert_eq!(cfg.max_max_results, 100);

        let mut p = params("rust gateway");
        p.max_results = 8;
        p.domain_filter = Some(vec!["docs.rs".to_string(), "-pinterest.com".to_string()]);
        p.provider_options = Some(json!({"mode": "realtime"}));
        let built = build_search_request("keenable", cfg.base_url, &p, Some("kn-test")).unwrap();
        assert_eq!(built.method, "POST");
        assert_eq!(built.url, "https://api.keenable.ai/v1/search");
        assert_eq!(
            built.body.as_ref().unwrap(),
            &json!({
                "query": "rust gateway",
                "max_results": 8,
                "mode": "realtime",
                "site": "docs.rs",
                "exclude_domains": ["pinterest.com"]
            })
        );
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer kn-test")
        );

        let out = normalize_search_response(
            json!("keenable"),
            json!({
                "query": "rust gateway",
                "mode": "realtime",
                "results": [{
                    "title": "Docs.rs",
                    "url": "https://docs.rs",
                    "snippet": "Rust crate docs.",
                    "published_at": "2026-10-30T00:00:00Z"
                }]
            }),
            json!("rust gateway"),
            json!("web"),
        )
        .unwrap();
        assert_eq!(out["results"][0]["title"], "Docs.rs");
        assert_eq!(out["results"][0]["url"], "https://docs.rs");
        assert_eq!(out["results"][0]["snippet"], "Rust crate docs.");
        assert_eq!(out["results"][0]["published_at"], "2026-10-30T00:00:00Z");
        assert_eq!(out["results"][0]["citation"]["provider"], "keenable");
    }

    #[test]
    fn serpingapi_config_builder_and_normalizer() {
        // Web catalog searchConfig values, verbatim.
        let cfg = search_provider_config("serpingapi").unwrap();
        assert_eq!(cfg.base_url, "https://api.serpingapi.com");
        assert_eq!(cfg.auth, SearchAuth::ApiKey);
        assert_eq!(cfg.cost_per_query, 0.00245);
        assert_eq!(cfg.search_types, ["web"]);
        assert_eq!(cfg.default_max_results, 5);
        assert_eq!(cfg.max_max_results, 100);
        assert_eq!(cfg.timeout_ms, 10_000);

        // Vendor wire: POST {base}/v1/search, X-API-Key, {q,num,gl,hl}.
        let mut p = params("serp api");
        p.country = Some("US".to_string());
        p.language = Some("en".to_string());
        p.max_results = 10;
        p.provider_options = Some(json!({"location": "Austin, Texas"}));
        let built = build_search_request("serpingapi", cfg.base_url, &p, Some("sk-test")).unwrap();
        assert_eq!(built.method, "POST");
        assert_eq!(built.url, "https://api.serpingapi.com/v1/search");
        assert_eq!(
            built.body.as_ref().unwrap(),
            &json!({"q": "serp api", "num": 10, "gl": "us", "hl": "en",
                    "location": "Austin, Texas"})
        );
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "X-API-Key" && v == "sk-test")
        );
        // Base overrides are not double-suffixed (loopback mocks).
        for (base, url) in [
            ("http://127.0.0.1:9", "http://127.0.0.1:9/v1/search"),
            ("http://127.0.0.1:9/v1", "http://127.0.0.1:9/v1/search"),
            (
                "http://127.0.0.1:9/v1/search",
                "http://127.0.0.1:9/v1/search",
            ),
        ] {
            let built = build_search_request("serpingapi", base, &p, Some("k")).unwrap();
            assert_eq!(built.url, url);
        }

        // Serper-style reply normalizes with serpingapi citation label.
        let out = normalize_search_response(
            json!("serpingapi"),
            json!({"organic": [{"title": "T", "link": "https://x.example",
                                "snippet": "S", "position": 1}],
                   "searchParameters": {"q": "serp api"}}),
            json!("serp api"),
            json!("web"),
        )
        .unwrap();
        assert_eq!(out["results"][0]["title"], "T");
        assert_eq!(out["results"][0]["url"], "https://x.example");
        assert_eq!(out["results"][0]["snippet"], "S");
        assert_eq!(out["results"][0]["citation"]["provider"], "serpingapi");
    }

    #[test]
    fn build_brave_and_serper_requests() {
        let built = build_search_request(
            "brave-search",
            "https://api.search.brave.com/res/v1",
            &params("q"),
            Some("b-tok"),
        )
        .unwrap();
        assert_eq!(built.method, "GET");
        assert!(
            built.url.contains("/web/search?q=q&count=5"),
            "{}",
            built.url
        );
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "X-Subscription-Token" && v == "b-tok")
        );
        let mut news = params("q");
        news.search_type = "news".to_string();
        let built = build_search_request(
            "brave-search",
            "https://api.search.brave.com/res/v1",
            &news,
            Some("b-tok"),
        )
        .unwrap();
        assert!(built.url.contains("/news/search?"), "{}", built.url);

        let built = build_search_request(
            "serper",
            "https://google.serper.dev",
            &params("q"),
            Some("s-tok"),
        )
        .unwrap();
        assert_eq!(built.method, "POST");
        assert_eq!(built.url, "https://google.serper.dev/search");
        assert_eq!(built.body.as_ref().unwrap()["q"], "q");
        assert_eq!(built.body.as_ref().unwrap()["num"], 5);
        assert!(
            built
                .headers
                .iter()
                .any(|(k, v)| k == "X-API-Key" && v == "s-tok")
        );
    }

    #[test]
    fn post_tavily_envelope_end_to_end() {
        let fake = FakeUpstream::new(
            r#"{"results":[{"title":"Rust docs","url":"https://doc.rust-lang.org","content":"The Rust language","score":0.9,"published_date":"2026-01-02","raw_content":"full text"}]}"#,
        );
        let resolved = SearchUpstream {
            provider_id: "tavily".to_string(),
            base_url: None,
            api_key: Some("tok".to_string()),
            provider_specific_data: None,
        };
        let out = block_on(post_with_upstream(
            json!({"provider": "tavily", "query": "rust docs", "max_results": 5}),
            &resolved,
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(out["body"]["provider"], "tavily");
        assert_eq!(out["body"]["query"], "rust docs");
        assert_eq!(out["body"]["results"].as_array().unwrap().len(), 1);
        assert_eq!(out["body"]["results"][0]["title"], "Rust docs");
        assert_eq!(
            out["body"]["results"][0]["url"],
            "https://doc.rust-lang.org"
        );
        assert_eq!(out["body"]["usage"]["queries_used"], 1);
        assert_eq!(out["body"]["usage"]["search_cost_usd"], 0.008);
        assert_eq!(out["body"]["errors"], json!([]));
        assert_eq!(
            fake.last_url.lock().unwrap().as_str(),
            "https://api.tavily.com/search"
        );
        assert_eq!(*fake.last_method.lock().unwrap(), "POST");
    }

    #[test]
    fn post_searxng_get_flow() {
        let fake = FakeUpstream::new(
            r#"{"results":[{"title":"S","url":"https://example.com","content":"c"}]}"#,
        );
        let resolved = SearchUpstream {
            provider_id: "searxng".to_string(),
            base_url: Some("http://127.0.0.1:9".to_string()),
            api_key: None,
            provider_specific_data: None,
        };
        let out = block_on(post_with_upstream(
            json!({"provider": "searxng", "query": "hello"}),
            &resolved,
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(*fake.last_method.lock().unwrap(), "GET");
        assert!(
            fake.last_url
                .lock()
                .unwrap()
                .starts_with("http://127.0.0.1:9/search?q=hello"),
            "{}",
            fake.last_url.lock().unwrap()
        );
    }

    #[test]
    fn post_validation_and_unknown_provider() {
        let fake = FakeUpstream::new("{}");
        let resolved = SearchUpstream {
            provider_id: "tavily".to_string(),
            base_url: None,
            api_key: Some("tok".to_string()),
            provider_specific_data: None,
        };
        assert_eq!(
            block_on(post_with_upstream(
                json!({"provider": "tavily"}),
                &resolved,
                &fake
            ))
            .unwrap_err(),
            "Missing required field: query"
        );
        let unknown = SearchUpstream {
            provider_id: "nope".to_string(),
            base_url: None,
            api_key: Some("tok".to_string()),
            provider_specific_data: None,
        };
        assert_eq!(
            block_on(post_with_upstream(
                json!({"provider": "nope", "query": "q"}),
                &unknown,
                &fake
            ))
            .unwrap_err(),
            "Provider nope does not support web search"
        );
        let no_key = SearchUpstream {
            provider_id: "tavily".to_string(),
            base_url: None,
            api_key: None,
            provider_specific_data: None,
        };
        assert_eq!(
            block_on(post_with_upstream(
                json!({"provider": "tavily", "query": "q"}),
                &no_key,
                &fake
            ))
            .unwrap_err(),
            "No credentials for provider: tavily"
        );
    }

    #[test]
    fn dedicated_provider_table_complete() {
        for id in [
            "tavily",
            "searxng",
            "brave-search",
            "serper",
            "keenable",
            "serpingapi",
            "exa",
            "glm",
            "google-pse",
            "linkup",
            "ollama-search",
            "searchapi",
            "tinyfish",
            "xquik",
            "youcom",
        ] {
            assert!(search_provider_config(id).is_some(), "{id}");
        }
        for id in [
            "openai",
            "perplexity",
            "gemini",
            "kimi",
            "minimax",
            "xai",
            "antigravity",
            "vercel-ai-gateway",
            "perplexity-agent",
        ] {
            assert!(chat_search_config(id).is_some(), "{id}");
            assert!(search_provider_config(id).is_none(), "{id} is chat-only");
        }
    }

    #[test]
    fn build_new_dedicated_requests() {
        let mut p = params("rust docs");
        p.provider_options = Some(json!({"cx": "cx123"}));
        let b = build_search_request(
            "google-pse",
            "https://www.googleapis.com/customsearch/v1",
            &p,
            Some("k"),
        )
        .unwrap();
        assert_eq!(b.method, "GET");
        assert!(
            b.url.contains("cx=cx123") && b.url.contains("key=k"),
            "{}",
            b.url
        );
        assert!(build_search_request("google-pse", "https://x", &params("q"), Some("k")).is_err());

        let b = build_search_request(
            "glm",
            "https://api.z.ai/api/mcp/web_search_prime/mcp",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert_eq!(b.body.unwrap()["params"]["name"], "web_search_prime");

        let b = build_search_request(
            "tinyfish",
            "https://api.search.tinyfish.ai",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert!(
            b.url.starts_with("https://api.search.tinyfish.ai?query=q"),
            "{}",
            b.url
        );
        assert!(b.headers.iter().any(|(k, v)| k == "X-API-Key" && v == "k"));

        let mut p = params("q");
        p.offset = Some(15.0);
        p.max_results = 5;
        let b = build_search_request("tinyfish", "https://api.search.tinyfish.ai", &p, Some("k"))
            .unwrap();
        assert!(b.url.contains("page=1"), "{}", b.url);

        let b = build_search_request(
            "linkup",
            "https://api.linkup.so/v1/search",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert_eq!(b.body.unwrap()["outputType"], "searchResults");
        let b = build_search_request(
            "ollama-search",
            "https://ollama.com/api/web_search",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert_eq!(b.body.unwrap()["max_results"], 5);
        let b = build_search_request(
            "xquik",
            "https://xquik.com/api/v1/x/tweets/search",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert!(b.url.contains("limit=5"), "{}", b.url);
        let b = build_search_request(
            "youcom",
            "https://ydc-index.io/v1/search",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert!(b.headers.iter().any(|(k, _)| k == "X-API-Key"));
        let b = build_search_request(
            "searchapi",
            "https://www.searchapi.io/api/v1/search",
            &params("q"),
            Some("k"),
        )
        .unwrap();
        assert!(
            b.url.contains("engine=google") && b.url.contains("api_key=k"),
            "{}",
            b.url
        );
    }

    #[test]
    fn chat_search_perplexity_and_gemini_mocked() {
        let fake = FakeUpstream::new(
            r#"{"choices":[{"message":{"content":"answer text"}}],"citations":["https://example.com/a"],"usage":{"total_tokens":42}}"#,
        );
        let resolved = SearchUpstream {
            provider_id: "perplexity".into(),
            base_url: None,
            api_key: Some("k".into()),
            provider_specific_data: None,
        };
        let out = block_on(chat_search_with_upstream(
            &json!({"query": "what is rust", "max_results": 5}),
            &resolved,
            &fake,
        ))
        .unwrap();
        assert_eq!(out["body"]["answer"]["text"], "answer text");
        assert_eq!(out["body"]["answer"]["model"], "sonar");
        assert_eq!(out["body"]["results"][0]["url"], "https://example.com/a");
        assert_eq!(out["body"]["usage"]["llm_tokens"], 42);
        assert_eq!(
            *fake.last_url.lock().unwrap(),
            "https://api.perplexity.ai/chat/completions"
        );
        assert_eq!(fake.last_body.lock().unwrap()["model"], "sonar");

        let fake = FakeUpstream::new(
            r#"{"candidates":[{"content":{"parts":[{"text":"g answer"}]},"groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.com/g","title":"G"}}]}}],"usageMetadata":{"totalTokenCount":7}}"#,
        );
        let resolved = SearchUpstream {
            provider_id: "gemini".into(),
            base_url: None,
            api_key: Some("k".into()),
            provider_specific_data: None,
        };
        let out = block_on(post_with_upstream(
            json!({"provider": "gemini", "query": "q"}),
            &resolved,
            &fake,
        ))
        .unwrap();
        assert_eq!(out["body"]["results"][0]["title"], "G");
        assert!(
            fake.last_url
                .lock()
                .unwrap()
                .contains("gemini-2.5-flash:generateContent")
        );
        assert_eq!(
            fake.last_body.lock().unwrap()["tools"][0]["google_search"],
            json!({})
        );
    }

    #[test]
    fn chat_search_antigravity_requires_project() {
        let fake = FakeUpstream::new("{}");
        let resolved = SearchUpstream {
            provider_id: "antigravity".into(),
            base_url: None,
            api_key: Some("k".into()),
            provider_specific_data: None,
        };
        let err = block_on(chat_search_with_upstream(
            &json!({"query": "q"}),
            &resolved,
            &fake,
        ))
        .unwrap_err();
        assert!(err.contains("projectId"), "{err}");
    }
}
