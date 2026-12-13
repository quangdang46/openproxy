#![forbid(unsafe_code)]

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

static RE_TIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^([0-9]+(?:\.[0-9]+)?)\s*([KM])?$").unwrap());
static RE_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

const HEADROOM_DEFAULT: f64 = 0.15;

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

/// Property read for `?.`/member access: primitives yield `None`.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// Property read for `??` chains: null AND undefined are nullish.
fn prop_nullish<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !x.is_null()),
        _ => None,
    }
}

/// First non-nullish of the named props (`a ?? b ?? c ?? …`).
fn first_nullish<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(p) = prop_nullish(v, k) {
            return Some(p);
        }
    }
    None
}

/// `String(v)` for plain JSON (object-key/toString coercion).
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

// ---- public types -------------------------------------------------------------

/// One context tier — the JS `{ name, tokenCount, isDefault }` shape.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextTier {
    pub name: String,
    pub token_count: i64,
    pub is_default: bool,
}

impl ContextTier {
    /// The JS-shaped tier object (key order matches the original).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), Value::String(self.name.clone()));
        m.insert("tokenCount".into(), Value::from(self.token_count));
        m.insert("isDefault".into(), Value::Bool(self.is_default));
        Value::Object(m)
    }
}

/// The `options` argument of [`resolve_qoder_context_tier`].
#[derive(Debug, Default, Clone, Copy)]
pub struct TierOptions<'a> {
    /// `options.preference` — coerced via JS `String(v ?? "")`.
    pub preference: Option<&'a Value>,
    /// `options.headroom` — used only when it is a JSON number.
    pub headroom: Option<f64>,
}

/// The resolution result of [`resolve_qoder_context_tier`] — the JS
/// `{ tier, estimatedTokens, reason }` shape.
#[derive(Debug, Clone, PartialEq)]
pub struct TierResolution {
    pub tier: ContextTier,
    pub estimated_tokens: f64,
    pub reason: String,
}

impl TierResolution {
    /// The JS-shaped result object.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("tier".into(), self.tier.to_value());
        m.insert(
            "estimatedTokens".into(),
            serde_json::Number::from_f64(self.estimated_tokens).map_or(Value::Null, Value::Number),
        );
        m.insert("reason".into(), Value::String(self.reason.clone()));
        Value::Object(m)
    }
}

// ---- exports ------------------------------------------------------------------

/// `parseTierTokenCount(value)` → token count as `f64`
/// (integer-valued; JS `0` on failure).
pub fn parse_tier_token_count(value: &Value) -> f64 {
    match value {
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() && f > 0.0 {
                f.floor()
            } else {
                0.0
            }
        }
        Value::String(s) => {
            let up = s.trim().to_uppercase();
            match RE_TIER.captures(&up) {
                Some(caps) => {
                    let num: f64 = caps[1].parse().unwrap_or(f64::NAN);
                    let mult = match caps.get(2).map(|m| m.as_str()) {
                        Some("K") => 1_000.0,
                        Some("M") => 1_000_000.0,
                        _ => 1.0,
                    };
                    let n = num * mult;
                    if n.is_finite() && n > 0.0 {
                        n.floor()
                    } else {
                        0.0
                    }
                }
                None => 0.0,
            }
        }
        _ => 0.0,
    }
}

fn tier_name(entry: &Value, token_count: i64) -> String {
    // `entry.name ?? entry.label ?? ... ?? entry.id` — first non-nullish.
    let raw = first_nullish(
        entry,
        &["name", "label", "display_name", "displayName", "key", "id"],
    );
    if let Some(Value::String(s)) = raw {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    const K: i64 = 1_000;
    const M: i64 = 1_000_000;
    if token_count >= M && token_count % M == 0 {
        return format!("{}M", token_count / M);
    }
    if token_count >= K && token_count % K == 0 {
        return format!("{}K", token_count / K);
    }
    token_count.to_string()
}

/// `getQoderContextTiers(modelConfig)` — tiers sorted ascending by
/// `tokenCount`; empty when `context_config`/`contextConfig` is absent
/// or not an array.
pub fn get_qoder_context_tiers(model_config: &Value) -> Vec<ContextTier> {
    let list = first_nullish(model_config, &["context_config", "contextConfig"]);
    let Some(Value::Array(entries)) = list else {
        return Vec::new();
    };
    // Map<tokenCount, tier> preserving insertion order; later entries
    // overwrite `name` but OR `isDefault`.
    let mut order: Vec<i64> = Vec::new();
    let mut by_count: HashMap<i64, (String, bool)> = HashMap::new();
    for entry in entries {
        // `!entry || typeof entry !== "object"` → skip (arrays pass
        // typeof object in JS).
        let is_obj_like = matches!(entry, Value::Object(_) | Value::Array(_));
        if !js_truthy(entry) || !is_obj_like {
            continue;
        }
        let tc_val = first_nullish(
            entry,
            &[
                "tokenCount",
                "token_count",
                "max_input_tokens",
                "maxInputTokens",
                "contextLength",
                "context_length",
            ],
        )
        .cloned()
        .unwrap_or(Value::Null);
        let tc_num = parse_tier_token_count(&tc_val);
        let token_count = tc_num as i64;
        if token_count == 0 {
            continue;
        }
        let is_default = prop(entry, "isDefault") == Some(&Value::Bool(true))
            || prop(entry, "is_default") == Some(&Value::Bool(true))
            || prop(entry, "default") == Some(&Value::Bool(true));
        let name = tier_name(entry, token_count);
        match by_count.get_mut(&token_count) {
            Some(slot) => {
                slot.0 = name;
                slot.1 = slot.1 || is_default;
            }
            None => {
                order.push(token_count);
                by_count.insert(token_count, (name, is_default));
            }
        }
    }
    order.sort_unstable();
    order
        .into_iter()
        .map(|tc| {
            let (name, is_default) = by_count.get(&tc).cloned().unwrap_or_default();
            ContextTier {
                name,
                token_count: tc,
                is_default,
            }
        })
        .collect()
}

fn is_cjk_unit(u: u16) -> bool {
    matches!(
        u,
        0x1100..=0x11ff | 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff00..=0xffef
    )
}

/// `estimateQoderPromptTokens(prompt)` — `Err` carries the JS
/// destructuring TypeError message for a `null` prompt.
pub fn estimate_qoder_prompt_tokens(prompt: &Value) -> Result<f64, String> {
    // `{ system, messages, tools } = {}` — primitives destructure to
    // undefined props; `null` throws.
    if prompt.is_null() {
        return Err("Cannot destructure property 'system' of 'null' as it is null.".to_string());
    }
    let get = |k: &str| -> Value {
        match prompt {
            Value::Object(_) => prop(prompt, k).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        }
    };
    let system = {
        let v = get("system");
        // `system || ""` — falsy → "". Absent key → Null → falsy.
        if js_truthy(&v) { v } else { json!("") }
    };
    let messages = {
        let v = get("messages");
        if js_truthy(&v) { v } else { json!([]) }
    };
    let tools = {
        let v = get("tools");
        if js_truthy(&v) { v } else { json!([]) }
    };
    let obj = json!({"system": system, "messages": messages, "tools": tools});
    // The typed domain has no `undefined`, so `JSON.stringify` needs
    // no stripping — absent members simply aren't present.
    let text = serde_json::to_string(&obj).unwrap_or_default();
    // JS `.length` and the CJK regex both operate on UTF-16 code units.
    let units: Vec<u16> = text.encode_utf16().collect();
    let cjk = units.iter().filter(|&&u| is_cjk_unit(u)).count();
    let est = (cjk as f64 + (units.len() - cjk) as f64 / 4.0).ceil();
    Ok(est)
}

fn find_named_tier(tiers: &[ContextTier], name: &str) -> Option<usize> {
    let wanted_up = name.to_uppercase();
    let wanted = RE_WS.replace_all(&wanted_up, "");
    // parseTierTokenCount(wanted).
    let as_count = parse_tier_token_count(&Value::String(wanted.clone().into()));
    for (i, t) in tiers.iter().enumerate() {
        let t_name_up = t.name.to_uppercase();
        let t_name_norm = RE_WS.replace_all(&t_name_up, "");
        if t_name_norm == wanted || (as_count != 0.0 && t.token_count as f64 == as_count) {
            return Some(i);
        }
    }
    None
}

/// `resolveQoderContextTier(modelConfig, prompt, options)` —
/// `Ok(None)` when no upgrade is needed (JS `null`); `Err` carries the
/// JS TypeError message for a `null` prompt or `null` options (only
/// reachable when tiers exist — callers pass `Option::None` for the
/// JS `undefined` default).
pub fn resolve_qoder_context_tier(
    model_config: &Value,
    prompt: &Value,
    options: Option<&TierOptions>,
) -> Result<Option<TierResolution>, String> {
    let tiers = get_qoder_context_tiers(model_config);
    if tiers.is_empty() {
        return Ok(None);
    }
    // JS reads `options.preference` here — `null` options would throw;
    // the typed `Option` cannot express `null` (documented divergence).
    let empty = TierOptions::default();
    let options = options.unwrap_or(&empty);

    // normalizeMode: String(preference ?? "") trim → "auto" when blank.
    let raw = match options.preference {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_to_string(v),
    };
    let trimmed = raw.trim();
    let mode = if trimmed.is_empty() {
        "auto".to_string()
    } else {
        trimmed.to_string()
    };

    let largest_idx = tiers.len() - 1;
    let default_idx = tiers.iter().position(|t| t.is_default).unwrap_or(0);
    let estimated_tokens = estimate_qoder_prompt_tokens(prompt)?;
    let headroom = options.headroom.unwrap_or(HEADROOM_DEFAULT);
    let need = (estimated_tokens * (1.0 + headroom)).ceil();

    let mode_lower = mode.to_lowercase();
    let mut reason: Option<String> = None;
    let mut tier_idx: Option<usize> = None;
    if mode_lower == "max" {
        tier_idx = Some(largest_idx);
        reason = Some("forced:max".to_string());
    } else if mode_lower == "default" {
        tier_idx = Some(default_idx);
        reason = Some("forced:default".to_string());
    } else if mode_lower != "auto"
        && let Some(named) = find_named_tier(&tiers, &mode)
    {
        let n_name = tiers[named].name.clone();
        tier_idx = Some(named);
        reason = Some(format!("forced:{n_name}"));
    }
    if reason.is_none() {
        // auto path
        let absent = Value::Null;
        let current_max = parse_tier_token_count(
            first_nullish(model_config, &["max_input_tokens", "maxInputTokens"]).unwrap_or(&absent),
        );
        let default_count = tiers[default_idx].token_count as f64;
        let current_limit = if current_max != 0.0 {
            current_max
        } else {
            default_count
        };
        // `need <= currentLimit` — NaN need → false → continue.
        if need <= current_limit {
            return Ok(None);
        }
        let fits = tiers.iter().position(|t| {
            let tc = t.token_count as f64;
            tc >= need && tc > current_limit
        });
        let chosen_idx = fits.unwrap_or(largest_idx);
        let chosen_count = tiers[chosen_idx].token_count as f64;
        if chosen_count <= current_limit {
            return Ok(None);
        }
        tier_idx = Some(chosen_idx);
        reason = Some(if fits.is_some() {
            "auto:fits".to_string()
        } else {
            "auto:largest".to_string()
        });
    }
    let idx = tier_idx.unwrap_or(default_idx);
    Ok(Some(TierResolution {
        tier: tiers[idx].clone(),
        estimated_tokens,
        reason: reason.unwrap_or_default(),
    }))
}

// ---- ported engine section ----

static RE_TIER_ENGINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^([0-9]+(?:\.[0-9]+)?)\s*([KM])?$").unwrap());
static RE_WS_ENGINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

const HEADROOM_DEFAULT_ENGINE: f64 = 0.15;

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy_value(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => !is_undef(v),
    }
}

/// Property read for `?.`/member access: primitives yield undefined.
fn prop_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// Property read for `??` chains: null AND undefined are nullish.
fn prop_nullish_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !x.is_null() && !is_undef(x)),
        _ => None,
    }
}

/// First non-nullish of the named props (`a ?? b ?? c`).
fn first_nullish_value<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(p) = prop_nullish_value(v, k) {
            return Some(p);
        }
    }
    None
}

fn js_to_string_value(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_to_string_value(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `String(x ?? "")` for normalizeMode.
fn normalize_mode(preference: Option<&Value>) -> String {
    let raw = match preference {
        None => String::new(),
        Some(v) => js_to_string_value(v),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "auto".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Port of `parseTierTokenCount` (`open-sse/shared/qoder/contextTier.js:27`).
pub fn parse_tier_token_count_value(value: Value) -> Result<Value, String> {
    match &value {
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            let out = if f.is_finite() && f > 0.0 {
                f.floor()
            } else {
                0.0
            };
            Ok(js_values::js::number(out))
        }
        Value::String(s) => {
            let up = s.trim().to_uppercase();
            let n_out = match RE_TIER_ENGINE.captures(&up) {
                Some(caps) => {
                    let num: f64 = caps[1].parse().unwrap_or(f64::NAN);
                    let mult = match caps.get(2).map(|m| m.as_str()) {
                        Some("K_ENGINE") => 1_000.0,
                        Some("M_ENGINE") => 1_000_000.0,
                        _ => 1.0,
                    };
                    let n = num * mult;
                    if n.is_finite() && n > 0.0 {
                        n.floor()
                    } else {
                        0.0
                    }
                }
                None => 0.0,
            };
            Ok(js_values::js::number(n_out))
        }
        _ => Ok(js_values::js::number(0.0)),
    }
}

fn tier_name_value(entry: &Value, token_count: i64) -> String {
    // `entry.name ?? entry.label ?? ... ?? entry.id` — first non-nullish.
    let raw = first_nullish_value(
        entry,
        &["name", "label", "display_name", "displayName", "key", "id"],
    );
    if let Some(Value::String(s)) = raw {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    const K_ENGINE: i64 = 1_000;
    const M_ENGINE: i64 = 1_000_000;
    if token_count >= M_ENGINE && token_count % M_ENGINE == 0 {
        return format!("{}M_ENGINE", token_count / M_ENGINE);
    }
    if token_count >= K_ENGINE && token_count % K_ENGINE == 0 {
        return format!("{}K_ENGINE", token_count / K_ENGINE);
    }
    token_count.to_string()
}

fn tier_obj(name: String, token_count: i64, is_default: bool) -> Value {
    let mut m = Map::new();
    m.insert("name".to_string(), Value::String(name));
    m.insert(
        "tokenCount".to_string(),
        js_values::js::number(token_count as f64),
    );
    m.insert("isDefault".to_string(), Value::Bool(is_default));
    Value::Object(m)
}

/// Port of `getQoderContextTiers` (`open-sse/shared/qoder/contextTier.js:48`).
pub fn get_qoder_context_tiers_value(model_config: Value) -> Result<Value, String> {
    // `modelConfig?.context_config ?? modelConfig?.contextConfig`
    let list = first_nullish_value(&model_config, &["context_config", "contextConfig"]);
    let Some(Value::Array(entries)) = list else {
        return Ok(Value::Array(vec![]));
    };
    // Map<tokenCount, tier> preserving insertion order; later entries
    // overwrite `name` but OR `isDefault`.
    let mut order: Vec<i64> = Vec::new();
    let mut by_count: std::collections::HashMap<i64, (String, bool)> =
        std::collections::HashMap::new();
    for entry in entries {
        // `!entry || typeof entry !== "object"` → skip (arrays pass typeof).
        let is_obj_like = matches!(entry, Value::Object(_) | Value::Array(_));
        if !js_truthy_value(entry) || !is_obj_like {
            continue;
        }
        let tc_val = first_nullish_value(
            entry,
            &[
                "tokenCount",
                "token_count",
                "max_input_tokens",
                "maxInputTokens",
                "contextLength",
                "context_length",
            ],
        )
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
        let tc_num = parse_tier_token_count_value(tc_val)?;
        let token_count = tc_num.as_f64().unwrap_or(0.0) as i64;
        if token_count == 0 {
            continue;
        }
        let is_default = prop_value(entry, "isDefault") == Some(&Value::Bool(true))
            || prop_value(entry, "is_default") == Some(&Value::Bool(true))
            || prop_value(entry, "default") == Some(&Value::Bool(true));
        let name = tier_name_value(entry, token_count);
        match by_count.get_mut(&token_count) {
            Some(slot) => {
                slot.0 = name;
                slot.1 = slot.1 || is_default;
            }
            None => {
                order.push(token_count);
                by_count.insert(token_count, (name, is_default));
            }
        }
    }
    order.sort_unstable();
    let out = order
        .into_iter()
        .map(|tc| {
            let (name, is_default) = by_count.get(&tc).cloned().unwrap_or_default();
            tier_obj(name, tc, is_default)
        })
        .collect();
    Ok(Value::Array(out))
}

/// JSON.stringify semantics for `undefined`: dropped from objects, `null`
/// inside arrays.
fn strip_undefined(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, val) in m {
                if is_undef(&val) {
                    continue;
                }
                out.insert(k, strip_undefined(val));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(
            a.into_iter()
                .map(|x| {
                    if is_undef(&x) {
                        Value::Null
                    } else {
                        strip_undefined(x)
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

fn is_cjk_unit_value(u: u16) -> bool {
    matches!(
        u,
        0x1100..=0x11ff | 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff00..=0xffef
    )
}

/// Port of `estimateQoderPromptTokens` (`open-sse/shared/qoder/contextTier.js:76`).
pub fn estimate_qoder_prompt_tokens_value(prompt: Value) -> Result<Value, String> {
    // `{ system, messages, tools } = {}` — the `undefined` marker takes the
    // default, `null` throws a destructure TypeError, primitives destructure
    // to undefined props.
    if prompt.is_null() {
        return Err("Cannot destructure property 'system' of 'null' as it is null.".to_string());
    }
    let get = |k: &str| -> Value {
        match &prompt {
            Value::Object(_) => prop_value(&prompt, k)
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
            _ => js_values::js::undefined(),
        }
    };
    let system = {
        let v = get("system");
        if js_truthy_value(&v) {
            v
        } else {
            Value::String(String::new())
        }
    };
    let messages = {
        let v = get("messages");
        if js_truthy_value(&v) {
            v
        } else {
            Value::Array(vec![])
        }
    };
    let tools = {
        let v = get("tools");
        if js_truthy_value(&v) {
            v
        } else {
            Value::Array(vec![])
        }
    };
    let mut obj = Map::new();
    obj.insert("system".to_string(), system);
    obj.insert("messages".to_string(), messages);
    obj.insert("tools".to_string(), tools);
    // `JSON.stringify` drops object properties whose value is `undefined`
    // and writes `null` for them inside arrays — the wire marker must be
    // stripped the same way before serialization.
    let text = serde_json::to_string(&strip_undefined(Value::Object(obj))).unwrap_or_default();
    // JS `.length` and the CJK regex both operate on UTF-16 code units.
    let units: Vec<u16> = text.encode_utf16().collect();
    let cjk = units.iter().filter(|&&u| is_cjk_unit_value(u)).count();
    let est = (cjk as f64 + (units.len() - cjk) as f64 / 4.0).ceil();
    Ok(js_values::js::number(est))
}

fn find_named_tier_value(tiers: &[Value], name: &str) -> Option<Value> {
    let wanted_up = name.to_uppercase();
    let wanted = RE_WS_ENGINE.replace_all(&wanted_up, "");
    // parseTierTokenCount(wanted) — reuse the port.
    let as_count = parse_tier_token_count_value(Value::String(wanted.clone().into()))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    for t in tiers {
        let t_name = prop_value(t, "name").and_then(|v| v.as_str()).unwrap_or("");
        let t_name_up = t_name.to_uppercase();
        let t_name_norm = RE_WS_ENGINE.replace_all(&t_name_up, "");
        let t_count = prop_value(t, "tokenCount")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if t_name_norm == wanted || (as_count != 0.0 && t_count == as_count) {
            return Some(t.clone());
        }
    }
    None
}

/// Port of `resolveQoderContextTier` (`open-sse/shared/qoder/contextTier.js:107`).
pub fn resolve_qoder_context_tier_value(
    model_config: Value,
    prompt: Value,
    options: Value,
) -> Result<Option<Value>, String> {
    // `options = {}` default applies only to `undefined` (the wire marker).
    // `options.preference` is not read until after the empty-tiers early
    // return, so `null` only throws when tiers exist.
    let tiers = get_qoder_context_tiers_value(model_config.clone())?;
    let Value::Array(tier_list) = &tiers else {
        return Ok(None);
    };
    if tier_list.is_empty() {
        return Ok(None);
    }
    if options.is_null() {
        return Err("Cannot read properties of null (reading 'preference')".to_string());
    }
    let options = if is_undef(&options) {
        Value::Object(Map::new())
    } else {
        options
    };

    let mode = normalize_mode(prop_value(&options, "preference"));
    let largest = tier_list.last().cloned().unwrap_or(Value::Null);
    let default_tier = tier_list
        .iter()
        .find(|t| prop_value(t, "isDefault") == Some(&Value::Bool(true)))
        .cloned()
        .unwrap_or_else(|| tier_list[0].clone());
    let estimated = estimate_qoder_prompt_tokens_value(prompt)?;
    let estimated_tokens = estimated.as_f64().unwrap_or(f64::NAN);
    // `typeof options.headroom === "number" ? ... : 0.15`
    let headroom = match prop_value(&options, "headroom") {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        _ => HEADROOM_DEFAULT_ENGINE,
    };
    let need = (estimated_tokens * (1.0 + headroom)).ceil();

    let mode_lower = mode.to_lowercase();
    let mut reason: Option<String> = None;
    let mut tier = Value::Null;
    if mode_lower == "max" {
        tier = largest.clone();
        reason = Some("forced:max".to_string());
    } else if mode_lower == "default" {
        tier = default_tier.clone();
        reason = Some("forced:default".to_string());
    } else if mode_lower != "auto"
        && let Some(named) = find_named_tier_value(tier_list, &mode)
    {
        let n_name = prop_value(&named, "name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        tier = named;
        reason = Some(format!("forced:{n_name}"));
    }
    if reason.is_none() {
        // auto path
        let current_max = parse_tier_token_count_value(
            first_nullish_value(&model_config, &["max_input_tokens", "maxInputTokens"])
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
        )?
        .as_f64()
        .unwrap_or(0.0);
        let default_count = prop_value(&default_tier, "tokenCount")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let current_limit = if current_max != 0.0 {
            current_max
        } else {
            default_count
        };
        // `need <= currentLimit` — NaN need → false → continue.
        if need <= current_limit {
            return Ok(None);
        }
        let fits = tier_list.iter().find(|t| {
            let tc = prop_value(t, "tokenCount")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            tc >= need && tc > current_limit
        });
        let chosen = fits.cloned().unwrap_or_else(|| largest.clone());
        let chosen_count = prop_value(&chosen, "tokenCount")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if chosen_count <= current_limit {
            return Ok(None);
        }
        tier = chosen;
        reason = Some(if fits.is_some() {
            "auto:fits".to_string()
        } else {
            "auto:largest".to_string()
        });
    }
    let mut out = Map::new();
    out.insert("tier".to_string(), tier);
    out.insert(
        "estimatedTokens".to_string(),
        js_values::js::number(estimated_tokens),
    );
    out.insert(
        "reason".to_string(),
        Value::String(reason.unwrap_or_default()),
    );
    Ok(Some(Value::Object(out)))
}
