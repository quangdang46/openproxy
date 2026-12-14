#![forbid(unsafe_code)]

//! Model-string utilities — real-Rust port of the sync exports of
//! JS-semantics scaffold. Reference behavior: the JS adapter at
//! `js/9router/open-sse/services/model.js` (async `getModelInfoCore`
//! stays JS-side and is not part of this crate).
//!
//! `ALIAS_TO_PROVIDER_ID` is embedded as `alias-map.json` — a snapshot
//! of the map built from `open-sse/providers/registry/index.js` +
//! `MEDIA_ONLY_ALIASES` at port time (regenerate with
//! `gen-alias-map.mjs` when the registry changes).
//!
//! Exports:
//! - [`resolve_provider_alias`] — `ALIAS_TO_PROVIDER_ID[k] || aliasOrId`.
//! - [`parse_model`] — `parseModel(modelStr)` → [`ParsedModel`].
//! - [`resolve_model_alias_from_map`] — `resolveModelAliasFromMap` →
//!   `Option<ResolvedModel>`.
//! - [`infer_provider_from_model_name`] — the private
//!   `inferProviderFromModelName` used by `getModelInfoCore`.
//!
//! API; `tests/unit.rs` covers the domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bytes":…}`, `{"$map":…}`,
//!   `{"$set":…}`, `{"$date":…}`, `{"$aliasproto":…}`) are a
//!   ordinary objects. Recorded cases containing markers are skipped
//!   and counted.
//! - **`Object.prototype` member keys.** JS `ALIAS_TO_PROVIDER_ID[k]`
//!   for `"__proto__"`/`"constructor"`/… returns the inherited member
//!   (function or `Object.prototype`); the typed API treats them as
//!   misses (the member is not a provider id and never occurs as a
//!   real alias).
//! - **`undefined` results** model as `None`/absent fields; explicit
//!   JS `null` members model as `Value::Null`.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/services/model.js` keep working during the
//! JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value, json};
use std::sync::LazyLock;

// ---- JS-semantics helpers (plain JSON only) --------------------------------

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

/// `String(v)` / object-key coercion, plain JSON.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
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

/// JS strict equality `===` on plain JSON: same-type primitives by
/// value, objects/arrays by reference identity.
fn strict_eq_val(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(_), _) | (Value::Object(_), _) => std::ptr::eq(a, b),
        _ => false,
    }
}

// ---- embedded alias map -------------------------------------------------------

static ALIAS_MAP: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../alias-map.json")).expect("alias-map.json")
});

/// `ALIAS_TO_PROVIDER_ID[key]` — own properties first; `"__proto__"`
/// yields `Object.prototype` (`{}`); other prototype members are
/// functions and are treated as misses in the typed domain.
fn alias_lookup(key: &str) -> Option<Value> {
    // Own properties first.
    if let Some(v) = ALIAS_MAP.get(key).filter(|v| js_truthy(v)) {
        return Some(v.clone());
    }
    // `ALIAS_TO_PROVIDER_ID["__proto__"]` hits the `__proto__` accessor
    // on Object.prototype and returns Object.prototype itself, which
    // serializes to `{}` — truthy, so `||` never falls through.
    if key == "__proto__" {
        return Some(Value::Object(Map::new()));
    }
    // Other inherited members (`constructor`, `hasOwnProperty`, …) are
    // functions — unrepresentable in the plain-JSON domain; treated as
    // misses (recorded cases carry `$aliasproto` markers and are skipped).
    None
}

fn type_error_not_fn(name: &str) -> String {
    format!("TypeError: {name} is not a function")
}

/// `v.includes("/")` + `v.indexOf("/")` + slices, for strings (UTF-16
/// units) and arrays (element `=== "/"`). `recv` names the receiver for
/// the `X.includes is not a function` TypeError. Returns
/// `(providerOrAlias, model)`.
fn split_first_slash(v: &Value, recv: &str) -> Result<Option<(Value, Value)>, String> {
    if let Value::String(s) = v {
        let units: Vec<u16> = s.encode_utf16().collect();
        let needle: Vec<u16> = "/".encode_utf16().collect();
        let pos = units
            .windows(needle.len())
            .position(|w| w == needle.as_slice());
        return Ok(pos.map(|i| {
            (
                Value::String(String::from_utf16_lossy(&units[..i])),
                Value::String(String::from_utf16_lossy(&units[i + 1..])),
            )
        }));
    }
    if let Value::Array(a) = v {
        let pos = a.iter().position(|x| strict_eq_val(x, &json!("/")));
        return Ok(pos.map(|i| {
            (
                Value::Array(a[..i].to_vec()),
                Value::Array(a[i + 1..].to_vec()),
            )
        }));
    }
    Err(type_error_not_fn(&format!("{recv}.includes")))
}

/// `x.includes("/")` truthiness without slicing.
fn includes_slash(v: &Value, recv: &str) -> Result<bool, String> {
    if let Value::String(s) = v {
        return Ok(s.contains('/'));
    }
    if let Value::Array(a) = v {
        return Ok(a.iter().any(|x| strict_eq_val(x, &json!("/"))));
    }
    Err(type_error_not_fn(&format!("{recv}.includes")))
}

// ---- public types ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedModel {
    pub provider: Value,
    pub model: Value,
    pub is_alias: bool,
    pub provider_alias: Value,
}

impl ParsedModel {
    /// The JS-shaped result object (key order matches the original).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), self.provider.clone());
        m.insert("model".into(), self.model.clone());
        m.insert("isAlias".into(), Value::Bool(self.is_alias));
        m.insert("providerAlias".into(), self.provider_alias.clone());
        Value::Object(m)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModel {
    pub provider: Value,
    pub model: Value,
}

impl ResolvedModel {
    /// The JS-shaped result object.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), self.provider.clone());
        m.insert("model".into(), self.model.clone());
        Value::Object(m)
    }
}

// ---- exports ------------------------------------------------------------------

/// `resolveProviderAlias(aliasOrId)` → `ALIAS_TO_PROVIDER_ID[k] || aliasOrId`.
///
/// The lookup key is JS `String(aliasOrId)`; a hit returns the provider
/// id, a miss echoes the input value unchanged.
pub fn resolve_provider_alias(alias_or_id: &Value) -> Result<Value, String> {
    let key = js_to_string(alias_or_id);
    if let Some(v) = alias_lookup(&key) {
        return Ok(v);
    }
    Ok(alias_or_id.clone())
}

/// `parseModel(modelStr)`.
pub fn parse_model(model_str: &Value) -> Result<ParsedModel, String> {
    if !js_truthy(model_str) {
        return Ok(ParsedModel {
            provider: Value::Null,
            model: Value::Null,
            is_alias: false,
            provider_alias: Value::Null,
        });
    }
    match split_first_slash(model_str, "modelStr")? {
        Some((provider_or_alias, model)) => {
            let provider = resolve_provider_alias(&provider_or_alias)?;
            Ok(ParsedModel {
                provider,
                model,
                is_alias: false,
                provider_alias: provider_or_alias,
            })
        }
        None => Ok(ParsedModel {
            provider: Value::Null,
            model: model_str.clone(),
            is_alias: true,
            provider_alias: Value::Null,
        }),
    }
}

/// `aliases[key]` — objects by coerced key, strings/arrays by
/// index/`"length"`, everything else → absent (JS `undefined`).
fn member_get(v: &Value, key: &Value) -> Option<Value> {
    let k = js_to_string(key);
    match v {
        Value::String(_) | Value::Array(_) => member_get_indexed(v, &k),
        Value::Object(m) => m.get(&k).cloned(),
        _ => None,
    }
}

fn member_get_indexed(v: &Value, k: &str) -> Option<Value> {
    if k == "length" {
        return Some(match v {
            Value::String(s) => json!(s.encode_utf16().count()),
            Value::Array(a) => json!(a.len()),
            _ => Value::Null,
        });
    }
    // Canonical array index only: "0"/"42" yes; "01", "1.5", "-1",
    // " 1", "" → absent (JS named-property lookup misses).
    let idx = canonical_index(k)?;
    match v {
        Value::String(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            units
                .get(idx)
                .map(|c| Value::String(String::from_utf16_lossy(&[*c])))
        }
        Value::Array(a) => a.get(idx).cloned(),
        _ => None,
    }
}

/// JS canonical numeric index: all digits, no leading zeros (except
/// "0").
fn canonical_index(k: &str) -> Option<usize> {
    if k.is_empty() || !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if k.len() > 1 && k.starts_with('0') {
        return None;
    }
    k.parse::<usize>().ok()
}

/// `resolveModelAliasFromMap(alias, aliases)` → `Option<ResolvedModel>`.
///
/// `aliases` falsy → `None`; a resolved string containing `/` splits
/// into provider/model; a resolved object/array with truthy `provider`
/// and `model` members resolves the provider alias. Everything else →
/// `None` (JS `null`).
pub fn resolve_model_alias_from_map(
    alias: &Value,
    aliases: &Value,
) -> Result<Option<ResolvedModel>, String> {
    if !js_truthy(aliases) {
        return Ok(None);
    }
    let Some(resolved) = member_get(aliases, alias) else {
        return Ok(None);
    };
    if !js_truthy(&resolved) {
        return Ok(None);
    }
    // `typeof resolved === "string" && resolved.includes("/")`
    if let Value::String(_) = resolved {
        if includes_slash(&resolved, "resolved")?
            && let Some((poa, model)) = split_first_slash(&resolved, "resolved")?
        {
            let provider = resolve_provider_alias(&poa)?;
            return Ok(Some(ResolvedModel { provider, model }));
        }
        return Ok(None);
    }
    // `typeof resolved === "object" && resolved.provider && resolved.model`
    // (arrays are objects too).
    if matches!(resolved, Value::Object(_) | Value::Array(_)) {
        let p = member_get(&resolved, &json!("provider"));
        let mm = member_get(&resolved, &json!("model"));
        if let (Some(p), Some(mm)) = (p, mm)
            && js_truthy(&p)
            && js_truthy(&mm)
        {
            let provider = resolve_provider_alias(&p)?;
            return Ok(Some(ResolvedModel {
                provider,
                model: mm,
            }));
        }
    }
    Ok(None)
}

/// `inferProviderFromModelName(modelName)` — private in the JS module;
/// exposed for the adapter's `getModelInfoCore`.
///
/// Falsy → `"openai"`; non-string truthy → `TypeError
/// modelName.toLowerCase is not a function`; otherwise the
/// `MODEL_PREFIX_PROVIDERS` `^`-anchored rules.
pub fn infer_provider_from_model_name(model_name: &Value) -> Result<String, String> {
    if !js_truthy(model_name) {
        return Ok("openai".to_string());
    }
    let Value::String(s) = model_name else {
        return Err(type_error_not_fn("modelName.toLowerCase"));
    };
    // JS `toLowerCase` — Unicode default.
    let m = s.to_lowercase();
    Ok(infer_provider(&m).to_string())
}

fn infer_provider(m: &str) -> &'static str {
    let b = m.as_bytes();
    let starts = |p: &str| m.starts_with(p);
    if m == "codex-auto-review" {
        return "codex";
    }
    if starts("gpt-") {
        let rest = &b[4..];
        if (rest.first() == Some(&b'5') || rest.first() == Some(&b'6'))
            && rest.get(1) == Some(&b'.')
        {
            return "codex"; // ^gpt-[56]\.
        }
        if starts("gpt-6-") {
            return "codex";
        }
        if starts("gpt-daybreak-") {
            return "codex";
        }
        if starts("gpt-reserve") {
            return "codex";
        }
    }
    if starts("claude-") {
        return "anthropic";
    }
    // ^(us|eu|ap|global)\.(anthropic|meta|amazon|mistral|xai)\.
    for region in ["us.", "eu.", "ap.", "global."] {
        if let Some(rest) = m.strip_prefix(region) {
            for svc in ["anthropic.", "meta.", "amazon.", "mistral.", "xai."] {
                if rest.starts_with(svc) {
                    return "bedrock";
                }
            }
        }
    }
    if starts("gemini-") {
        return "gemini";
    }
    if starts("gpt-") {
        return "openai";
    }
    // ^o[134]
    if b.len() >= 2 && b[0] == b'o' && matches!(b[1], b'1' | b'3' | b'4') {
        return "openai";
    }
    if starts("deepseek-") {
        return "openrouter";
    }
    "openai"
}

/// Oracle `RESERVED_PROVIDER_PREFIXES` (model.js:11-16): registry
/// ids + aliases + local xmtp/xiaomi-tokenplan overrides. A node
/// prefix in this set never shadows the built-in provider.
pub fn is_reserved_provider_prefix(prefix: &str) -> bool {
    if matches!(prefix, "xmtp" | "xiaomi-tokenplan") {
        return true;
    }
    // Alias map hit (alias -> different provider id) or registry
    // entry whose id/alias equals the prefix.
    if let Ok(resolved) = resolve_provider_alias(&json!(prefix))
        && resolved.as_str().is_some_and(|r| r != prefix)
    {
        return true;
    }
    crate::constants::get_provider_by_alias_value(json!(prefix))
        .map(|v| !v.is_null())
        .unwrap_or(false)
}

/// Provider-node prefix resolution (oracle sse/services/model.js
/// getModelInfo:42-58): the UI emits `{nodePrefix}/{modelId}`;
/// resolve a non-reserved prefix to its node id so connection
/// lookups (which key on the node id) find the node's connection.
/// Returns the input unchanged when it is empty, reserved, or no
/// node carries that prefix. Shared by the chat target resolver
/// and the translator step-3/send paths so they cannot diverge.
pub fn resolve_provider_node_prefix(
    store: &openproxy_db::sqlite_store::SqliteStore,
    prefix: &str,
) -> String {
    if prefix.is_empty() || is_reserved_provider_prefix(prefix) {
        return prefix.to_string();
    }
    for node_type in [
        "openai-compatible",
        "anthropic-compatible",
        "custom-embedding",
    ] {
        if let Ok(nodes) = store.get_provider_nodes(Some(node_type))
            && let Some(node) = nodes
                .iter()
                .find(|n| n.get("prefix").and_then(Value::as_str) == Some(prefix))
        {
            if let Some(id) = node.get("id").and_then(Value::as_str) {
                return id.to_string();
            }
            break;
        }
    }
    prefix.to_string()
}
