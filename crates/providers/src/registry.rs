#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

// ---- shared.js beta flags -----------------------------------------------------

/// `ANTHROPIC_BETA_BASE` (`shared.js:57`) — redact-thinking is filtered
/// out by `select_anthropic_beta` when the client asked for summarized
/// thinking.
const ANTHROPIC_BETA_BASE: [&str; 9] = [
    "claude-code-20250219",
    "oauth-2025-04-20",
    "interleaved-thinking-2025-05-14",
    "context-management-2025-06-27",
    "prompt-caching-scope-2026-01-05",
    "structured-outputs-2025-12-15",
    "fast-mode-2026-02-01",
    "redact-thinking-2026-02-12",
    "token-efficient-tools-2026-03-28",
];
const ANTHROPIC_BETA_HEAVY_AGENT: [&str; 2] = ["advanced-tool-use-2025-11-20", "effort-2025-11-24"];
const ANTHROPIC_BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";

/// Port of `wantsThinkingSummaries` (`shared.js:74`):
/// `body?.thinking?.display === "summarized"`.
pub fn wants_thinking_summaries(body: &Value) -> bool {
    body.get("thinking")
        .and_then(|t| t.get("display"))
        .and_then(Value::as_str)
        == Some("summarized")
}

/// Port of `selectAnthropicBeta` (`shared.js:78`).
///
/// `model`/`body` map the JS `= ""` / `= null` defaults: `None` is
/// `undefined`. `/^claude-(opus|sonnet)/` is a case-sensitive prefix
/// check on the already-string model.
pub fn select_anthropic_beta(model: Option<&str>, body: Option<&Value>) -> String {
    let wants = body.is_some_and(wants_thinking_summaries);
    let model = model.unwrap_or("");
    let mut flags: Vec<&str> = ANTHROPIC_BETA_BASE
        .iter()
        .copied()
        .filter(|flag| *flag != ANTHROPIC_BETA_REDACT_THINKING || !wants)
        .collect();
    if model.starts_with("claude-opus") || model.starts_with("claude-sonnet") {
        flags.extend(ANTHROPIC_BETA_HEAVY_AGENT);
    }
    flags.join(",")
}

// ---- schema.js resolveProvider -----------------------------------------------

/// `envMs("FETCH_CONNECT_TIMEOUT_MS", 60 * 1000)`
/// (`runtimeConfig.js:35,64`): `parseInt(raw, 10)` kept when finite and
/// > 0, else the default.
fn fetch_connect_timeout_ms() -> i64 {
    const DEFAULT: i64 = 60 * 1000;
    let Ok(raw) = std::env::var("FETCH_CONNECT_TIMEOUT_MS") else {
        return DEFAULT;
    };
    if raw.is_empty() {
        return DEFAULT;
    }
    // JS parseInt: optional whitespace/sign, then decimal digits prefix.
    let t = raw.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1i64, t.strip_prefix('+').unwrap_or(t)),
    };
    let digit_len = digits.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len == 0 {
        return DEFAULT;
    }
    let n: i64 = digits[..digit_len].parse().unwrap_or(i64::MAX);
    let n = n.saturating_mul(sign);
    if n > 0 { n } else { DEFAULT }
}

/// `PROVIDER_DEFAULTS` (`schema.js:52`). `retry` is
/// `DEFAULT_RETRY_CONFIG` (`runtimeConfig.js:128`); `timeoutMs` is the
/// env-dependent constant above.
fn provider_defaults() -> Value {
    json!({
        "baseUrl": "",
        "format": "openai",
        "headers": {},
        "auth": { "header": "Authorization", "scheme": "bearer", "source": ["accessToken", "apiKey"] },
        "forceStream": false,
        "urlSuffix": "",
        "quirks": {},
        "passthroughModels": false,
        "retry": {
            "429": { "attempts": 0, "delayMs": 0 },
            "502": { "attempts": 3, "delayMs": 3000 },
            "503": { "attempts": 3, "delayMs": 2000 },
            "504": { "attempts": 2, "delayMs": 3000 }
        },
        "timeoutMs": fetch_connect_timeout_ms(),
        "executor": "default"
    })
}

/// Canonical array-index key → Some(index): JS own-key ordering puts
/// integer indices ("0".."4294967294", no leading zeros) before string
/// keys.
fn canonical_index(key: &str) -> Option<u64> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    (n < 4_294_967_295).then_some(n)
}

/// Own enumerable string-keyed props of an object value in JS own-key
/// order (canonical indices ascending, then insertion order).
fn ordered_entries(o: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut idx: Vec<(String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in o {
        if canonical_index(k).is_some() {
            idx.push((k.clone(), v.clone()));
        } else {
            rest.push((k.clone(), v.clone()));
        }
    }
    idx.sort_by_key(|(k, _)| canonical_index(k).unwrap_or(u64::MAX));
    idx.extend(rest);
    idx
}

/// `{...v}` spread pairs over plain JSON. `undefined`/`null`/number/
/// bool contribute nothing; objects contribute own-key-ordered props;
/// arrays contribute index props; strings contribute per-UTF-16-unit
/// index props (JS string exotic-object indices).
fn spread_pairs(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Null => Vec::new(),
        Value::Bool(_) | Value::Number(_) => Vec::new(),
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), Value::String(String::from_utf16_lossy(&[u]))))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x.clone()))
            .collect(),
        Value::Object(o) => {
            // `{"$undefined":true}` is the JS undefined marker — spreads
            // to nothing, like the scaffold's `js::is_undefined` check.
            if o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)) {
                return Vec::new();
            }
            ordered_entries(o)
        }
    }
}

/// Shallow `{...defaults, ...transport}` for the named sub-objects
/// (headers/auth/quirks/retry), where each side may be any JSON value.
fn merge_sub_object(defaults: &Value, transport: Option<&Value>) -> Value {
    let mut pairs = spread_pairs(defaults);
    if let Some(t) = transport {
        for (k, v) in spread_pairs(t) {
            if let Some(slot) = pairs.iter_mut().find(|(ek, _)| ek == &k) {
                slot.1 = v;
            } else {
                pairs.push((k, v));
            }
        }
    }
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert(k, v);
    }
    Value::Object(map)
}

fn get_path<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    // Property access on primitives boxes; only objects yield values.
    v.as_object().and_then(|o| o.get(key))
}

/// JS falsy check over plain JSON: null, false, 0/-0, "", plus the
/// `{"$undefined":true}` wire marker (kept for recorded-corpus parity).
fn js_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f == 0.0),
        Value::String(s) => s.is_empty(),
        Value::Object(o) => o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)),
        Value::Array(_) => false,
    }
}

/// Port of `resolveProvider` (`schema.js:73`):
/// `const transport = (entry && entry.transport) || {}` then
/// `{...PROVIDER_DEFAULTS, ...transport, headers, auth, quirks, retry}`
/// where the four sub-objects are themselves shallow merges over the
/// defaults.
pub fn resolve_provider(entry: &Value) -> Value {
    // `entry && entry.transport`: falsy entry or falsy transport -> {}.
    let empty = Value::Null;
    let transport: &Value = if js_falsy(entry) {
        &empty
    } else {
        match get_path(entry, "transport") {
            Some(t) if !js_falsy(t) => t,
            _ => &empty,
        }
    };

    // {...PROVIDER_DEFAULTS, ...transport}
    let mut pairs: Vec<(String, Value)> = Vec::new();
    if let Some(o) = provider_defaults().as_object() {
        for (k, v) in o {
            pairs.push((k.clone(), v.clone()));
        }
    }
    for (k, v) in spread_pairs(transport) {
        if let Some(slot) = pairs.iter_mut().find(|(ek, _)| ek == &k) {
            slot.1 = v;
        } else {
            pairs.push((k, v));
        }
    }

    // Explicit sub-object merges; these keys already exist so they
    // update in place (defaults position retained).
    for key in ["headers", "auth", "quirks", "retry"] {
        let defaults_v = pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or(Value::Null);
        let merged = merge_sub_object(&defaults_v, get_path(transport, key));
        if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == key) {
            slot.1 = merged;
        } else {
            pairs.push((key.to_string(), merged));
        }
    }

    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert(k, v);
    }
    Value::Object(map)
}

// ---- ported engine section ----

// ---- shared.js -----------------------------------------------------------------

/// `ANTHROPIC_BETA_BASE_ENGINE` (`shared.js:57`) — redact-thinking is filtered out by
/// `selectAnthropicBeta` when the client asked for summarized thinking.
const ANTHROPIC_BETA_BASE_ENGINE: [&str; 9] = [
    "claude-code-20250219",
    "oauth-2025-04-20",
    "interleaved-thinking-2025-05-14",
    "context-management-2025-06-27",
    "prompt-caching-scope-2026-01-05",
    "structured-outputs-2025-12-15",
    "fast-mode-2026-02-01",
    "redact-thinking-2026-02-12",
    "token-efficient-tools-2026-03-28",
];
const ANTHROPIC_BETA_HEAVY_AGENT_ENGINE: [&str; 2] =
    ["advanced-tool-use-2025-11-20", "effort-2025-11-24"];
const ANTHROPIC_BETA_REDACT_THINKING_ENGINE: &str = "redact-thinking-2026-02-12";

/// Port of `wantsThinkingSummaries` (`shared.js:74`):
/// `body?.thinking?.display === "summarified"`.
pub fn wants_thinking_summaries_value(body: Value) -> Result<Value, String> {
    let display = body
        .get("thinking")
        .and_then(|t| t.get("display"))
        .and_then(Value::as_str);
    Ok(Value::Bool(display == Some("summarized")))
}

/// Port of `selectAnthropicBeta` (`shared.js:78`).
///
/// `model = ""` / `body = null` defaults apply only to `undefined`; both map to
/// the same observable result as the defaults here (regex on "" fails, and
/// `wantsThinkingSummaries(null)` is false), so `Option` is faithful.
pub fn select_anthropic_beta_value(
    model: Option<String>,
    body: Option<Value>,
) -> Result<Value, String> {
    let wants = body
        .map(wants_thinking_summaries_value)
        .transpose()?
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let model = model.unwrap_or_default();
    let mut flags: Vec<&str> = ANTHROPIC_BETA_BASE_ENGINE
        .iter()
        .copied()
        .filter(|flag| *flag != ANTHROPIC_BETA_REDACT_THINKING_ENGINE || !wants)
        .collect();
    // /^claude-(opus|sonnet)/ — JS RegExp.test coerces its arg with String();
    // the binding already gives us a string.
    if model.starts_with("claude-opus") || model.starts_with("claude-sonnet") {
        flags.extend(ANTHROPIC_BETA_HEAVY_AGENT_ENGINE);
    }
    Ok(Value::String(flags.join(",")))
}

// ---- schema.js -----------------------------------------------------------------

/// `envMs("FETCH_CONNECT_TIMEOUT_MS", 60 * 1000)` (`runtimeConfig.js:35,64`):
/// `parseInt(raw, 10)` kept when finite and > 0, else the default.
fn fetch_connect_timeout_ms_value() -> i64 {
    const DEFAULT_ENGINE: i64 = 60 * 1000;
    let Ok(raw) = std::env::var("FETCH_CONNECT_TIMEOUT_MS") else {
        return DEFAULT_ENGINE;
    };
    if raw.is_empty() {
        return DEFAULT_ENGINE;
    }
    // JS parseInt: optional whitespace/sign, then decimal digits prefix.
    let t = raw.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1i64, t.strip_prefix('+').unwrap_or(t)),
    };
    let digit_len = digits.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len == 0 {
        return DEFAULT_ENGINE;
    }
    let n: i64 = digits[..digit_len].parse().unwrap_or(i64::MAX);
    let n = n.saturating_mul(sign);
    if n > 0 { n } else { DEFAULT_ENGINE }
}

/// `PROVIDER_DEFAULTS` (`schema.js:52`). `retry` is `DEFAULT_RETRY_CONFIG`
/// (`runtimeConfig.js:128`); `timeoutMs` is the env-dependent constant above.
fn provider_defaults_value() -> Value {
    serde_json::json!({
        "baseUrl": "",
        "format": "openai",
        "headers": {},
        "auth": { "header": "Authorization", "scheme": "bearer", "source": ["accessToken", "apiKey"] },
        "forceStream": false,
        "urlSuffix": "",
        "quirks": {},
        "passthroughModels": false,
        "retry": {
            "429": { "attempts": 0, "delayMs": 0 },
            "502": { "attempts": 3, "delayMs": 3000 },
            "503": { "attempts": 3, "delayMs": 2000 },
            "504": { "attempts": 2, "delayMs": 3000 }
        },
        "timeoutMs": fetch_connect_timeout_ms_value(),
        "executor": "default"
    })
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get(key))
}

/// `{...v}` spread pairs. `undefined`/`null`/primitives contribute nothing;
/// strings contribute per-UTF-16-unit index props; arrays contribute index
/// props; marker objects are not real objects and contribute nothing.
fn spread_pairs_value(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Null => Vec::new(),
        Value::Object(_) => {
            if js_values::js::is_undefined(v)
                || [
                    "$utf16", "$num", "$bigint", "$date", "$bytes", "$buffer", "$map", "$set",
                ]
                .iter()
                .any(|k| marker(v, k).is_some())
            {
                return Vec::new();
            }
            // A $utf16-marked value is a real JS string.
            if let Some(units) = js_values::js::string_units(v) {
                return units
                    .iter()
                    .enumerate()
                    .map(|(i, &u)| (i.to_string(), js_values::js::utf16_string(&[u])))
                    .collect();
            }
            if let Some(bytes) = marker(v, "$bytes").and_then(Value::as_array) {
                return bytes
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        (
                            i.to_string(),
                            js_values::js::number(js_values::js::as_number(b).unwrap_or(0.0)),
                        )
                    })
                    .collect();
            }
            v.as_object().map(ordered_entries).unwrap_or_default()
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x.clone()))
            .collect(),
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), js_values::js::utf16_string(&[u])))
            .collect(),
        _ => Vec::new(),
    }
}

fn value_to_pairs(v: &Value) -> Vec<(String, Value)> {
    spread_pairs_value(v)
}

fn pairs_to_object(pairs: Vec<(String, Value)>) -> Value {
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert(k, v);
    }
    Value::Object(map)
}

/// Shallow `{...defaults, ...transport}` for the named sub-objects
/// (headers/auth/quirks/retry), where each side may be any JS value.
fn merge_sub_object_value(defaults: &Value, transport: Option<&Value>) -> Value {
    let mut pairs = value_to_pairs(defaults);
    if let Some(t) = transport {
        for (k, v) in value_to_pairs(t) {
            if let Some(slot) = pairs.iter_mut().find(|(ek, _)| ek == &k) {
                slot.1 = v;
            } else {
                pairs.push((k, v));
            }
        }
    }
    pairs_to_object(pairs)
}

fn get_path_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    // Property access on primitives boxes; only objects (and arrays, which have
    // no such keys in JSON) yield values. Marker objects are ordinary objects
    // here — JS would see the marker's own keys only via the wire, which the
    // adapter never produces for property reads.
    v.as_object().and_then(|o| o.get(key))
}

/// Port of `resolveProvider` (`schema.js:73`):
/// `const transport_ENGINE = (entry && entry.transport) || {}` then
/// `{...PROVIDER_DEFAULTS, ...transport, headers, auth, quirks, retry}` where
/// the four sub-objects are themselves shallow merges over the defaults.
pub fn resolve_provider_value(entry: Value) -> Result<Value, String> {
    // `entry && entry.transport`: falsy entry or falsy transport -> {}.
    // JS falsy: undefined, null, false, 0, -0, NaN, "". serde: null, false,
    // 0, "" — NaN cannot appear in JSON but can via $num marker; treat it as
    // truthy-check below via js_truthy-like rules on the raw value.
    let empty = Value::Null;
    let transport: &Value = if js_falsy_value(&entry) {
        &empty
    } else {
        match get_path_value(&entry, "transport") {
            Some(t) if !js_falsy_value(t) => t,
            _ => &empty,
        }
    };

    // {...PROVIDER_DEFAULTS, ...transport}
    let mut pairs: Vec<(String, Value)> = Vec::new();
    if let Some(o) = provider_defaults_value().as_object() {
        for (k, v) in o {
            pairs.push((k.clone(), v.clone()));
        }
    }
    for (k, v) in value_to_pairs(transport) {
        if let Some(slot) = pairs.iter_mut().find(|(ek, _)| ek == &k) {
            slot.1 = v;
        } else {
            pairs.push((k, v));
        }
    }

    // Explicit sub-object merges; these keys already exist so they update in
    // place (defaults position retained).
    for key in ["headers", "auth", "quirks", "retry"] {
        let defaults_v = pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or(Value::Null);
        let merged = merge_sub_object_value(&defaults_v, get_path_value(transport, key));
        if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == key) {
            slot.1 = merged;
        } else {
            pairs.push((key.to_string(), merged));
        }
    }

    Ok(pairs_to_object(pairs))
}

/// JS falsy check over a structured value: undefined($undefined marker),
/// null, false, 0, -0, NaN, "".
fn js_falsy_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f == 0.0),
        Value::String(s) => s.is_empty(),
        Value::Object(_) => {
            if js_values::js::is_undefined(v) {
                return true;
            }
            // `{"$num": "NaN"}` / `{"$num": "-0"}` markers carry non-JSON numbers.
            if let Some(n) = marker(v, "$num").and_then(Value::as_str) {
                let f: f64 = n.parse().unwrap_or(f64::NAN);
                return f == 0.0 || f.is_nan();
            }
            false
        }
        Value::Array(_) => false,
    }
}
