//! Credential expiry/merge/refresh-decision logic (`oauthCredentialManager.js`).
// ponytail: `withCredentialRefreshLock`/`refreshProviderCredentials` (async callback + network) stay JS.

use crate::date_parse::{
    epoch_to_iso, js_date_parse_str, js_date_parse_units, js_str_to_number, time_clip,
};
use serde_json::{Map, Value};

// ---- shared JS-semantics helpers (same conventions as sibling crates) ---------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `String(v)` / `${v}` for the JSON-representable subset (UTF-16 units).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(
                    bytes
                        .iter()
                        .map(|b| {
                            js_values::js::as_number(b)
                                .map(|n| {
                                    if !n.is_finite() {
                                        0u8
                                    } else {
                                        n.trunc().rem_euclid(256.0) as u8
                                    }
                                })
                                .unwrap_or(0)
                                .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                        .encode_utf16()
                        .collect(),
                )
            } else {
                match v {
                    Value::Array(items) => {
                        // Array#toString = join(",") — null/undefined → "".
                        let mut out = String::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            if !is_nullish(x) {
                                out.push_str(&String::from_utf16_lossy(
                                    &js_to_string_units(x).unwrap_or_default(),
                                ));
                            }
                        }
                        Some(out.encode_utf16().collect())
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "string" => Some(js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

fn js_to_string(v: &Value) -> String {
    js_to_string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                crate::date_parse::js_date_parse_str(d)
            } else {
                js_str_to_number(&js_to_string(v))
            }
        }
        "number" => js_values::js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => js_str_to_number(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "bigint" => f64::NAN,
        _ => f64::NAN,
    }
}

/// `new Date(v).getTime()` → epoch ms, NaN when invalid. BigInt throws.
fn js_date_get_time(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "number" => Ok(time_clip(js_values::js::as_number(v).unwrap_or(f64::NAN))),
        "string" => Ok(js_date_parse_units(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "undefined" => Ok(f64::NAN),
        "object" => {
            if v.is_null() {
                return Ok(0.0);
            }
            if let Some(n) = js_values::js::as_number(v) {
                return Ok(time_clip(n));
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(js_date_parse_units(&units));
            }
            if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                return Ok(if d == "Invalid" {
                    f64::NAN
                } else {
                    js_date_parse_str(d)
                });
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Cannot convert a BigInt value to a number".into());
            }
            // Other objects → ToPrimitive → string → parse (≈ always NaN).
            Ok(js_date_parse_str(&js_to_string(v)))
        }
        _ => Ok(f64::NAN),
    }
}

/// `a - b` (ToNumeric): BigInt mix throws the V8 TypeError.
fn js_sub(a: &Value, b: &Value) -> Result<f64, String> {
    if js_typeof(a) == "bigint" || js_typeof(b) == "bigint" {
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(js_to_number(a) - js_to_number(b))
}

/// `a * b` where `b` is the numeric literal used by this module (`* 1000`).
fn js_mul_num(v: &Value, n: f64) -> Result<f64, String> {
    if js_typeof(v) == "bigint" {
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(js_to_number(v) * n)
}

/// Does this operand's ToPrimitive yield a String (→ `+` concatenates)?
fn add_side_is_string(v: &Value) -> bool {
    match js_typeof(v) {
        "string" => true,
        "object" => !v.is_null() && js_values::js::as_number(v).is_none(),
        _ => false,
    }
}

/// Render a numeric-side primitive for `+` string concat.
fn number_prim_string(v: &Value) -> String {
    match js_typeof(v) {
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        }
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                "1".into()
            } else {
                "0".into()
            }
        }
        "undefined" => "NaN".into(),
        "object" => {
            if v.is_null() {
                "0".into()
            } else {
                js_to_string(v)
            }
        }
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// `a + b`: string concat when either ToPrimitive is a string; BigInt mix throws.
fn js_add(a: &Value, b: &Value) -> Result<Value, String> {
    if js_typeof(a) == "bigint" || js_typeof(b) == "bigint" {
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    if add_side_is_string(a) || add_side_is_string(b) {
        let sa = if add_side_is_string(a) {
            js_to_string(a)
        } else {
            number_prim_string(a)
        };
        let sb = if add_side_is_string(b) {
            js_to_string(b)
        } else {
            number_prim_string(b)
        };
        return Ok(Value::String(format!("{sa}{sb}")));
    }
    Ok(js_values::js::number(js_to_number(a) + js_to_number(b)))
}

/// Strict `===` between a value and a string literal (UTF-16 unit compare).
fn strict_str_eq(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string"
        && js_values::js::string_units(v) == Some(s.encode_utf16().collect::<Vec<u16>>())
}

// ---- PROVIDER_OAUTH / tokenRefresh snapshots ------------------------------------

/// `CODEX_MAX_REFRESH_AGE_MS` = `PROVIDER_OAUTH["codex"].maxRefreshAgeMs`.
const CODEX_MAX_REFRESH_AGE_MS: f64 = 691200000.0;

/// `REFRESH_LEAD_MS` snapshot (providers with `oauth.refreshLeadMs`), same
/// table as `rust/token-refresh`.
const REFRESH_LEAD_MS: &[(&str, f64)] = &[
    ("antigravity", 300000.0),
    ("claude", 14400000.0),
    ("codex", 600000.0),
    ("grok-cli", 300000.0),
    ("iflow", 86400000.0),
    ("kimi", 300000.0),
    ("minimax-code", 600000.0),
    ("minimax-code-global", 600000.0),
];

/// Own property names of `Object.prototype` — `TABLE[key]` resolves to a
/// truthy inherited member for plain-object tables.
const OBJECT_PROTO_MEMBERS: &[&str] = &[
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "__proto__",
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
];

/// `PROVIDER_OAUTH[provider]?.maxRefreshAgeMs` — only codex declares one.
fn provider_max_refresh_age(provider: &Value) -> Option<f64> {
    let key = js_to_string(provider);
    if key == "codex" {
        Some(CODEX_MAX_REFRESH_AGE_MS)
    } else {
        None
    }
}

/// `PROVIDER_OAUTH[provider]?.trackRefreshAt` — only codex declares one.
fn provider_track_refresh_at(provider: &Value) -> bool {
    js_to_string(provider) == "codex"
}

/// `getRefreshLeadMs(provider)` as a number: table hit → ms, `Object.prototype`
/// member → the inherited value (ToNumber → NaN in every comparison here),
/// miss → `TOKEN_EXPIRY_BUFFER_MS` = 300000. `kimi-coding` aliases `kimi`.
fn refresh_lead_ms(provider: &Value) -> f64 {
    let lookup = |key: &str| -> Option<f64> {
        for (id, ms) in REFRESH_LEAD_MS {
            if *id == key {
                return Some(*ms);
            }
        }
        if OBJECT_PROTO_MEMBERS.contains(&key) {
            return Some(f64::NAN);
        }
        None
    };
    let key = js_to_string(provider);
    if let Some(v) = lookup(&key) {
        return v;
    }
    if js_typeof(provider) == "string"
        && js_values::js::string_units(provider)
            .is_some_and(|u| u == "kimi-coding".encode_utf16().collect::<Vec<u16>>())
        && let Some(v) = lookup("kimi")
    {
        return v;
    }
    300000.0
}

// ---- credential field readers ---------------------------------------------------

/// `parseTimeMs(value)` → epoch ms as a JS number, or `null`.
fn parse_time_ms(v: &Value) -> Result<Value, String> {
    if is_undef(v) || v.is_null() {
        return Ok(Value::Null);
    }
    if js_typeof(v) == "string" && js_values::js::string_units(v).is_some_and(|u| u.is_empty()) {
        return Ok(Value::Null);
    }
    if js_typeof(v) == "number" {
        let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
        return Ok(js_values::js::number(if n < 1e12 { n * 1000.0 } else { n }));
    }
    let parsed = js_date_get_time(v)?;
    Ok(if parsed.is_finite() {
        js_values::js::number(parsed)
    } else {
        Value::Null
    })
}

fn cred_prop<'a>(credentials: &'a Value, key: &str) -> Option<&'a Value> {
    safe_prop(credentials, key)
}

/// `credentials?.expiresAt ?? credentials?.tokenExpiresAt` → parseTimeMs.
fn credential_expiry(credentials: &Value) -> Result<Value, String> {
    let first = cred_prop(credentials, "expiresAt");
    let v = match first {
        Some(v) if !is_nullish(v) => v,
        _ => match cred_prop(credentials, "tokenExpiresAt") {
            Some(v) => v,
            None => return parse_time_ms(&js_values::js::undefined()),
        },
    };
    parse_time_ms(v)
}

/// `credentials?.lastRefreshAt ?? credentials?.lastRefresh ??
///  credentials?.providerSpecificData?.lastRefreshAt` → parseTimeMs.
fn credential_last_refresh(credentials: &Value) -> Result<Value, String> {
    for key in ["lastRefreshAt", "lastRefresh"] {
        if let Some(v) = cred_prop(credentials, key)
            && !is_nullish(v)
        {
            return parse_time_ms(v);
        }
    }
    let psd = cred_prop(credentials, "providerSpecificData");
    let inner = psd.and_then(|p| safe_prop(p, "lastRefreshAt"));
    match inner {
        Some(v) if !is_nullish(v) => parse_time_ms(v),
        _ => parse_time_ms(&js_values::js::undefined()),
    }
}

/// Resolve a defaulted `nowMs = Date.now()` argument.
fn resolve_now(now_ms: &Option<Value>) -> Value {
    match now_ms {
        Some(v) if !is_undef(v) => v.clone(),
        _ => js_values::js::number(crate::date_parse::now_ms_pub()),
    }
}

// ---- exports ---------------------------------------------------------------------

/// Port of `getCredentialExpiryMs` (`oauthCredentialManager.js:28`).
pub fn get_credential_expiry_ms(
    credentials: serde_json::Value,
) -> Result<serde_json::Value, String> {
    credential_expiry(&credentials)
}

/// Port of `getCredentialLastRefreshMs` (`oauthCredentialManager.js:32`).
pub fn get_credential_last_refresh_ms(
    credentials: serde_json::Value,
) -> Result<serde_json::Value, String> {
    credential_last_refresh(&credentials)
}

/// Port of `isCodexRefreshStale` (`oauthCredentialManager.js:40`).
pub fn is_codex_refresh_stale(
    credentials: serde_json::Value,
    now_ms: Option<serde_json::Value>,
    max_age_ms: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let now = resolve_now(&now_ms);
    let max_age = match max_age_ms {
        Some(v) if !is_undef(&v) => v,
        _ => js_values::js::number(CODEX_MAX_REFRESH_AGE_MS),
    };
    let last_refresh = credential_last_refresh(&credentials)?;
    // `!lastRefreshMs` — null and falsy numbers (0, -0, NaN) are stale.
    if !js_truthy(&last_refresh) {
        return Ok(Value::Bool(true));
    }
    let diff = js_sub(&now, &last_refresh)?;
    Ok(Value::Bool(diff >= js_to_number(&max_age)))
}

/// Port of `shouldRefreshCredentials` (`oauthCredentialManager.js:45`).
pub fn should_refresh_credentials(
    provider: serde_json::Value,
    credentials: serde_json::Value,
    now_ms: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&credentials) {
        return Ok(Value::Bool(false));
    }
    let now = resolve_now(&now_ms);

    let expires_at = credential_expiry(&credentials)?;
    if !expires_at.is_null() {
        let diff = js_sub(&expires_at, &now)?;
        if diff < refresh_lead_ms(&provider) {
            return Ok(Value::Bool(true));
        }
    }

    if let Some(max_age) = provider_max_refresh_age(&provider)
        && js_truthy(cred_prop(&credentials, "refreshToken").unwrap_or(&Value::Null))
    {
        // `isCodexRefreshStale(credentials, nowMs, maxAgeMs)`.
        let last_refresh = credential_last_refresh(&credentials)?;
        if !js_truthy(&last_refresh) {
            return Ok(Value::Bool(true));
        }
        let diff = js_sub(&now, &last_refresh)?;
        if diff >= max_age {
            return Ok(Value::Bool(true));
        }
    }

    Ok(Value::Bool(false))
}

// ---- object spread helpers ---------------------------------------------------------

/// JS own-key enumeration order: canonical array-index keys ascending first,
/// then remaining string keys in insertion order.
fn js_key_order<'a>(keys: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut index_keys: Vec<(u32, String)> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for k in keys {
        let canonical = k
            .parse::<u32>()
            .ok()
            .filter(|n| *n != u32::MAX && n.to_string() == *k);
        match canonical {
            Some(n) => index_keys.push((n, k.clone())),
            None => rest.push(k.clone()),
        }
    }
    index_keys.sort_by_key(|(n, _)| *n);
    index_keys.into_iter().map(|(_, k)| k).chain(rest).collect()
}

/// `{...source}` own-enumerable string-keyed properties in JS order.
fn spread_entries(source: &Value) -> Vec<(String, Value)> {
    match js_typeof(source) {
        "object" => {
            if source.is_null() {
                return Vec::new();
            }
            if let Value::Object(o) = source {
                let order = js_key_order(o.keys());
                return order
                    .into_iter()
                    .filter_map(|k| o.get(&k).map(|v| (k, v.clone())))
                    .collect();
            }
            if let Value::Array(items) = source {
                return items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v.clone()))
                    .collect();
            }
            // $date/$map/$set/$bytes/$buffer: no own enumerable props.
            Vec::new()
        }
        "string" => js_values::js::string_units(source)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, u)| (i.to_string(), js_values::js::utf16_string(&[*u])))
            .collect(),
        _ => Vec::new(),
    }
}

/// `{...a, ...b}` — `a`'s keys keep their position; `b` overwrites values.
fn spread_merge(a: &Value, b: &Value) -> Value {
    let mut out = Map::new();
    for (k, v) in spread_entries(a) {
        out.insert(k, v);
    }
    for (k, v) in spread_entries(b) {
        out.insert(k, v);
    }
    Value::Object(out)
}

/// Port of `mergeProviderSpecificData` (`oauthCredentialManager.js:62`).
pub fn merge_provider_specific_data(
    existing: serde_json::Value,
    next: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&next) || js_typeof(&next) != "object" {
        return Ok(existing);
    }
    let base = if js_truthy(&existing) {
        existing
    } else {
        Value::Object(Map::new())
    };
    Ok(spread_merge(&base, &next))
}

/// `toExpiresAt(expiresIn, nowMs)` → ISO string or null.
fn to_expires_at(expires_in: &Value, now_ms: &Value) -> Result<Value, String> {
    if !js_truthy(expires_in) {
        return Ok(Value::Null);
    }
    let product = js_mul_num(expires_in, 1000.0)?;
    let sum = js_add(now_ms, &js_values::js::number(product))?;
    let ms = js_date_get_time(&sum)?;
    Ok(Value::String(epoch_to_iso(ms)?))
}

/// Port of `mergeRefreshedCredentials` (`oauthCredentialManager.js:70`).
pub fn merge_refreshed_credentials(
    provider: serde_json::Value,
    current_credentials: serde_json::Value,
    refreshed_credentials: serde_json::Value,
    now_ms: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&refreshed_credentials) {
        return Ok(Value::Null);
    }
    // `isUnrecoverableRefreshError(refreshedCredentials)` → return it as-is.
    if js_typeof(&refreshed_credentials) == "object"
        && safe_prop(&refreshed_credentials, "error").is_some_and(|e| {
            [
                "unrecoverable_refresh_error",
                "refresh_token_reused",
                "invalid_request",
                "invalid_grant",
            ]
            .iter()
            .any(|s| strict_str_eq(e, s))
        })
    {
        return Ok(refreshed_credentials);
    }

    let now = resolve_now(&now_ms);
    let mut next = Map::new();
    let now_iso = epoch_to_iso(js_date_get_time(&now)?)?;

    let r = &refreshed_credentials;
    let c = &current_credentials;

    for key in ["accessToken", "apiKey", "token"] {
        if let Some(v) = safe_prop(r, key)
            && js_truthy(v)
        {
            next.insert(key.to_string(), v.clone());
        }
    }

    // `refreshed.refreshToken ?? current?.refreshToken` then truthy check.
    for key in ["refreshToken", "idToken"] {
        let picked = match safe_prop(r, key) {
            Some(v) if !is_nullish(v) => Some(v.clone()),
            _ => safe_prop(c, key).cloned(),
        };
        if let Some(v) = picked
            && js_truthy(&v)
        {
            next.insert(key.to_string(), v);
        }
    }

    if let Some(v) = safe_prop(r, "expiresIn")
        && js_truthy(v)
    {
        next.insert("expiresIn".to_string(), v.clone());
        next.insert("expiresAt".to_string(), to_expires_at(v, &now)?);
    } else if let Some(v) = safe_prop(r, "expiresAt")
        && js_truthy(v)
    {
        next.insert("expiresAt".to_string(), v.clone());
    }

    if let Some(v) = safe_prop(r, "projectId")
        && js_truthy(v)
    {
        next.insert("projectId".to_string(), v.clone());
    }

    if let Some(v) = safe_prop(r, "providerSpecificData")
        && js_truthy(v)
    {
        let existing = safe_prop(c, "providerSpecificData")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let merged = merge_provider_specific_data(existing, v.clone())?;
        next.insert("providerSpecificData".to_string(), merged);
    }

    for key in ["copilotToken", "copilotTokenExpiresAt"] {
        if let Some(v) = safe_prop(r, key)
            && js_truthy(v)
        {
            next.insert(key.to_string(), v.clone());
        }
    }

    // `trackRefreshAt || next.accessToken || ... || next.copilotToken`.
    let stamped = provider_track_refresh_at(&provider)
        || [
            "accessToken",
            "apiKey",
            "token",
            "refreshToken",
            "copilotToken",
        ]
        .iter()
        .any(|k| next.get(*k).is_some_and(js_truthy));
    if stamped {
        let last = match safe_prop(r, "lastRefreshAt") {
            Some(v) if js_truthy(v) => v.clone(),
            _ => Value::String(now_iso),
        };
        next.insert("lastRefreshAt".to_string(), last);
    }

    Ok(Value::Object(next))
}
