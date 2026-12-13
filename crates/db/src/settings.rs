//! Settings record shaping: `mergeWithDefaults` (defaults table +
//! undefined-fill with the `outboundProxyEnabled` back-compat case +
//! capacity-adapter model rewrite) and the settings-database route's
//! CLI-token header check. SQLite reads/writes stay JS-side.

use serde_json::{Map, Value};
use std::sync::OnceLock;

/// `DEFAULT_HEADROOM_URL = process.env.HEADROOM_URL || "http://localhost:8787"`
/// (`settingsRepo.js:5`) — read once at module load in JS; `OnceLock`
/// reproduces that load-time snapshot.
fn headroom_url() -> &'static str {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| {
        std::env::var("HEADROOM_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http://localhost:8787".to_string())
    })
    .as_str()
}

/// `DEFAULT_SETTINGS` (`settingsRepo.js:7-77`), key order = literal order.
/// Built as a `Map` (not `json!`) to stay under the macro recursion limit.
fn default_settings() -> Value {
    fn obj(pairs: Vec<(&str, Value)>) -> Value {
        Value::Object(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect::<Map<String, Value>>(),
        )
    }
    fn capacity_entry(enabled: bool) -> Value {
        obj(vec![
            ("enabled", Value::Bool(enabled)),
            ("roundRobin", Value::Bool(false)),
            ("models", Value::Array(Vec::new())),
        ])
    }
    obj(vec![
        ("cloudEnabled", Value::Bool(false)),
        ("tunnelEnabled", Value::Bool(false)),
        ("tunnelUrl", Value::String(String::new())),
        ("tunnelProvider", Value::String("cloudflare".into())),
        ("tailscaleEnabled", Value::Bool(false)),
        ("tailscaleUrl", Value::String(String::new())),
        ("stickyRoundRobinLimit", Value::from(3)),
        ("providerStrategies", obj(Vec::new())),
        ("quotaVisibility", obj(Vec::new())),
        ("comboStrategy", Value::String("fallback".into())),
        ("comboStickyRoundRobinLimit", Value::from(1)),
        ("comboStrategies", obj(Vec::new())),
        (
            "capacityAdapter",
            obj(vec![
                ("vision", capacity_entry(true)),
                ("pdf", capacity_entry(false)),
                ("audioInput", capacity_entry(true)),
                ("videoInput", capacity_entry(false)),
            ]),
        ),
        ("requireLogin", Value::Bool(true)),
        ("requireApiKey", Value::Bool(true)),
        ("tunnelDashboardAccess", Value::Bool(true)),
        ("authMode", Value::String("password".into())),
        ("ssoType", Value::String("oidc".into())),
        ("oidcIssuerUrl", Value::String(String::new())),
        ("oidcClientId", Value::String(String::new())),
        ("oidcClientSecret", Value::String(String::new())),
        ("oidcScopes", Value::String("openid profile email".into())),
        ("oidcLoginLabel", Value::String("Sign in with OIDC".into())),
        ("samlEntryPoint", Value::String(String::new())),
        ("samlIssuer", Value::String("urn:9router:sp".into())),
        ("samlCert", Value::String(String::new())),
        (
            "samlLoginLabel",
            Value::String("Sign in with SAML SSO".into()),
        ),
        ("samlAttributeEmail", Value::String("email".into())),
        ("samlAttributeName", Value::String("name".into())),
        ("enableObservability", Value::Bool(false)),
        ("observabilityMaxRecords", Value::from(1000)),
        ("observabilityBatchSize", Value::from(20)),
        ("observabilityFlushIntervalMs", Value::from(5000)),
        ("observabilityMaxJsonSize", Value::from(5)),
        ("outboundProxyEnabled", Value::Bool(false)),
        ("outboundProxyUrl", Value::String(String::new())),
        ("outboundNoProxy", Value::String(String::new())),
        (
            "mitmRouterBaseUrl",
            Value::String("http://localhost:20128".into()),
        ),
        ("dnsToolEnabled", obj(Vec::new())),
        ("rtkEnabled", Value::Bool(true)),
        ("headroomEnabled", Value::Bool(false)),
        ("headroomUrl", Value::String(headroom_url().to_string())),
        ("headroomCompressUserMessages", Value::Bool(false)),
        ("headroomTimeoutMs", Value::from(3000)),
        ("cavemanEnabled", Value::Bool(false)),
        ("cavemanLevel", Value::String("full".into())),
        ("ponytailEnabled", Value::Bool(false)),
        ("ponytailLevel", Value::String("full".into())),
        ("customPromptEnabled", Value::Bool(false)),
        ("customPrompt", Value::String(String::new())),
        ("pxpipeEnabled", Value::Bool(false)),
        ("pxpipeAutoInstall", Value::Bool(true)),
        ("pxpipeMinChars", Value::from(25000)),
        ("pxpipeTimeoutMs", Value::from(15000)),
        ("providerOverrides", obj(Vec::new())),
    ])
}

/// Marker object: exactly one key, the marker name.
fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof v` for the wire values JSON/markers can express.
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::is_undefined(v) {
                "undefined"
            } else if marker(v, "$num").is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if js_values::js::string_units(v).is_some() {
                "string"
            } else {
                "object"
            }
        }
    }
}

/// JS truthiness (`raw || {}`).
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(_) => match js_typeof(v) {
            "undefined" => false,
            "number" => js_values::js::as_number(v).is_some_and(|f| f != 0.0 && !f.is_nan()),
            "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
            "bigint" => marker(v, "$bigint")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "0"),
            _ => true, // plain object, Map, Set, Date, typed arrays
        },
    }
}

/// `String.prototype.trim` — JS trims Unicode White_Space plus U+FEFF
/// (which is not in Rust's `char::is_whitespace`).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

/// The own enumerable string-keyed properties object spread `{...raw}`
/// copies, in order. `raw` is already known truthy-or-`{}`.
fn spread_props(raw: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    match raw {
        Value::Object(o) => {
            if js_values::js::is_undefined(raw)
                || marker(raw, "$num").is_some()
                || marker(raw, "$bigint").is_some()
            {
                return out; // primitives: no own enumerable props
            }
            if let Some(units) = js_values::js::string_units(raw) {
                // String spread: one index per UTF-16 code unit.
                for (i, u) in units.iter().enumerate() {
                    out.push((i.to_string(), js_values::js::utf16_string(&[*u])));
                }
                return out;
            }
            if o.contains_key("$map") || o.contains_key("$set") || o.contains_key("$date") {
                return out; // Map/Set/Date have no own enumerable string props
            }
            if let Some(bytes) = marker(raw, "$bytes").or_else(|| marker(raw, "$buffer")) {
                // Uint8Array/Buffer spread: index keys, byte values.
                if let Some(arr) = bytes.as_array() {
                    for (i, b) in arr.iter().enumerate() {
                        out.push((i.to_string(), b.clone()));
                    }
                }
                return out;
            }
            // Plain object: all own keys in insertion order.
            for (k, v) in o {
                out.push((k.clone(), v.clone()));
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                out.push((i.to_string(), v.clone()));
            }
        }
        Value::String(s) => {
            for (i, u) in s.encode_utf16().enumerate() {
                out.push((i.to_string(), js_values::js::utf16_string(&[u])));
            }
        }
        _ => {}
    }
    out
}

/// `entry?.models` where `entry` is a wire value; `undefined` for
/// primitives/nullish, the `models` member otherwise.
fn entry_models(entry: &Value) -> Option<&Value> {
    match entry {
        Value::Object(o) => o.get("models"),
        _ => None,
    }
}

/// Port of `mergeWithDefaults` (`src/lib/db/repos/settingsRepo.js:79`).
///
/// `const merged = { ...DEFAULT_SETTINGS, ...(raw || {}) }`, then every
/// default key still `undefined` is filled (with the
/// `outboundProxyEnabled` back-compat special case), then
/// `capacityAdapter.*.models` entries are rewritten
/// `"oc/mimo-v2.5-free" -> "oc/mimo-v2.6-flash-free"`.
pub fn merge_with_defaults(raw: serde_json::Value) -> Result<serde_json::Value, String> {
    let defaults = default_settings();
    let mut merged: Map<String, Value> = defaults.as_object().cloned().unwrap_or_default();

    // `{ ...DEFAULT_SETTINGS, ...(raw || {}) }`
    if js_truthy(&raw) {
        for (k, v) in spread_props(&raw) {
            merged.insert(k, v); // overwrites keep the default key position
        }
    }

    // Fill keys still `undefined` (absent keys cannot occur: defaults seed them all).
    if let Some(defs) = defaults.as_object() {
        for (key, def_val) in defs {
            let still_undefined = merged.get(key).is_none_or(js_values::js::is_undefined);
            if !still_undefined {
                continue;
            }
            if key == "outboundProxyEnabled" {
                let url = merged.get("outboundProxyUrl");
                let url_is_nonempty_string = url.is_some_and(|u| match u {
                    Value::String(s) => !js_trim(s).is_empty(),
                    _ => js_values::js::string_units(u).is_some_and(|units| {
                        !js_trim(&String::from_utf16_lossy(&units)).is_empty()
                    }),
                });
                merged.insert(key.clone(), Value::Bool(url_is_nonempty_string));
            } else {
                merged.insert(key.clone(), def_val.clone());
            }
        }
    }

    // capacityAdapter model rewrite (mutates the merged copy in place,
    // matching the JS which mutates `merged.capacityAdapter`).
    if let Some(cap) = merged.get_mut("capacityAdapter") {
        let cap_is_object = js_truthy(cap) && js_typeof(cap) == "object";
        if cap_is_object {
            // Collect (key, entry) pairs first to keep borrows simple.
            let pairs: Vec<(String, Value)> = match cap {
                Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                Value::Array(a) => a
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            for (cap_key, entry) in pairs {
                let models_is_array =
                    entry_models(&entry).is_some_and(|m| matches!(m, Value::Array(_)));
                if !models_is_array {
                    continue;
                }
                let new_models: Vec<Value> = entry_models(&entry)
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|m| {
                                if m.as_str() == Some("oc/mimo-v2.5-free") {
                                    Value::String("oc/mimo-v2.6-flash-free".to_string())
                                } else {
                                    m.clone()
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // Write back into the live `cap` value.
                let target = match cap {
                    Value::Object(o) => o.get_mut(&cap_key),
                    Value::Array(a) => cap_key.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
                    _ => None,
                };
                if let Some(Value::Object(entry_obj)) = target {
                    entry_obj.insert("models".to_string(), Value::Array(new_models));
                }
            }
        }
    }

    Ok(Value::Object(merged))
}

pub mod cli_token {
    use serde_json::Value;

    /// `CLI_TOKEN_HEADER = "x-9r-cli-token"` (`route.js:7`).
    pub const CLI_TOKEN_HEADER: &str = "x-9r-cli-token";

    /// `isCliRequest(request)` (`route.js:10`): `Boolean(headers.get(...))`
    /// — any non-empty header value counts. `headers` is a
    /// `[(name, value)]` array; lookup is case-insensitive.
    pub fn is_cli_request(headers: &Value) -> bool {
        headers.as_array().is_some_and(|arr| {
            arr.iter().any(|e| {
                let pair = e.as_array();
                let (name, value) = match pair {
                    Some(a) => (
                        a.first().and_then(Value::as_str),
                        a.get(1).and_then(Value::as_str),
                    ),
                    None => (
                        e.get("name").and_then(Value::as_str),
                        e.get("value").and_then(Value::as_str),
                    ),
                };
                name.is_some_and(|n| n.eq_ignore_ascii_case(CLI_TOKEN_HEADER))
                    && value.is_some_and(|v| !v.is_empty())
            })
        })
    }
}
