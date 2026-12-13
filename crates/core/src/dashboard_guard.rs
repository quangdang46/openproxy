#![forbid(unsafe_code)]

//! Pure predicates ported from `src/dashboardGuard.js`
//! (`isLoopbackHostname`, `isPublicLlmApi`, `isPublicApi`,
//! `extractApiKey`); token/settings/DB checks stay JS.

use serde_json::Value;

/// `LOOPBACK_HOSTS` (`dashboardGuard.js:101`).
pub const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "::1"];

/// Public top-level prefixes (`dashboardGuard.js:29`).
pub const PUBLIC_PREFIXES: &[&str] = &[
    "/v1",
    "/v1beta",
    "/api/v1",
    "/api/v1beta",
    "/codex",
    "/responses",
];

/// `PUBLIC_API_PATHS` (`dashboardGuard.js:18`).
pub const PUBLIC_API_PATHS: &[&str] = &[
    "/api/health",
    "/api/init",
    "/api/locale",
    "/api/auth/login",
    "/api/auth/logout",
    "/api/auth/status",
    "/api/auth/oidc",
    "/api/auth/saml",
    "/api/version",
    "/api/settings/require-login",
    // Static provider/model metadata; web catalogStore auto-loads it
    // on module import (pre-login pages included), no secrets in payload.
    "/api/catalog",
];

/// `isLoopbackHostname(h)` (`dashboardGuard.js:105`): trims,
/// lowercases, unwraps `[...]` (IPv6 literal), strips a single
/// `:port`, strips a `::ffff:` prefix, then set membership.
pub fn is_loopback_hostname(h: Option<&str>) -> bool {
    let Some(h) = h else { return false };
    let mut name = h.trim().to_lowercase();
    if name.starts_with('[') {
        let Some(end) = name.find(']') else {
            return false;
        };
        name = name[1..end].to_string();
    } else if name.matches(':').count() == 1 {
        name = name[..name.find(':').unwrap()].to_string();
    }
    if let Some(rest) = name.strip_prefix("::ffff:") {
        name = rest.to_string();
    }
    LOOPBACK_HOSTS.contains(&name.as_str())
}

/// `isPublicLlmApi(pathname)` (`dashboardGuard.js:141`).
pub fn is_public_llm_api(pathname: &str) -> bool {
    PUBLIC_PREFIXES
        .iter()
        .any(|p| pathname == *p || pathname.starts_with(&format!("{p}/")))
}

/// `isPublicApi(pathname)` (`dashboardGuard.js:195`).
pub fn is_public_api(pathname: &str) -> bool {
    if is_public_llm_api(pathname) {
        return true;
    }
    PUBLIC_API_PATHS
        .iter()
        .any(|p| pathname == *p || pathname.starts_with(&format!("{p}/")))
}

/// `extractApiKey(request)` (`dashboardGuard.js:145`): Bearer
/// token, then `x-api-key`, then `x-goog-api-key`, then `key`
/// query param. Headers are given as `(name, value)` pairs;
/// header lookup is case-insensitive, first match wins (like
/// `Headers.get`), and empty strings are falsy in JS.
pub fn extract_api_key(headers: &Value, query: &Value) -> Option<String> {
    let entry_pair = |e: &Value| -> Option<(String, String)> {
        if let Some(a) = e.as_array() {
            Some((
                a.first()?.as_str()?.to_string(),
                a.get(1)?.as_str()?.to_string(),
            ))
        } else {
            Some((
                e.get("name")?.as_str()?.to_string(),
                e.get("value")?.as_str()?.to_string(),
            ))
        }
    };
    let get = |name: &str| -> Option<String> {
        headers
            .as_array()?
            .iter()
            .filter_map(entry_pair)
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    };
    if let Some(auth) = get("authorization")
        && let Some(rest) = auth.strip_prefix("Bearer ")
    {
        return Some(rest.to_string());
    }
    if let Some(k) = get("x-api-key")
        && !k.is_empty()
    {
        return Some(k);
    }
    if let Some(k) = get("x-goog-api-key")
        && !k.is_empty()
    {
        return Some(k);
    }
    query
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
