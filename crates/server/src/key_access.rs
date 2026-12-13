//! Per-API-key access enforcement on the `/v1/*` inference endpoints —
//! port of `js/9router/src/sse/services/keyAccess.js`
//! (`enforceKeyAccess` :123-132, `enforceKeyAccessResolved` :140-146,
//! `enforceKeyAccessProvider` :152-160, `getKeyAccessContext` :66-76,
//! `getAllowSets` :80-97).
//!
//! A restricted key (`access: {restricted: true, allow: [...]}` on the
//! key record) may call only the combos/models in its allow list.
//! Matching is exact and case-insensitive on *resolved* identities:
//! a request routing as a combo is allowed iff that combo's name is
//! listed (an allowed combo grants its members only when reached
//! through the combo, never by member name); a request routing to a
//! model is allowed iff its resolved `providerId/model` equals the
//! resolved identity of a listed entry (so `cx/gpt-5`, `codex/gpt-5`
//! and an alias pointing there are one target, while `MAIN` when the
//! combo is `Main` routes to `openai/MAIN` and is judged as that
//! model); search/fetch (provider IS the model) need the resolved
//! provider id listed bare, or a listed combo.
//!
//! Denial is the oracle `keyAccessDeniedResponse` (keyAccess.js:113-116):
//! HTTP 403 with the `errorResponse` envelope
//! (`open-sse/utils/error.js:23-32` → `buildErrorBody`):
//! `{"error":{"message":"This API key is not allowed to use model
//! \"<requested>\"","type":"permission_error","code":"insufficient_quota"}}`
//! plus `Access-Control-Allow-Origin: *`. The message names only what
//! the client sent — never the key name or its allow list.
//!
//! Unrestricted keys, no key, and unknown keys are untouched
//! (`getKeyAccessContext` returns null; authentication is the
//! guard's / `requireApiKey`'s job, not this module's). The check
//! runs before any credential lookup in every handler, so a denied
//! request never touches a provider account.
//!
//! Identity resolution mirrors worker B's `/v1/models` filter
//! (`models_routes::filter_v1_models_for_allow`, same
//! `getModelInfo` semantics from `sse/services/model.js:38-79`:
//! provider-node prefixes, model-alias map + `grok-build` builtin,
//! provider inference) with one oracle-faithful difference: a bare
//! name resolves to "combo" (no provider) only on an *exact* combo
//! name match (`getComboByName` is a case-sensitive SQL lookup,
//! `combosRepo.js:29-33`), so a case variant of a combo name is
//! judged as the model it routes to. Known omission, shared with
//! `fallbackToClaudeOAuth` (model.js:100-112) is applied on the
//! bare-name path: when no anthropic connection is active but a
//! Claude OAuth one is, a bare `claude-*` request is judged as
//! `claude/claude-*`, matching where it routes.

use std::collections::HashSet;

use axum::{
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::models_routes::restricted_key_allow;

/// `?key=` value from the request URI (last-resort client-key
/// spelling, keyAccess.js:38-49), percent-decoded exactly as the
/// guard decodes it: `sk%2D…` is the
/// same key as `sk-…`, so a restricted key cannot hide behind an
/// encoded spelling.
pub(crate) fn query_key_owned(uri: &Uri) -> Option<String> {
    uri.query()?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (crate::guard::percent_decode_query_value(k) == "key")
            .then(|| crate::guard::percent_decode_query_value(v))
    })
}

/// `keyAccessDeniedResponse(ctx, requested)` (keyAccess.js:113-116).
fn denied_response(requested: &str) -> Response {
    let message = openproxy_core::constants::key_access_denied_message(requested);
    let body = openproxy_core::errors::build_error_body(
        &json!(403),
        &json!(openproxy_core::redact::redact_secrets(&message)),
    )
    .to_value();
    let mut resp = (StatusCode::FORBIDDEN, Json(body)).into_response();
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    resp
}

/// Resolved allow sets (`getAllowSets`, keyAccess.js:80-97) plus the
/// routing tables identity resolution needs.
struct KeyAccess {
    combos: HashSet<String>,
    models: HashSet<String>,
    providers: HashSet<String>,
    /// Exact combo names (case-sensitive routing lookup).
    combo_names_exact: HashSet<String>,
    /// Exact combo name → has at least one member
    /// (`getComboModels`, model.js:88-97).
    combo_has_members: HashSet<String>,
    aliases: Value,
    nodes: Vec<Value>,
    claude_fallback: bool,
}

/// `getKeyAccessContext(request)` (keyAccess.js:66-76): `None` when
/// unrestricted (no/unknown/unrestricted key).
fn key_access_context(
    store: &openproxy_db::sqlite_store::SqliteStore,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Option<KeyAccess> {
    let allow = restricted_key_allow(store, headers, query)?;
    let combos = store.get_combos().unwrap_or_default();
    let aliases = store.get_model_aliases().unwrap_or_else(|_| json!({}));
    let nodes = store.get_provider_nodes(None).unwrap_or_default();

    let combo_names_lower: HashSet<String> = combos
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_lowercase)
        .collect();
    let combo_names_exact: HashSet<String> = combos
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let combo_has_members: HashSet<String> = combos
        .iter()
        .filter(|c| {
            c.get("models")
                .and_then(Value::as_array)
                .is_some_and(|m| !m.is_empty())
        })
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();

    let mut ctx = KeyAccess {
        combos: HashSet::new(),
        models: HashSet::new(),
        providers: HashSet::new(),
        combo_names_exact,
        combo_has_members,
        aliases,
        nodes,
        claude_fallback: crate::models_routes::claude_oauth_fallback(store),
    };
    for entry in &allow {
        let key = entry.to_lowercase();
        if combo_names_lower.contains(&key) {
            ctx.combos.insert(key);
            continue;
        }
        if let Some((provider, model)) = ctx.resolved_identity(entry) {
            ctx.models
                .insert(format!("{provider}/{model}").to_lowercase());
        }
        if !entry.contains('/') {
            ctx.providers
                .insert(provider_id_for_alias(entry).to_lowercase());
        }
    }
    Some(ctx)
}

/// `resolveProviderId(entry)` (providers.js): alias → provider id,
/// unknown input unchanged.
fn provider_id_for_alias(alias: &str) -> String {
    openproxy_core::constants::resolve_provider_id_value(json!(alias))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| alias.to_string())
}

impl KeyAccess {
    /// `getModelInfo(modelStr)` (model.js:38-79) reduced to the
    /// `(provider, model)` pair; `None` provider ⇔ an existing
    /// combo (exact name) routes nowhere as a model.
    fn resolved_identity(&self, model_str: &str) -> Option<(String, String)> {
        let parsed = openproxy_core::models_util::parse_model(&json!(model_str)).ok()?;
        if !parsed.is_alias {
            let prefix = parsed.provider_alias.as_str().unwrap_or_default();
            let model = parsed.model.as_str().unwrap_or_default();
            let reserved = openproxy_core::constants::get_provider_by_alias_value(json!(prefix))
                .is_ok_and(|v| !v.is_null());
            if !reserved {
                for node_type in [
                    "openai-compatible",
                    "anthropic-compatible",
                    "custom-embedding",
                ] {
                    let node = self.nodes.iter().find(|n| {
                        n.get("type").and_then(Value::as_str) == Some(node_type)
                            && n.get("prefix").and_then(Value::as_str) == Some(prefix)
                    });
                    if let Some(node_id) = node.and_then(|n| n.get("id")).and_then(Value::as_str) {
                        return Some((node_id.to_string(), model.to_string()));
                    }
                }
            }
            let provider = parsed.provider.as_str().unwrap_or_default();
            return Some((provider.to_string(), model.to_string()));
        }
        if self.combo_names_exact.contains(model_str) {
            return None;
        }
        // Bare-name path only: fallbackToClaudeOAuth wraps
        // getModelInfoCore (model.js:78,100-112).
        let apply_fallback = |provider: &str| -> String {
            if self.claude_fallback && provider == "anthropic" {
                "claude".to_string()
            } else {
                provider.to_string()
            }
        };
        let builtin = json!({"grok-build": "gcli/grok-build"});
        for map in [&self.aliases, &builtin] {
            if let Ok(Some(resolved)) =
                openproxy_core::models_util::resolve_model_alias_from_map(&json!(model_str), map)
            {
                if let (Some(provider), Some(model)) =
                    (resolved.provider.as_str(), resolved.model.as_str())
                {
                    return Some((apply_fallback(provider), model.to_string()));
                }
            }
        }
        let provider =
            openproxy_core::models_util::infer_provider_from_model_name(&json!(model_str))
                .unwrap_or_else(|_| "openai".to_string());
        Some((apply_fallback(&provider), model_str.to_string()))
    }

    /// `isModelStringAllowed(ctx, requested)` (keyAccess.js:99-106).
    fn is_model_string_allowed(&self, requested: &str) -> bool {
        match self.resolved_identity(requested) {
            // provider null ⇔ an existing combo with no members
            // (or, here, any exact combo name reached outside the
            // combo branch): allowed iff the combo is listed.
            None => self.combos.contains(&requested.to_lowercase()),
            Some((provider, model)) => self
                .models
                .contains(&format!("{provider}/{model}").to_lowercase()),
        }
    }
}

/// `enforceKeyAccess(ctx, requested)` (keyAccess.js:123-132): gate
/// for endpoints whose `model` may be a combo or a model (chat /
/// messages / responses / compact via the chat pipeline, image
/// generation, TTS). Call with the requested string BEFORE combo
/// expansion. `Some(response)` is the 403 to return; `None` allows.
pub(crate) fn enforce_key_access(
    store: &openproxy_db::sqlite_store::SqliteStore,
    headers: &HeaderMap,
    query: Option<&str>,
    requested: &str,
) -> Option<Response> {
    let ctx = key_access_context(store, headers, query)?;
    if requested.is_empty() {
        return Some(denied_response(requested));
    }
    // getComboModels(requested): no slash, exact combo, non-empty.
    let routes_as_combo = !requested.contains('/') && ctx.combo_has_members.contains(requested);
    let allowed = if routes_as_combo {
        ctx.combos.contains(&requested.to_lowercase())
    } else {
        ctx.is_model_string_allowed(requested)
    };
    if allowed {
        None
    } else {
        Some(denied_response(requested))
    }
}

/// `enforceKeyAccessResolved(ctx, requested, provider, model)`
/// (keyAccess.js:140-146): gate for endpoints that resolve a single
/// provider/model themselves (embeddings, STT, systemone, video,
/// Gemini-native TTS). A missing provider/model (e.g. a multipart
/// video body we do not parse) is denied for restricted keys: an
/// unverifiable target is not an allowed one. `requested` is only
/// the label named in the denial message.
pub(crate) fn enforce_key_access_resolved(
    store: &openproxy_db::sqlite_store::SqliteStore,
    headers: &HeaderMap,
    query: Option<&str>,
    requested: &str,
    provider: Option<&str>,
    model: Option<&str>,
) -> Option<Response> {
    let ctx = key_access_context(store, headers, query)?;
    let label = if requested.is_empty() {
        match provider {
            Some(p) => format!("{p}/{}", model.unwrap_or_default()),
            None => String::new(),
        }
    } else {
        requested.to_string()
    };
    let (Some(provider), Some(model)) = (provider, model) else {
        return Some(denied_response(&label));
    };
    if provider.is_empty() || model.is_empty() {
        return Some(denied_response(&label));
    }
    let identity = format!("{provider}/{model}").to_lowercase();
    if ctx.models.contains(&identity) {
        None
    } else {
        Some(denied_response(&label))
    }
}

/// Like [`enforce_key_access_resolved`], but resolves
/// `provider/model` from the requested string via `getModelInfo`
/// first (embeddings.js:79-89, stt.js:62-70, systemone.js:71-81).
/// An exact combo name resolves to no provider: the oracle 400s
/// ("Invalid model format") before the gate for every key; here
/// only restricted keys are denied (403) and unrestricted behavior
/// is left to the handler's existing resolution, unchanged.
pub(crate) fn enforce_key_access_for_model_string(
    store: &openproxy_db::sqlite_store::SqliteStore,
    headers: &HeaderMap,
    query: Option<&str>,
    requested: &str,
) -> Option<Response> {
    let ctx = key_access_context(store, headers, query)?;
    let allowed = match ctx.resolved_identity(requested) {
        Some((provider, model)) => ctx
            .models
            .contains(&format!("{provider}/{model}").to_lowercase()),
        None => false,
    };
    if allowed {
        None
    } else {
        Some(denied_response(requested))
    }
}

/// `enforceKeyAccessProvider(ctx, requested, comboModels)`
/// (keyAccess.js:152-160): gate for search/fetch, where the
/// provider IS the model. `is_combo` is routing's own combo
/// resolution for `requested` (`getComboModelsFromData`).
pub(crate) fn enforce_key_access_provider(
    store: &openproxy_db::sqlite_store::SqliteStore,
    headers: &HeaderMap,
    query: Option<&str>,
    requested: &str,
    is_combo: bool,
) -> Option<Response> {
    let ctx = key_access_context(store, headers, query)?;
    if requested.is_empty() {
        return Some(denied_response(requested));
    }
    let allowed = if is_combo {
        ctx.combos.contains(&requested.to_lowercase())
    } else {
        ctx.providers
            .contains(&provider_id_for_alias(requested).to_lowercase())
    };
    if allowed {
        None
    } else {
        Some(denied_response(requested))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with(allow: &str) -> openproxy_db::sqlite_store::SqliteStore {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
        store
            .create_combo(
                "combo-1",
                "Main",
                None,
                &json!(["openai/gpt-4o", "anthropic/claude-sonnet-4-20250514"]),
                "2026-12-12T00:00:00.000Z",
            )
            .unwrap();
        store
            .create_combo(
                "combo-2",
                "Empty",
                None,
                &json!([]),
                "2026-12-12T00:00:00.000Z",
            )
            .unwrap();
        store.set_model_alias("fast", "openai/gpt-4o").unwrap();
        store
            .create_api_key(
                &json!("restricted"),
                "machine",
                "sk-test-restricted",
                "key-1",
                "2026-12-12T00:00:00.000Z",
                1,
                allow,
            )
            .unwrap();
        store
    }

    fn headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer sk-test-restricted".parse().unwrap(),
        );
        h
    }

    #[test]
    fn combo_grants_through_name_not_member() {
        let store = store_with(r#"["Main"]"#);
        let h = headers();
        assert!(enforce_key_access(&store, &h, None, "Main").is_none());
        // Member by name needs its own entry.
        assert!(enforce_key_access(&store, &h, None, "openai/gpt-4o").is_some());
        // Case variant routes as a model (openai/MAIN), not the combo.
        assert!(enforce_key_access(&store, &h, None, "MAIN").is_some());
    }

    #[test]
    fn model_identity_spellings_match() {
        let store = store_with(r#"["fast", "cx/gpt-5"]"#);
        let h = headers();
        assert!(enforce_key_access(&store, &h, None, "openai/gpt-4o").is_none());
        assert!(enforce_key_access(&store, &h, None, "fast").is_none());
        assert!(enforce_key_access(&store, &h, None, "codex/gpt-5").is_none());
        assert!(enforce_key_access(&store, &h, None, "openai/gpt-5").is_some());
    }

    #[test]
    fn empty_combo_allowed_only_when_listed() {
        let store = store_with(r#"["Empty"]"#);
        assert!(enforce_key_access(&store, &headers(), None, "Empty").is_none());
        let store = store_with(r#"["Main"]"#);
        assert!(enforce_key_access(&store, &headers(), None, "Empty").is_some());
    }

    #[test]
    fn provider_gate_and_resolved_gate() {
        let store = store_with(r#"["tavily", "openai/gpt-4o"]"#);
        let h = headers();
        assert!(enforce_key_access_provider(&store, &h, None, "tavily", false).is_none());
        assert!(enforce_key_access_provider(&store, &h, None, "exa", false).is_some());
        assert!(enforce_key_access_provider(&store, &h, None, "Main", true).is_some());
        assert!(enforce_key_access_resolved(
            &store,
            &h,
            None,
            "gpt-4o",
            Some("openai"),
            Some("gpt-4o")
        )
        .is_none());
        // Unverifiable target is denied for restricted keys.
        assert!(enforce_key_access_resolved(&store, &h, None, "", Some("xai"), None).is_some());
    }

    #[test]
    fn query_key_owned_percent_decodes_like_guard() {
        let uri: Uri = "/v1/chat/completions?key=sk%2Dtest%2B1&x=1"
            .parse()
            .unwrap();
        assert_eq!(query_key_owned(&uri).as_deref(), Some("sk-test+1"));
        let uri: Uri = "/v1/chat/completions?k%65y=sk-test".parse().unwrap();
        assert_eq!(query_key_owned(&uri).as_deref(), Some("sk-test"));
    }

    #[test]
    fn parallel_key_churn_and_combo_updates_stay_consistent() {
        // Deterministic concurrency probe: 8 threads each create,
        // read-through (key-access gate) and delete their own keys
        // while another thread rewrites the combo the restricted
        // key allows. No operation may error or panic, the gate
        // must keep allowing the combo throughout, and the final
        // state is exactly the seeded restricted key.
        let store = std::sync::Arc::new(store_with(r#"["Main"]"#));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
        let mut handles = Vec::new();
        for t in 0..8 {
            let store = store.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                for i in 0..25 {
                    let id = format!("churn-{t}-{i}");
                    store
                        .create_api_key(
                            &json!(format!("churn-{t}")),
                            "machine",
                            &format!("sk-churn-{t}-{i}"),
                            &id,
                            "2026-12-13T00:00:00.000Z",
                            0,
                            "[]",
                        )
                        .unwrap();
                    // Concurrent combo rewrites must never make the
                    // restricted key lose its combo grant mid-flight.
                    assert!(enforce_key_access(&store, &headers(), None, "Main").is_none());
                    assert!(store.delete_api_key(&id).unwrap());
                }
            }));
        }
        let combo_store = store.clone();
        let combo_barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            combo_barrier.wait();
            for i in 0..50 {
                let models = if i % 2 == 0 {
                    json!(["openai/gpt-4o"])
                } else {
                    json!(["openai/gpt-4o", "anthropic/claude-sonnet-4-20250514"])
                };
                combo_store
                    .update_combo("combo-1", "Main", None, &models, "2026-12-13T00:00:00.000Z")
                    .unwrap();
            }
        }));
        for h in handles {
            h.join().unwrap();
        }
        let keys = store.get_api_keys().unwrap();
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert_eq!(keys[0]["id"], json!("key-1"));
        assert!(enforce_key_access(&store, &headers(), None, "Main").is_none());
    }

    #[test]
    fn unrestricted_and_unknown_keys_pass() {
        let store = store_with(r#"[]"#);
        assert!(enforce_key_access(&store, &HeaderMap::new(), None, "openai/gpt-4o").is_none());
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer sk-unknown".parse().unwrap(),
        );
        assert!(enforce_key_access(&store, &h, None, "openai/gpt-4o").is_none());
    }
}
