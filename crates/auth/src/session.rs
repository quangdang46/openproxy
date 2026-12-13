// ----
//! Session/auth-status shaping and MiMo login session helpers.

use serde_json::{Map, Value, json};

// ---- Auth status response shaping ----

/// JS `String(v || "").trim()`: falsy (null/absent/`false`/`0`/`""`)
/// becomes `""`; strings are trimmed; other truthy scalars use
/// their JS string form.
fn trimmed(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(true)) => "true".to_string(),
        Some(_) => String::new(),
    }
}

/// JS `v || fallback` for string settings: falsy values fall back.
fn or_str<'a>(v: Option<&'a Value>, fallback: &'a str) -> &'a str {
    match v {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => fallback,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(_) => true,
    }
}

/// Response shaping (`route.js:13-48`). `oidc_configured` /
/// `saml_configured` are the JS-side `isOidcConfigured(settings)` /
/// `isSamlConfigured(settings)` verdicts.
pub fn shape_auth_status(
    settings: &Value,
    session: Option<&Value>,
    oidc_configured: bool,
    saml_configured: bool,
) -> Value {
    let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
    let auth_mode = or_str(settings.get("authMode"), "password");
    let sso_type = or_str(settings.get("ssoType"), "oidc");

    let oidc_name = trimmed(session.and_then(|s| s.get("oidcName")));
    let oidc_email = trimmed(session.and_then(|s| s.get("oidcEmail")));
    let saml_name = trimmed(session.and_then(|s| s.get("samlName")));
    let saml_email = trimmed(session.and_then(|s| s.get("samlEmail")));

    let session_saml = session.and_then(|s| s.get("saml"));
    let session_oidc = session.and_then(|s| s.get("oidc"));

    // route.js:21-26 pick first non-empty, then role labels.
    let display_name = if !saml_name.is_empty() {
        saml_name.clone()
    } else if !saml_email.is_empty() {
        saml_email.clone()
    } else if !oidc_name.is_empty() {
        oidc_name.clone()
    } else if !oidc_email.is_empty() {
        oidc_email.clone()
    } else if truthy(session_saml) {
        "SAML user".to_string()
    } else if truthy(session_oidc) {
        "OIDC user".to_string()
    } else {
        "Password user".to_string()
    };

    // route.js:28
    let login_method = if truthy(session_saml) {
        "SAML"
    } else if truthy(session_oidc) {
        "OIDC"
    } else {
        "Password"
    };

    // route.js:35,37 `(v || default).trim() || default`
    let oidc_label = {
        let t = or_str(settings.get("oidcLoginLabel"), "Sign in with OIDC").trim();
        if t.is_empty() { "Sign in with OIDC" } else { t }
    };
    let saml_label = {
        let t = or_str(settings.get("samlLoginLabel"), "Sign in with SAML SSO").trim();
        if t.is_empty() {
            "Sign in with SAML SSO"
        } else {
            t
        }
    };

    let or_null = |s: &str| -> Value {
        if s.is_empty() {
            Value::Null
        } else {
            Value::String(s.to_string())
        }
    };

    let mut m = Map::new();
    m.insert("requireLogin".into(), Value::Bool(require_login));
    m.insert("authMode".into(), Value::String(auth_mode.to_string()));
    m.insert("ssoType".into(), Value::String(sso_type.to_string()));
    m.insert("oidcConfigured".into(), Value::Bool(oidc_configured));
    m.insert(
        "oidcLoginLabel".into(),
        Value::String(oidc_label.to_string()),
    );
    m.insert("samlConfigured".into(), Value::Bool(saml_configured));
    m.insert(
        "samlLoginLabel".into(),
        Value::String(saml_label.to_string()),
    );
    m.insert(
        "hasPassword".into(),
        Value::Bool(truthy(settings.get("password"))),
    );
    m.insert("displayName".into(), Value::String(display_name));
    m.insert(
        "loginMethod".into(),
        Value::String(login_method.to_string()),
    );
    m.insert("authenticated".into(), Value::Bool(truthy(session)));
    m.insert("oidcName".into(), or_null(&oidc_name));
    m.insert("oidcEmail".into(), or_null(&oidc_email));
    m.insert("oidcLogin".into(), Value::Bool(truthy(session_oidc)));
    m.insert("samlName".into(), or_null(&saml_name));
    m.insert("samlEmail".into(), or_null(&saml_email));
    m.insert("samlLogin".into(), Value::Bool(truthy(session_saml)));
    Value::Object(m)
}

/// Catch fallback (`route.js:50-68`): fixed `"Password user"` shape.
pub fn shape_auth_status_fallback() -> Value {
    json!({
        "requireLogin": true,
        "authMode": "password",
        "ssoType": "oidc",
        "oidcConfigured": false,
        "oidcLoginLabel": "Sign in with OIDC",
        "samlConfigured": false,
        "samlLoginLabel": "Sign in with SAML SSO",
        "hasPassword": false,
        "displayName": "Password user",
        "loginMethod": "Password",
        "authenticated": false,
        "oidcName": null,
        "oidcEmail": null,
        "oidcLogin": false,
        "samlName": null,
        "samlEmail": null,
        "samlLogin": false,
    })
}

// ---- Require-login settings shaping ----

/// GET success shaping (`route.js:7-11`): `requireLogin` and
/// `tunnelDashboardAccess` default true (`!== false`); URLs fall
/// back to `""` via JS `||`.
pub fn shape_require_login(settings: &Value) -> Value {
    let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
    let tunnel_access = settings.get("tunnelDashboardAccess") != Some(&Value::Bool(false));
    let tunnel_url = settings
        .get("tunnelUrl")
        .filter(|v| !matches!(v, Value::Null | Value::Bool(false)))
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let tailscale_url = settings
        .get("tailscaleUrl")
        .filter(|v| !matches!(v, Value::Null | Value::Bool(false)))
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    json!({
        "requireLogin": require_login,
        "tunnelDashboardAccess": tunnel_access,
        "tunnelUrl": tunnel_url,
        "tailscaleUrl": tailscale_url,
    })
}

/// GET catch fallback (`route.js:13`): always
/// `{ requireLogin: true }` with status 200.
pub fn shape_require_login_fallback() -> Value {
    json!({"requireLogin": true})
}
// ---- Logout cookies/response ----

/// Extra cookies deleted after the dashboard-auth clear
/// (`route.js:8-10`).
pub const EXTRA_COOKIES_TO_DELETE: [&str; 3] = ["oidc_state", "oidc_nonce", "oidc_code_verifier"];

/// Success body (`route.js:11`).
pub fn logout_success() -> Value {
    json!({"success": true})
}

/// `Cache-Control` header for the logout response (`route.js:11`).
pub fn logout_cache_control() -> &'static str {
    "no-store"
}

// ---- Reset-password payload/response ----

/// Update payload (`route.js:8`): `{ password: null }`.
pub fn reset_password_update() -> Value {
    json!({"password": null})
}

/// Success response (`route.js:9`): `{ success: true }`. Never
/// returns the default literal (`route.js:5`).
pub fn reset_password_success() -> Value {
    json!({"success": true})
}

// ---- Web-login connection rows ----

/// Rows whose `providerSpecificData.authMethod === "web-login"`,
/// sorted by `updatedAt` descending (`new Date(updatedAt || 0)`).
/// ISO timestamps compare lexicographically; unparseable/missing
/// values sort as epoch 0 like JS `Date` NaN? No — `new Date(x)`
/// of garbage is Invalid Date and subtraction yields NaN, which
/// JS sort treats as 0; here those rows keep relative order via
/// the stable sort (epoch-0 bucket).
pub fn web_login_rows(connections: &[Value]) -> Vec<Value> {
    let mut rows: Vec<Value> = connections
        .iter()
        .filter(|c| {
            c.get("providerSpecificData")
                .and_then(|p| p.get("authMethod"))
                == Some(&Value::String("web-login".into()))
        })
        .cloned()
        .collect();
    rows.sort_by_key(|c| std::cmp::Reverse(updated_key(c)));
    rows
}

fn updated_key(c: &Value) -> String {
    c.get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The `existing` match (`route.js:61`): by email when an email is
/// present, else the single row when there is exactly one.
pub fn existing_web_login_row(rows: &[Value], email: &str) -> Option<Value> {
    if !email.is_empty() {
        rows.iter()
            .find(|c| c.get("email").and_then(Value::as_str) == Some(email))
            .cloned()
    } else if rows.len() == 1 {
        Some(rows[0].clone())
    } else {
        None
    }
}

/// Duplicate rows to delete (`route.js:77`): same email as the
/// kept row, different id; empty email deletes nothing.
pub fn duplicate_web_login_rows(rows: &[Value], kept_id: &Value, email: &str) -> Vec<Value> {
    if email.is_empty() {
        return Vec::new();
    }
    rows.iter()
        .filter(|c| {
            c.get("id") != Some(kept_id) && c.get("email").and_then(Value::as_str) == Some(email)
        })
        .cloned()
        .collect()
}

// ---- MiMo login session + shared lib helpers (combo presets, Grok build config) ----

// ---- JS-semantics helpers (self-contained; mirror src/js.rs) -------------

/// JS `undefined` inside a structured value.
fn js_undefined() -> Value {
    serde_json::json!({ "$undefined": true })
}

/// Whether a structured value was `undefined`.
fn is_undefined(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// The UTF-16 code units of a string value, plain or `$utf16` marker.
fn string_units(value: &Value) -> Option<Vec<u16>> {
    match value {
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

/// A JS string from UTF-16 code units: plain string when well-formed,
fn utf16_string(units: &[u16]) -> Value {
    match String::from_utf16(units) {
        Ok(s) => Value::String(s),
        Err(_) => serde_json::json!({ "$utf16": units }),
    }
}

/// A number received from JS inside a structured value, plain or `$num`.
fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => match o.get("$num")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}

/// A JS number inside a structured value (`$num` markers for
/// NaN/Infinity/-0, integers stay integers).
fn number(n: f64) -> Value {
    if n.is_nan() {
        serde_json::json!({ "$num": "NaN" })
    } else if n.is_infinite() {
        serde_json::json!({ "$num": if n > 0.0 { "Infinity" } else { "-Infinity" } })
    } else if n == 0.0 && n.is_sign_negative() {
        serde_json::json!({ "$num": "-0" })
    } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

/// JS `Math.round`: nearest integer, halves toward +∞, `-0` preserved.
fn math_round(x: f64) -> f64 {
    if !x.is_finite() || x == x.trunc() {
        return x;
    }
    let floor = x.floor();
    let r = if x - floor >= 0.5 { floor + 1.0 } else { floor };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}

/// JS `Number.prototype.toString()`.
fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 9007199254740992.0 {
        return (x as i64).to_string();
    }
    let json_s = serde_json::to_string(&x).unwrap_or_default();
    let (sign, json_s) = match json_s.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json_s.as_str()),
    };
    let (mantissa, exponent) = match json_s.find(['e', 'E']) {
        Some(i) => (&json_s[..i], json_s[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json_s, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all[lead..].trim_end_matches('0');
    let k = digits.len() as i64;
    let n = int.len() as i64 - lead as i64 + exponent;
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// JS value semantics over the wire representation.
// ---------------------------------------------------------------------------

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

/// JS `typeof v`.
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$undefined") {
                    return "undefined";
                }
                if o.contains_key("$map") {
                    return "object"; // Map
                }
                if o.contains_key("$set") {
                    return "object"; // Set
                }
                if o.contains_key("$date") {
                    return "object"; // Date
                }
                if o.contains_key("$num") || o.contains_key("$bigint") {
                    return "number";
                }
                if o.contains_key("$utf16") {
                    return "string";
                }
            }
            "object"
        }
    }
}

/// Member access `v?.key` / `v.key`: primitives, null and undefined yield absent.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// `v.key` where undefined properties read as `undefined` marker.
fn prop_or_undef(v: &Value, key: &str) -> Value {
    prop(v, key).cloned().unwrap_or_else(js_undefined)
}

/// The JS string a value carries (`typeof v === "string"`), plain or `$utf16`.
fn js_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => string_units(v).and_then(|u| String::from_utf16(&u).ok()),
    }
}

/// String content with lone surrogates replaced (approximation of a JS string
/// that the UTF-8 wire cannot carry exactly).
fn js_str_lossy(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => string_units(v).map(|u| String::from_utf16_lossy(&u).to_string()),
    }
}

/// JS `String(v)` / template-literal coercion.
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = as_number(v) {
                    return number_to_string(x);
                }
                if let Some(u) = string_units(v) {
                    return String::from_utf16_lossy(&u).to_string();
                }
                if o.contains_key("$bigint")
                    && let Some(b) = o.get("$bigint").and_then(Value::as_str)
                {
                    return b.to_string();
                }
                if o.contains_key("$map") {
                    return "[object Map]".to_string();
                }
                if o.contains_key("$set") {
                    return "[object Set]".to_string();
                }
                if o.contains_key("$date") {
                    return "[object Date]".to_string();
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// JS whitespace (WhiteSpace + LineTerminator) as a char check.
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `v || fallback` on truthiness, returning owned clones.
fn js_or(v: &Value, fallback: Value) -> Value {
    if js_truthy(v) { v.clone() } else { fallback }
}

/// V8 TypeError for reading a property of null/undefined.
fn type_error_read(kind: &str, prop_name: &str) -> String {
    format!("Cannot read properties of {kind} (reading '{prop_name}')")
}

fn null_kind(v: &Value) -> &'static str {
    if is_undef(v) { "undefined" } else { "null" }
}

// ---------------------------------------------------------------------------
// src/lib/comboPresets.js
// ---------------------------------------------------------------------------

/// Port of `isValidComboPresetName` (`src/lib/comboPresets.js:26`).
pub fn is_valid_combo_preset_name(name: String) -> Result<bool, String> {
    // /^[a-zA-Z0-9_.\-]+$/ — ASCII class; non-ASCII units never match.
    Ok(!name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'))
}

// ---------------------------------------------------------------------------
// src/lib/providerNormalization.js (partial — `isXaiModel`,
// `normalizeProviderSpecificData`; the `AI_PROVIDERS`-dependent exports stay JS)
// ---------------------------------------------------------------------------

/// Port of `isXaiModel` (`src/lib/providerNormalization.js:8`).
pub fn is_xai_model(model_id: String) -> Result<bool, String> {
    // `/^grok[-_]/i.test(modelId.trim())`
    let t = js_trim(&model_id);
    let b = t.as_bytes();
    Ok(b.len() >= 5 && b[..4].eq_ignore_ascii_case(b"grok") && (b[4] == b'-' || b[4] == b'_'))
}

/// `{...v}` own-enumerable spread over the wire representation.
fn js_spread(v: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    match v {
        Value::Null => {}
        Value::Object(m) => {
            if m.len() == 1 {
                // JS Map/Set/Date spread to {} — the wire markers stand for them.
                if m.contains_key("$map") || m.contains_key("$set") || m.contains_key("$date") {
                    return out;
                }
                if m.contains_key("$bytes") || m.contains_key("$buffer") {
                    // Typed arrays spread to index properties.
                    if let Some(a) = m
                        .get("$bytes")
                        .or_else(|| m.get("$buffer"))
                        .and_then(Value::as_array)
                    {
                        for (i, x) in a.iter().enumerate() {
                            out.insert(i.to_string(), x.clone());
                        }
                    }
                    return out;
                }
            }
            for (k, val) in m {
                out.insert(k.clone(), val.clone());
            }
        }
        Value::Array(a) => {
            for (i, val) in a.iter().enumerate() {
                out.insert(i.to_string(), val.clone());
            }
        }
        Value::String(s) => {
            for (i, u) in s.encode_utf16().enumerate() {
                out.insert(i.to_string(), utf16_string(&[u]));
            }
        }
        _ => {}
    }
    out
}

/// Port of `normalizeProviderSpecificData` (`src/lib/providerNormalization.js:27`).
pub fn normalize_provider_specific_data(
    provider: Value,
    body: Option<Value>,
    provider_specific_data: Option<Value>,
) -> Result<Value, String> {
    // `providerSpecificData && typeof providerSpecificData === "object" ? {...} : {}`
    let psd = provider_specific_data.unwrap_or(Value::Null);
    let psd = if is_undef(&psd) { Value::Null } else { psd };
    let mut next = if js_truthy(&psd) && js_typeof(&psd) == "object" {
        js_spread(&psd)
    } else {
        Map::new()
    };

    // `provider === "ollama-local"` — strict equality, strings only.
    if js_str(&provider).as_deref() == Some("ollama-local") {
        let body_v = body.unwrap_or(Value::Null);
        let body_v = if is_undef(&body_v) {
            json!({}) // default parameter `body = {}`
        } else {
            body_v
        };
        // `(next.baseUrl || body.baseUrl || body.baseURL || body.ollamaHostUrl || "").trim()`
        let cand = [
            prop(&Value::Object(next.clone()), "baseUrl")
                .cloned()
                .unwrap_or(Value::Null),
            prop(&body_v, "baseUrl").cloned().unwrap_or(Value::Null),
            prop(&body_v, "baseURL").cloned().unwrap_or(Value::Null),
            prop(&body_v, "ollamaHostUrl")
                .cloned()
                .unwrap_or(Value::Null),
            Value::String(String::new()),
        ];
        let mut picked: Option<&Value> = None;
        for c in &cand {
            if js_truthy(c) {
                picked = Some(c);
                break;
            }
        }
        let raw = picked.cloned().unwrap_or(Value::Null);
        // `.trim()` on a non-string throws `….trim is not a function`.
        let Some(s) = js_str(&raw) else {
            return Err("(intermediate value).trim is not a function".into());
        };
        let trimmed = js_trim(&s).to_string();
        if !trimmed.is_empty() {
            next.insert("baseUrl".into(), Value::String(trimmed));
        }
    }

    if next.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(Value::Object(next))
    }
}

// ---------------------------------------------------------------------------
// src/lib/consoleLogBuffer.js — not-wired (module state); no port.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// src/lib/grokBuildConfig.js
// ---------------------------------------------------------------------------

const GROK_MAIN_MODEL_SLOT: &str = "9router";
const GROK_BUILTIN_DEFAULT: &str = "grok-build";
const GROK_SUBAGENT_TYPES: [&str; 3] = ["general-purpose", "explore", "plan"];
const UNSET_SENTINEL: &str = "__9router_unset__";
const MODELS_SECTION: &str = "models";
const SUBAGENT_MODELS_SECTION: &str = "subagents.models";

fn model_slot(r#type: &str) -> String {
    format!("{GROK_MAIN_MODEL_SLOT}-{type}")
}

/// `tomlString(value)` = `JSON.stringify(String(value))`.
fn toml_string(value: &Value) -> String {
    js_json_quote(&js_to_string(value))
}

/// `JSON.stringify` of a JS string: `"…"` with the standard escapes.
fn js_json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `JSON.stringify(value)` for the small JSON shapes these ports emit
/// (objects, arrays, strings, numbers, booleans, null; `undefined` dropped
/// from objects and nulled in arrays).
fn js_json_stringify(v: &Value) -> Result<String, String> {
    match v {
        Value::Null => Ok("null".into()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_nan() || f.is_infinite() {
                Ok("null".into()) // JSON.stringify(NaN|±Infinity) === "null"
            } else if f == 0.0 {
                Ok("0".into()) // JSON.stringify(-0) === "0"
            } else if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
                Ok(format!("{}", f as i64))
            } else {
                Ok(number_to_string(f))
            }
        }
        Value::String(s) => Ok(js_json_quote(s)),
        Value::Array(a) => {
            let mut parts = Vec::with_capacity(a.len());
            for x in a {
                // JSON.stringify renders both null and undefined array items as null.
                if x.is_null() || is_undef(x) {
                    parts.push("null".into());
                } else {
                    parts.push(js_json_stringify(x)?);
                }
            }
            Ok(format!("[{}]", parts.join(",")))
        }
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = as_number(v) {
                    return js_json_stringify(&number(x));
                }
                if let Some(u) = string_units(v) {
                    return Ok(js_json_quote(&String::from_utf16_lossy(&u)));
                }
                if o.contains_key("$bigint") {
                    return Err("Do not know how to serialize a BigInt".into());
                }
                if o.contains_key("$map") || o.contains_key("$set") || o.contains_key("$date") {
                    return Ok("{}".into());
                }
            }
            let mut parts = Vec::new();
            for (k, val) in o {
                if is_undef(val) {
                    continue; // undefined object properties are dropped
                }
                parts.push(format!("{}:{}", js_json_quote(k), js_json_stringify(val)?));
            }
            Ok(format!("{{{}}}", parts.join(",")))
        }
    }
}

/// The JS string `toml`, or the V8 TypeError the original raises on
/// `toml.match(...)` for non-strings.
fn toml_arg(v: &Value) -> Result<String, String> {
    if let Some(s) = js_str_lossy(v) {
        return Ok(s);
    }
    let kind = null_kind(v);
    if v.is_null() || is_undef(v) {
        return Err(type_error_read(kind, "match"));
    }
    Err("toml.match is not a function".into())
}

/// Byte range of a `[section]` header + body, mirroring
/// `sectionRegExp(section)` = `^\[ESCAPED\][ \t]*\r?\n((?:(?!\[)[^\r\n]*\r?\n?)*)` /m.
///
/// Returns `(match_start, match_end, body_start, body_end)` in bytes; the
/// match spans the header line through the last body line (each body line
/// keeps its terminator). A body line "starts with `[`" ends the section.
fn find_section(toml: &str, section: &str) -> Option<(usize, usize, usize, usize)> {
    let header = format!("[{section}]");
    let bytes = toml.as_bytes();
    let mut pos = 0usize;
    while pos <= toml.len() {
        // `^` with /m: start of string or just after a JS line terminator
        // (\n, \r, \u2028 = E2 80 A8, \u2029 = E2 80 A9).
        let at_line_start = pos == 0
            || bytes[pos - 1] == b'\n'
            || bytes[pos - 1] == b'\r'
            || (pos >= 3
                && bytes[pos - 3] == 0xE2
                && bytes[pos - 2] == 0x80
                && (bytes[pos - 1] == 0xA8 || bytes[pos - 1] == 0xA9));
        if at_line_start && toml[pos..].starts_with(&header) {
            let mut p = pos + header.len();
            // `[ \t]*` then `\r?\n` — the header line must end with a newline.
            while p < toml.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
                p += 1;
            }
            if p < toml.len() && bytes[p] == b'\r' {
                p += 1;
            }
            if p >= toml.len() || bytes[p] != b'\n' {
                pos += 1;
                continue;
            }
            p += 1; // consume \n — header done, body starts here
            let body_start = p;
            // Body: lines not starting with `[`, each `[^^\r\n]*\r?\n?`.
            let mut q = p;
            loop {
                if q >= toml.len() {
                    break;
                }
                if bytes[q] == b'[' {
                    break;
                }
                // consume `[^^\r\n]*`
                while q < toml.len() && bytes[q] != b'\r' && bytes[q] != b'\n' {
                    q += 1;
                }
                if q < toml.len() && bytes[q] == b'\r' {
                    q += 1;
                }
                if q < toml.len() && bytes[q] == b'\n' {
                    q += 1;
                }
            }
            return Some((pos, q, body_start, q));
        }
        pos += 1;
    }
    None
}

/// `toml.match(sectionRegExp(section))` → `Option<(whole, body)>` strings.
fn section_match(toml: &str, section: &str) -> Option<(String, String)> {
    let (ms, me, bs, be) = find_section(toml, section)?;
    Some((toml[ms..me].to_string(), toml[bs..be].to_string()))
}

/// Line-start iterator over `body` yielding `(line_start, line_end_incl_nl)`.
fn body_lines(body: &str) -> Vec<(usize, usize)> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        let start = i;
        while i < body.len() && bytes[i] != b'\r' && bytes[i] != b'\n' {
            i += 1;
        }
        if i < body.len() && bytes[i] == b'\r' {
            i += 1;
        }
        if i < body.len() && bytes[i] == b'\n' {
            i += 1;
        }
        out.push((start, i));
        if i == start {
            break; // empty match at EOF guard
        }
    }
    out
}

/// `[ \t]*` skip helper on bytes.
fn skip_blanks(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    i
}

/// `getSectionField(toml, section, key)`:
/// `^[ \t]*KEY[ \t]*=[ \t]*"([^"]*)"` /m on the section body.
/// `[^"]` matches newlines, so the capture may span lines.
fn get_section_field(toml: &str, section: &str, key: &str) -> Option<String> {
    let (_, body) = section_match(toml, section)?;
    let b = body.as_bytes();
    for (ls, _) in body_lines(&body) {
        let mut i = skip_blanks(b, ls);
        if !body.as_bytes()[i..].starts_with(key.as_bytes()) {
            continue;
        }
        i += key.len();
        i = skip_blanks(b, i);
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        i = skip_blanks(b, i);
        if i >= b.len() || b[i] != b'"' {
            continue;
        }
        i += 1;
        let cap_start = i;
        // `[^\"]*` — any char but `"`, including newlines.
        while i < b.len() && b[i] != b'"' {
            i += 1;
        }
        if i >= b.len() {
            return None; // no closing quote → no match
        }
        return Some(body[cap_start..i].to_string());
    }
    None
}

/// `getSectionNumber(toml, section, key)`:
/// `^[ \t]*KEY[ \t]*=[ \t]*([0-9]+(?:\.[0-9]+)?)` /m → finite Number or null.
fn get_section_number(toml: &str, section: &str, key: &str) -> Option<f64> {
    let (_, body) = section_match(toml, section)?;
    let b = body.as_bytes();
    for (ls, _) in body_lines(&body) {
        let mut i = skip_blanks(b, ls);
        if !body.as_bytes()[i..].starts_with(key.as_bytes()) {
            continue;
        }
        i += key.len();
        i = skip_blanks(b, i);
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        i = skip_blanks(b, i);
        let num_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            continue;
        }
        if i < b.len() && b[i] == b'.' {
            let dot = i;
            i += 1;
            let frac_start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == frac_start {
                i = dot; // `(?:\.[0-9]+)?` didn't match — backtrack
            }
        }
        let text = &body[num_start..i];
        let v: f64 = text.parse().unwrap_or(f64::NAN);
        if v.is_finite() {
            return Some(v);
        }
        return None;
    }
    None
}

/// Find the first `[ \t]*key[ \t]*=[ \t]*"…"` field span in `body`
/// (the /m field regex used by set/deleteSectionField). Returns
/// `(start, end)` byte offsets covering leading blanks through the closing
/// quote (set) or through end-of-line (delete variant handled separately).
fn find_field_quoted(body: &str, key: &str) -> Option<(usize, usize)> {
    let b = body.as_bytes();
    for (ls, _) in body_lines(body) {
        let mut i = skip_blanks(b, ls);
        if !body.as_bytes()[i..].starts_with(key.as_bytes()) {
            continue;
        }
        i += key.len();
        i = skip_blanks(b, i);
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        i = skip_blanks(b, i);
        if i >= b.len() || b[i] != b'"' {
            continue;
        }
        i += 1;
        while i < b.len() && b[i] != b'"' {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        i += 1; // include closing quote
        return Some((ls, i));
    }
    None
}

/// `^[ \t]*key[ \t]*=[^\r\n]*\r?\n?` /m — whole field line incl. terminator.
fn find_field_line(body: &str, key: &str) -> Option<(usize, usize)> {
    let b = body.as_bytes();
    for (ls, le) in body_lines(body) {
        let mut i = skip_blanks(b, ls);
        if !body.as_bytes()[i..].starts_with(key.as_bytes()) {
            continue;
        }
        i += key.len();
        i = skip_blanks(b, i);
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        // `[^^\r\n]*` already covered by line end; `\r?\n?` covered by le.
        return Some((ls, le));
    }
    None
}

/// `.replace(/\n{3,}/g, "\n\n")`.
fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run = 0usize;
    for c in s.chars() {
        if c == '\n' {
            run += 1;
            if run <= 2 {
                out.push('\n');
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    out
}

/// `setSectionField(toml, section, key, value)`.
fn set_section_field(toml: &str, section: &str, key: &str, value: &Value) -> String {
    let line = format!("{key} = {}", toml_string(value));
    let Some((ms, me, bs, be)) = find_section(toml, section) else {
        let prefix = if !toml.is_empty() && !toml.ends_with('\n') {
            format!("{toml}\n")
        } else {
            toml.to_string()
        };
        return format!("{prefix}\n[{section}]\n{line}\n");
    };
    let body = &toml[bs..be];
    // fieldRegExp `^[ \t]*key[ \t]*=[ \t]*"[^"]*"` /m — test + first replace.
    if let Some((fs, fe)) = find_field_quoted(body, key) {
        let mut next = String::with_capacity(toml.len() + line.len());
        next.push_str(&toml[..ms]);
        next.push_str(&format!("[{section}]\n"));
        next.push_str(&body[..fs]);
        next.push_str(&line);
        next.push_str(&body[fe..]);
        next.push_str(&toml[me..]);
        return next;
    }
    // No field: prepend `line\n` to the body.
    let next_body = format!("{line}\n{body}");
    let mut next = String::with_capacity(toml.len() + line.len() + 16);
    next.push_str(&toml[..ms]);
    next.push_str(&format!("[{section}]\n{next_body}"));
    next.push_str(&toml[me..]);
    next
}

/// `deleteSectionField(toml, section, key)`.
fn delete_section_field(toml: &str, section: &str, key: &str) -> String {
    let Some((ms, me, bs, be)) = find_section(toml, section) else {
        return toml.to_string();
    };
    let body = &toml[bs..be];
    let Some((fs, fe)) = find_field_line(body, key) else {
        return toml.to_string();
    };
    let next_body = format!("{}{}", &body[..fs], &body[fe..]);
    if next_body.trim().is_empty() {
        // Remove whole section match, then collapse \n{3,}.
        let mut next = String::with_capacity(toml.len());
        next.push_str(&toml[..ms]);
        next.push_str(&toml[me..]);
        collapse_blank_lines(&next)
    } else {
        let mut next = String::with_capacity(toml.len());
        next.push_str(&toml[..ms]);
        next.push_str(&format!("[{section}]\n{next_body}"));
        next.push_str(&toml[me..]);
        next
    }
}

/// `parseModelSection(toml, slot)` → object or null.
fn parse_model_section(toml: &str, slot: &str) -> Option<Value> {
    let section = format!("model.{slot}");
    let (_, body) = section_match(toml, &section)?;
    let context_window = get_section_number(toml, &section, "context_window")
        .filter(|v| *v > 0.0)
        .map(number)
        .unwrap_or(Value::Null);
    let field = |key: &str| {
        get_section_field(toml, &section, key)
            .map(Value::String)
            .unwrap_or(Value::Null)
    };
    let mut m = Map::new();
    m.insert("model".into(), field("model"));
    m.insert("base_url".into(), field("base_url"));
    m.insert("name".into(), field("name"));
    m.insert("api_key".into(), field("api_key"));
    m.insert("api_backend".into(), field("api_backend"));
    m.insert("context_window".into(), context_window);
    m.insert("raw".into(), Value::String(body));
    Some(Value::Object(m))
}

/// `buildModelSection({slot, model, baseUrl, apiKey, contextWindow, name})`.
fn build_model_section(
    slot: &str,
    model: &Value,
    base_url: &Value,
    name: &Value,
    api_key: &Value,
    context_window: &Value,
) -> String {
    let mut lines = vec![
        format!("[model.{slot}]"),
        format!("model = {}", toml_string(model)),
        format!("base_url = {}", toml_string(base_url)),
        format!("name = {}", toml_string(name)),
        format!(
            "description = {}",
            toml_string(&Value::String("Routed via 9Router gateway".into()))
        ),
        "api_backend = \"chat_completions\"".to_string(),
    ];
    if js_truthy(api_key) {
        lines.push(format!("api_key = {}", toml_string(api_key)));
    }
    if let Some(cw) = as_number(context_window)
        && cw.is_finite()
        && cw > 0.0
    {
        lines.push(format!("context_window = {}", math_round(cw.floor())));
    }
    format!("{}\n", lines.join("\n"))
}

/// `upsertModelSection(toml, config)`.
fn upsert_model_section(
    toml: &str,
    slot: &str,
    model: &Value,
    base_url: &Value,
    name: &Value,
    api_key: &Value,
    context_window: &Value,
) -> String {
    let section_text = build_model_section(slot, model, base_url, name, api_key, context_window);
    let section_name = format!("model.{slot}");
    if let Some((ms, me, _, _)) = find_section(toml, &section_name) {
        let mut next = String::with_capacity(toml.len() + section_text.len());
        next.push_str(&toml[..ms]);
        next.push_str(&section_text);
        next.push_str(&toml[me..]);
        return next;
    }
    let prefix = if !toml.is_empty() && !toml.ends_with('\n') {
        format!("{toml}\n")
    } else {
        toml.to_string()
    };
    format!("{prefix}\n{section_text}")
}

/// `removeModelSection(toml, slot)`.
fn remove_model_section(toml: &str, slot: &str) -> String {
    let section_name = format!("model.{slot}");
    let Some((ms, me, _, _)) = find_section(toml, &section_name) else {
        return toml.to_string();
    };
    let mut next = String::with_capacity(toml.len());
    next.push_str(&toml[..ms]);
    next.push_str(&toml[me..]);
    collapse_blank_lines(&next)
}

/// `# 9router-prev-default = "…"` marker line regex, /m.
fn prev_default_marker(toml: &str) -> Option<(usize, usize, String)> {
    prev_marker(toml, "# 9router-prev-default = ")
}

/// `# 9router-prev-subagent-TYPE = "…"` marker line regex, /m.
fn prev_subagent_marker(toml: &str, r#type: &str) -> Option<(usize, usize, String)> {
    prev_marker(toml, &format!("# 9router-prev-subagent-{type} = "))
}

/// Shared marker scan: `^PREFIX"([^"]*)"[ \t]*\r?\n?` /m.
/// Returns (match_start, match_end, capture).
fn prev_marker(toml: &str, prefix: &str) -> Option<(usize, usize, String)> {
    let bytes = toml.as_bytes();
    let mut pos = 0usize;
    while pos < toml.len() {
        let at_line_start = pos == 0 || bytes[pos - 1] == b'\n';
        if at_line_start && toml[pos..].starts_with(prefix) {
            let mut p = pos + prefix.len();
            if p >= toml.len() || bytes[p] != b'"' {
                pos += 1;
                continue;
            }
            p += 1;
            let cap_start = p;
            while p < toml.len() && bytes[p] != b'"' {
                p += 1;
            }
            if p >= toml.len() {
                return None;
            }
            let capture = toml[cap_start..p].to_string();
            p += 1; // closing quote
            // `[ \t]*\r?\n?`
            while p < toml.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
                p += 1;
            }
            if p < toml.len() && bytes[p] == b'\r' {
                p += 1;
            }
            if p < toml.len() && bytes[p] == b'\n' {
                p += 1;
            }
            return Some((pos, p, capture));
        }
        pos += 1;
    }
    None
}

/// `insertMarker(toml, marker)`.
fn insert_marker(toml: &str, marker: &str) -> String {
    let main = format!("model.{GROK_MAIN_MODEL_SLOT}");
    if let Some((ms, me, _, _)) = find_section(toml, &main) {
        let mut next = String::with_capacity(toml.len() + marker.len());
        next.push_str(&toml[..ms]);
        next.push_str(marker);
        next.push_str(&toml[ms..]);
        let _ = me;
        return next;
    }
    let prefix = if !toml.is_empty() && !toml.ends_with('\n') {
        format!("{toml}\n")
    } else {
        toml.to_string()
    };
    format!("{prefix}{marker}")
}

/// `rememberPreviousDefault(toml)`.
fn remember_previous_default(toml: &str) -> String {
    if prev_default_marker(toml).is_some() {
        return toml.to_string();
    }
    let current = get_section_field(toml, MODELS_SECTION, "default");
    match current {
        None => toml.to_string(),
        Some(c) if c == GROK_MAIN_MODEL_SLOT => toml.to_string(),
        Some(c) => insert_marker(
            toml,
            &format!(
                "# 9router-prev-default = {}\n",
                toml_string(&Value::String(c))
            ),
        ),
    }
}

/// `restorePreviousDefault(toml)`.
fn restore_previous_default(toml: &str) -> String {
    let previous = prev_default_marker(toml)
        .map(|(_, _, c)| c)
        .unwrap_or_else(|| GROK_BUILTIN_DEFAULT.to_string());
    let (mut next, removed) = match prev_default_marker(toml) {
        Some((ms, me, _)) => {
            let mut s = String::with_capacity(toml.len());
            s.push_str(&toml[..ms]);
            s.push_str(&toml[me..]);
            (s, true)
        }
        None => (toml.to_string(), false),
    };
    let _ = removed;
    if get_section_field(&next, MODELS_SECTION, "default").as_deref() == Some(GROK_MAIN_MODEL_SLOT)
    {
        next = set_section_field(&next, MODELS_SECTION, "default", &Value::String(previous));
    }
    next
}

/// `rememberPreviousSubagent(toml, type)`.
fn remember_previous_subagent(toml: &str, r#type: &str) -> String {
    if prev_subagent_marker(toml, r#type).is_some() {
        return toml.to_string();
    }
    let current = get_section_field(toml, SUBAGENT_MODELS_SECTION, r#type);
    let previous = current.unwrap_or_else(|| UNSET_SENTINEL.to_string());
    insert_marker(
        toml,
        &format!(
            "# 9router-prev-subagent-{type} = {}\n",
            toml_string(&Value::String(previous))
        ),
    )
}

/// `restorePreviousSubagent(toml, type)`.
fn restore_previous_subagent(toml: &str, r#type: &str) -> String {
    let previous = prev_subagent_marker(toml, r#type)
        .map(|(_, _, c)| c)
        .unwrap_or_else(|| UNSET_SENTINEL.to_string());
    let next = match prev_subagent_marker(toml, r#type) {
        Some((ms, me, _)) => {
            let mut s = String::with_capacity(toml.len());
            s.push_str(&toml[..ms]);
            s.push_str(&toml[me..]);
            s
        }
        None => toml.to_string(),
    };
    if get_section_field(&next, SUBAGENT_MODELS_SECTION, r#type).as_deref()
        != Some(model_slot(r#type).as_str())
    {
        return next;
    }
    if previous == UNSET_SENTINEL {
        return delete_section_field(&next, SUBAGENT_MODELS_SECTION, r#type);
    }
    set_section_field(
        &next,
        SUBAGENT_MODELS_SECTION,
        r#type,
        &Value::String(previous),
    )
}

/// Port of `parseGrokBuildConfig` (`src/lib/grokBuildConfig.js:171`).
pub fn parse_grok_build_config(toml: Value) -> Result<Value, String> {
    let t = toml_arg(&toml)?;
    let mut subagent_models = Map::new();
    let mut subagent_mappings = Map::new();
    for r#type in GROK_SUBAGENT_TYPES {
        let mapping = get_section_field(&t, SUBAGENT_MODELS_SECTION, r#type);
        let slot = model_slot(r#type);
        subagent_mappings.insert(
            r#type.to_string(),
            mapping.clone().map(Value::String).unwrap_or(Value::Null),
        );
        let parsed = match &mapping {
            Some(m) if *m == slot => parse_model_section(&t, m),
            _ => None,
        };
        subagent_models.insert(r#type.to_string(), parsed.unwrap_or(Value::Null));
    }
    let mut out = Map::new();
    out.insert(
        "model".into(),
        parse_model_section(&t, GROK_MAIN_MODEL_SLOT).unwrap_or(Value::Null),
    );
    out.insert(
        "default".into(),
        get_section_field(&t, MODELS_SECTION, "default")
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    out.insert("subagentModels".into(), Value::Object(subagent_models));
    out.insert("subagentMappings".into(), Value::Object(subagent_mappings));
    Ok(Value::Object(out))
}

/// Port of `applyGrokBuildConfig` (`src/lib/grokBuildConfig.js:194`).
pub fn apply_grok_build_config(toml: Value, arg1: Value) -> Result<Value, String> {
    // JS destructures the second parameter before the body runs — a
    // null/undefined arg throws before `toml.match` is ever reached.
    // Destructure `{ baseUrl, apiKey, model, contextWindow, subagentModels }`.
    if arg1.is_null() {
        return Err("Cannot destructure property 'baseUrl' of 'object null' as it is null.".into());
    }
    if is_undef(&arg1) {
        return Err(
            "Cannot destructure property 'baseUrl' of 'undefined' as it is undefined.".into(),
        );
    }
    let t = toml_arg(&toml)?;
    let get = |key: &str| prop_or_undef(&arg1, key);
    let base_url = get("baseUrl");
    let api_key = get("apiKey");
    let model = get("model");
    let context_window = get("contextWindow");
    let subagent_models = get("subagentModels");

    let mut next = remember_previous_default(&t);
    next = upsert_model_section(
        &next,
        GROK_MAIN_MODEL_SLOT,
        &model,
        &base_url,
        &Value::String("9Router".into()),
        &api_key,
        &context_window,
    );
    next = set_section_field(
        &next,
        MODELS_SECTION,
        "default",
        &Value::String(GROK_MAIN_MODEL_SLOT.into()),
    );

    // `subagentModels && typeof subagentModels === "object"`
    if js_truthy(&subagent_models) && js_typeof(&subagent_models) == "object" {
        for r#type in GROK_SUBAGENT_TYPES {
            let slot = model_slot(r#type);
            let selected = prop(&subagent_models, r#type).cloned();
            let selected_model = selected
                .as_ref()
                .map(|s| prop_or_undef(s, "model"))
                .unwrap_or_else(js_undefined);
            if js_truthy(&selected_model) {
                next = remember_previous_subagent(&next, r#type);
                let sel_cw = selected
                    .as_ref()
                    .map(|s| prop_or_undef(s, "contextWindow"))
                    .unwrap_or_else(js_undefined);
                next = upsert_model_section(
                    &next,
                    &slot,
                    &selected_model,
                    &base_url,
                    &Value::String(format!("9Router {type}")),
                    &api_key,
                    &sel_cw,
                );
                next =
                    set_section_field(&next, SUBAGENT_MODELS_SECTION, r#type, &Value::String(slot));
            } else {
                next = restore_previous_subagent(&next, r#type);
                next = remove_model_section(&next, &slot);
            }
        }
    }
    Ok(Value::String(next))
}

/// Port of `resetGrokBuildConfig` (`src/lib/grokBuildConfig.js:234`).
pub fn reset_grok_build_config(toml: Value) -> Result<Value, String> {
    let mut next = toml_arg(&toml)?;
    for r#type in GROK_SUBAGENT_TYPES {
        next = restore_previous_subagent(&next, r#type);
        next = remove_model_section(&next, &model_slot(r#type));
    }
    next = remove_model_section(&next, GROK_MAIN_MODEL_SLOT);
    next = restore_previous_default(&next);
    Ok(Value::String(collapse_blank_lines(&next)))
}

/// Port of `getGrokSubagentSlot` (`src/lib/grokBuildConfig.js:245`).
pub fn get_grok_subagent_slot(r#type: Value) -> Result<Value, String> {
    // `GROK_SUBAGENT_TYPES.includes(type)` — SameValueZero; strings only here.
    if let Some(s) = js_str(&r#type)
        && GROK_SUBAGENT_TYPES.contains(&s.as_str())
    {
        return Ok(Value::String(model_slot(&s)));
    }
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// src/lib/mimoLoginSession.js (pure subset)
// ---------------------------------------------------------------------------

const ACCOUNT_HOST: &str = "account.xiaomi.com";
const SESSION_COOKIE: &str = "9r_mimo_login";
const SESSION_TTL_MS: f64 = 15.0 * 60.0 * 1000.0;
const DEFAULT_REGION: &str = "sgp";

fn mimo_bases() -> [(&'static str, &'static str); 5] {
    [
        ("cn", "https://mimo-server-cn.xiaomimimo.com"),
        ("sgp", "https://mimo-server-sgp.xiaomimimo.com"),
        ("ams", "https://mimo-server-ams.xiaomimimo.com"),
        ("ru", "https://mimo-server-ru.xiaomimimo.com"),
        ("in", "https://mimo-server-in.xiaomimimo.com"),
    ]
}

fn mimo_base_for(region_key: &str) -> &'static str {
    mimo_bases()
        .iter()
        .find(|(k, _)| *k == region_key)
        .map(|(_, v)| *v)
        .unwrap_or("https://mimo-server-sgp.xiaomimimo.com")
}

/// Port of `resolveMimoRegionBase` (`src/lib/mimoLoginSession.js:57`).
pub fn resolve_mimo_region_base(region: Value) -> Result<Value, String> {
    // `String(region || "").toLowerCase()`
    let raw = js_or(&region, Value::String(String::new()));
    let s = js_to_string(&raw).to_lowercase();
    Ok(Value::String(mimo_base_for(&s).to_string()))
}

/// Port of `originOf` (`src/lib/mimoLoginSession.js:68`).
pub fn origin_of(request: Value) -> Result<Value, String> {
    if request.is_null() {
        return Err(type_error_read("null", "nextUrl"));
    }
    if is_undef(&request) {
        return Err(type_error_read("undefined", "nextUrl"));
    }
    let next_url = prop(&request, "nextUrl");
    // `request.nextUrl?.protocol || (request.headers?.get?.("x-forwarded-proto") || "http")`
    // — `headers.get` is a function and never survives the wire, so the
    // fallback is always "http".
    let proto = next_url
        .and_then(|n| prop(n, "protocol"))
        .filter(|p| js_truthy(p))
        .cloned()
        .unwrap_or_else(|| Value::String("http".into()));
    // `request.headers?.get?.("host") || request.nextUrl?.host`
    let host = next_url
        .and_then(|n| prop(n, "host"))
        .filter(|h| js_truthy(h))
        .cloned()
        .unwrap_or(Value::Null);
    if js_truthy(&host) {
        // `${proto}//${host}` — template coercion.
        return Ok(Value::String(format!(
            "{}//{}",
            js_to_string(&proto),
            js_to_string(&host)
        )));
    }
    // `request.nextUrl?.origin || "http://localhost:20131"`
    Ok(next_url
        .and_then(|n| prop(n, "origin"))
        .filter(|o| js_truthy(o))
        .cloned()
        .unwrap_or_else(|| Value::String("http://localhost:20131".into())))
}

/// Port of `clearedSessionCookie` (`src/lib/mimoLoginSession.js:188`).
pub fn cleared_session_cookie() -> Result<Value, String> {
    Ok(Value::String(format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
    )))
}

/// Entries of a JS Map on the wire: `{"$map": [[k, v], ...]}` in insertion order.
fn map_entries(v: &Value) -> Option<Vec<(Value, Value)>> {
    let m = v.as_object()?;
    if m.len() != 1 {
        return None;
    }
    let arr = m.get("$map")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for pair in arr {
        if let Value::Array(kv) = pair
            && kv.len() == 2
        {
            out.push((kv[0].clone(), kv[1].clone()));
        }
    }
    Some(out)
}

fn map_values(v: &Value) -> Option<Vec<Value>> {
    map_entries(v).map(|es| es.into_iter().map(|(_, v)| v).collect())
}

/// `encodeURIComponent` — unreserved: A-Z a-z 0-9 - _ . ! ~ * ' ( ).
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// base64url (no pad) of UTF-8 bytes — `b64urlEncode` in the source.
fn b64url_encode(s: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s.as_bytes())
}

/// `b64urlDecode` — returns the UTF-8 (lossy) text or None on bad input.
fn b64url_decode(s: &str) -> Option<String> {
    use base64::Engine;
    let mut t = s.replace('-', "+").replace('_', "/");
    while !t.len().is_multiple_of(4) {
        t.push('=');
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(t.as_bytes())
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `decodeURIComponent` — percent-decodes to bytes then strict UTF-8.
fn decode_uri_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' {
            // need two hex digits after %
            if i + 2 >= b.len() {
                return None;
            }
            let h = std::str::from_utf8(&b[i + 1..i + 3]).ok()?;
            let v = u8::from_str_radix(h, 16).ok()?;
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// JS `Date.now()` in ms.
fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// `KEEP_ON_OVERFLOW` = /^(passToken|userId|cUserId|serviceToken|.*_serviceToken|.*_ph|.*_slh|deviceId)$/
fn keep_on_overflow(name: &str) -> bool {
    const EXACT: [&str; 5] = ["passToken", "userId", "cUserId", "serviceToken", "deviceId"];
    if EXACT.contains(&name) {
        return true;
    }
    // `.*_serviceToken` / `.*_ph` / `.*_slh` — `.*` excludes '\n', and the
    // whole string must match, so the prefix before the suffix has no '\n'.
    for suffix in ["_serviceToken", "_ph", "_slh"] {
        if let Some(prefix) = name.strip_suffix(suffix)
            && !prefix.contains('\n')
        {
            return true;
        }
    }
    false
}

/// Port of `encodeSessionCookie` (`src/lib/mimoLoginSession.js:112`).
pub fn encode_session_cookie(sess: Value) -> Result<Value, String> {
    // `sess.jar.values()` — TypeErrors mirror V8.
    if sess.is_null() {
        return Err(type_error_read("null", "jar"));
    }
    if is_undef(&sess) {
        return Err(type_error_read("undefined", "jar"));
    }
    let jar = prop_or_undef(&sess, "jar");
    // `sess.jar.values()` — reading `.values` on null/undefined jar is a
    // property-read TypeError; a jar without a `values` method is a
    // call TypeError.
    if jar.is_null() {
        return Err(type_error_read("null", "values"));
    }
    if is_undef(&jar) {
        return Err(type_error_read("undefined", "values"));
    }
    let Some(values) = map_values(&jar) else {
        return Err("sess.jar.values is not a function".into());
    };
    // `[...sess.jar.values()].map((c) => [c.name, c.value, c.domain, c.path])`
    let mut entries: Vec<Value> = Vec::with_capacity(values.len());
    for c in &values {
        if c.is_null() {
            return Err(type_error_read("null", "name"));
        }
        if is_undef(c) {
            return Err(type_error_read("undefined", "name"));
        }
        entries.push(Value::Array(vec![
            prop_or_undef(c, "name"),
            prop_or_undef(c, "value"),
            prop_or_undef(c, "domain"),
            prop_or_undef(c, "path"),
        ]));
    }
    // `const base = { s, r, t, p }` — key order preserved.
    let mut base = Map::new();
    base.insert("s".into(), prop_or_undef(&sess, "state"));
    base.insert("r".into(), prop_or_undef(&sess, "region"));
    base.insert("t".into(), prop_or_undef(&sess, "createdAt"));
    let proxy = prop_or_undef(&sess, "proxyUrl");
    base.insert(
        "p".into(),
        if js_truthy(&proxy) {
            proxy
        } else {
            Value::String(String::new())
        },
    );
    let mut payload_obj = base;
    payload_obj.insert("j".into(), Value::Array(entries.clone()));
    let mut payload = js_json_stringify(&Value::Object(payload_obj.clone()))?;
    // `payload.length > COOKIE_JSON_BUDGET` — JS length is UTF-16 units.
    if payload.encode_utf16().count() > 2800 {
        let kept: Vec<Value> = entries
            .iter()
            .filter(|e| {
                if let Value::Array(parts) = e {
                    keep_on_overflow(&js_to_string(&parts[0]))
                } else {
                    false
                }
            })
            .cloned()
            .collect();
        payload_obj.insert("j".into(), Value::Array(kept));
        payload = js_json_stringify(&Value::Object(payload_obj))?;
    }
    Ok(Value::String(format!("v2.{}", b64url_encode(&payload))))
}

/// Port of `decodeSessionCookie` (`src/lib/mimoLoginSession.js:123`).
pub fn decode_session_cookie(value: Value) -> Result<Value, String> {
    if !js_truthy(&value) {
        return Ok(Value::Null);
    }
    // `value.startsWith(...)` inside try — non-strings throw → catch → null.
    let Some(v) = js_str(&value) else {
        return Ok(Value::Null);
    };
    // Encoded sessions are budgeted at 2800 JSON chars on encode;
    // a far larger cookie is not one of ours. Bounding it also
    // bounds the JSON.parse below (unbounded_depth is enabled
    // workspace-wide, so a deeply nested payload would recurse).
    if v.len() > 16 * 1024 {
        return Ok(Value::Null);
    }
    let payload_text = if let Some(rest) = v.strip_prefix("v2.") {
        match b64url_decode(rest) {
            Some(t) => t,
            None => return Ok(Value::Null),
        }
    } else if let Some(rest) = v.strip_prefix("v1.") {
        match decode_uri_component(rest) {
            Some(t) => t,
            None => return Ok(Value::Null),
        }
    } else {
        return Ok(Value::Null);
    };
    // JSON.parse — serde_json is close enough for cookie payloads.
    let payload: Value = match serde_json::from_str(&payload_text) {
        Ok(v) => v,
        Err(_) => return Ok(Value::Null),
    };
    if payload.is_null() || !matches!(js_typeof(&prop_or_undef(&payload, "t")), "number") {
        return Ok(Value::Null);
    }
    let t = as_number(&prop_or_undef(&payload, "t")).unwrap_or(f64::NAN);
    // Reject future-dated sessions too: `now - t > TTL` alone lets
    // a crafted cookie with t = year 9999 live effectively forever
    // (the cookie is unsigned, oracle-shaped client state).
    if !t.is_finite() || now_ms() - t > SESSION_TTL_MS || t - now_ms() > 5.0 * 60.0 * 1000.0 {
        return Ok(Value::Null);
    }
    // Rebuild the jar Map: `jar.set(\`${name}|${domain}|${path}\`, {name, value: val, domain, path})`
    let mut jar_pairs: Vec<(String, Value)> = Vec::new();
    let j = prop(&payload, "j").cloned().unwrap_or(Value::Null);
    if let Value::Array(items) = j {
        for raw in &items {
            let Value::Array(parts) = raw else { continue };
            if parts.len() < 4 {
                continue;
            }
            let name = &parts[0];
            let val = &parts[1];
            let domain = &parts[2];
            let path = &parts[3];
            let key = format!(
                "{}|{}|{}",
                js_to_string(name),
                js_to_string(domain),
                js_to_string(path)
            );
            let mut cookie = Map::new();
            cookie.insert("name".into(), name.clone());
            cookie.insert("value".into(), val.clone());
            cookie.insert("domain".into(), domain.clone());
            cookie.insert("path".into(), path.clone());
            // Map.set: existing key updates value, keeps first position.
            if let Some(existing) = jar_pairs.iter_mut().find(|(k, _)| *k == key) {
                existing.1 = Value::Object(cookie);
            } else {
                jar_pairs.push((key, Value::Object(cookie)));
            }
        }
    }
    let jar_map = Value::Array(
        jar_pairs
            .into_iter()
            .map(|(k, v)| Value::Array(vec![Value::String(k), v]))
            .collect(),
    );
    // `payload.r in MIMO_BASES ? payload.r : DEFAULT_REGION`
    let r = prop_or_undef(&payload, "r");
    let r_key = js_prop_key(&r);
    let region = if mimo_bases().iter().any(|(k, _)| *k == r_key) {
        r.clone()
    } else {
        Value::String(DEFAULT_REGION.into())
    };
    // `typeof payload.p === "string" && payload.p ? payload.p : null`
    let p = prop_or_undef(&payload, "p");
    let proxy_url = if js_str(&p).is_some() && js_truthy(&p) {
        p
    } else {
        Value::Null
    };
    let mut out = Map::new();
    out.insert("state".into(), prop_or_undef(&payload, "s"));
    out.insert("region".into(), region);
    out.insert("proxyUrl".into(), proxy_url);
    out.insert("jar".into(), json!({ "$map": jar_map }));
    out.insert("status".into(), Value::String("pending".into()));
    out.insert("createdAt".into(), prop_or_undef(&payload, "t"));
    out.insert(
        "upstreamBase".into(),
        resolve_mimo_region_base(prop_or_undef(&payload, "r"))?,
    );
    Ok(Value::Object(out))
}

/// Property-key coercion for `obj[key]` / `x in obj`.
fn js_prop_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(_) => number_to_string(v.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(u) = string_units(v) {
                    return String::from_utf16_lossy(&u).to_string();
                }
                if let Some(x) = as_number(v) {
                    return number_to_string(x);
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// Port of `sessionFromRequest` (`src/lib/mimoLoginSession.js:157`).
///
/// `request.cookies?.get` and `request.headers?.get` are functions — they can
/// never cross the wire — so for every representable request the cookie read
/// yields `undefined` and the result is `decodeSessionCookie(null)` → null.
pub fn session_from_request(request: Value) -> Result<Value, String> {
    if request.is_null() {
        return Err(type_error_read("null", "cookies"));
    }
    if is_undef(&request) {
        return Err(type_error_read("undefined", "cookies"));
    }
    Ok(Value::Null)
}

/// `domainMatch(cookieDomain, host)` (`src/lib/mimoLoginSession.js:193`).
fn domain_match(cookie_domain: &Value, host: &str) -> bool {
    let d_raw = js_or(cookie_domain, Value::String(String::new()));
    let d = js_to_string(&d_raw)
        .to_lowercase()
        .strip_prefix('.')
        .map(|s| s.to_string())
        .unwrap_or_else(|| js_to_string(&d_raw).to_lowercase());
    let h = host.to_lowercase();
    h == d || h.ends_with(&format!(".{d}"))
}

/// Port of `readSessionIdentity` (`src/lib/mimoLoginSession.js:260`).
pub fn read_session_identity(sess: Value) -> Result<Value, String> {
    if sess.is_null() {
        return Err(type_error_read("null", "jar"));
    }
    if is_undef(&sess) {
        return Err(type_error_read("undefined", "jar"));
    }
    let jar = prop_or_undef(&sess, "jar");
    // `sess.jar.values()` — reading `.values` on null/undefined jar is a
    // property-read TypeError; a jar without a `values` method is a
    // call TypeError.
    if jar.is_null() {
        return Err(type_error_read("null", "values"));
    }
    if is_undef(&jar) {
        return Err(type_error_read("undefined", "values"));
    }
    let Some(values) = map_values(&jar) else {
        return Err("sess.jar.values is not a function".into());
    };
    // `pick(name)`: first cookie with c.name === name && domainMatch(c.domain, ACCOUNT_HOST)
    let pick = |name: &str| -> Value {
        for c in &values {
            if c.is_null() || is_undef(c) {
                continue; // `c.name` on null would throw — but jar entries are objects in practice
            }
            let c_name = prop_or_undef(c, "name");
            if js_str(&c_name).as_deref() == Some(name) {
                let c_domain = prop_or_undef(c, "domain");
                if domain_match(&c_domain, ACCOUNT_HOST) {
                    return prop_or_undef(c, "value");
                }
            }
        }
        Value::Null
    };
    let pass_token = pick("passToken");
    // `if (!passToken || passToken === "EXPIRED") return null`
    if !js_truthy(&pass_token) || js_str(&pass_token).as_deref() == Some("EXPIRED") {
        return Ok(Value::Null);
    }
    let mut out = Map::new();
    out.insert("passToken".into(), pass_token);
    out.insert("userId".into(), pick("userId"));
    out.insert("cUserId".into(), pick("cUserId"));
    Ok(Value::Object(out))
}

// ---------- URL rewriting ----------

/// `encodingVariants(s)` — s plus 3 rounds of encodeURIComponent.
fn encoding_variants(s: &str) -> Vec<String> {
    let mut out = vec![s.to_string()];
    let mut cur = s.to_string();
    for _ in 0..3 {
        cur = encode_uri_component(&cur);
        out.push(cur.clone());
    }
    out
}

/// JS `String.prototype.replace(searchValue, replaceValue)` with a string
/// pattern — first occurrence only.
fn js_replace_first(s: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        return format!("{to}{s}");
    }
    match s.find(from) {
        Some(i) => format!("{}{}{}", &s[..i], to, &s[i + from.len()..]),
        None => s.to_string(),
    }
}

/// JS `replaceAll` with a string pattern.
fn js_replace_all(s: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        // "".split("") edge — JS inserts `to` between every UTF-16 unit.
        let mut out = String::new();
        let mut first = true;
        for c in s.chars() {
            if !first {
                out.push_str(to);
            }
            first = false;
            out.push(c);
        }
        return out;
    }
    s.replace(from, to)
}

/// JS `split(from).join(to)` — all occurrences; empty `from` splits into
/// UTF-16 code units.
fn js_split_join(s: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut parts: Vec<String> = Vec::with_capacity(units.len());
        for u in units {
            parts.push(String::from_utf16_lossy(&[u]));
        }
        return parts.join(to);
    }
    s.replace(from, to)
}

/// `x.replace(/^https?:/, "")` — anchored protocol strip.
fn strip_protocol(s: &str) -> String {
    for proto in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(proto) {
            // regex removes only `https?:` (scheme + colon), keeping `//`.
            return format!("//{rest}");
        }
    }
    // `https?:` without slashes, e.g. "https:foo"
    if let Some(rest) = s.strip_prefix("https:") {
        return rest.to_string();
    }
    if let Some(rest) = s.strip_prefix("http:") {
        return rest.to_string();
    }
    s.to_string()
}

/// Port of `rewriteMimoBases` (`src/lib/mimoLoginSession.js:358`).
pub fn rewrite_mimo_bases(
    text: Value,
    direction: Value,
    origin: Value,
    upstream_base: Option<Value>,
) -> Result<Value, String> {
    if !js_truthy(&text) {
        return Ok(text);
    }
    let mut out = js_to_string(&text);
    let proxy_base = format!("{}/__mimo_login/mimo", js_to_string(&origin));
    let bases: Vec<String> = {
        // `[...new Set(Object.values(MIMO_BASES))]` — 5 unique urls in order.
        let mut seen = Vec::new();
        for (_, u) in mimo_bases() {
            if !seen.contains(&u.to_string()) {
                seen.push(u.to_string());
            }
        }
        seen
    };
    let to_proxy = js_str(&direction).as_deref() == Some("toProxy");
    let from_bases: Vec<String> = if to_proxy {
        bases.clone()
    } else {
        vec![proxy_base.clone()]
    };
    // `toBase = direction === "toProxy" ? proxyBase : (upstreamBase || bases[0])`
    let upstream = upstream_base.unwrap_or(Value::Null);
    let to_base_v = if to_proxy {
        Value::String(proxy_base.clone())
    } else {
        js_or(&upstream, Value::String(bases[0].clone()))
    };
    // `toBase.replace(...)` — non-string toBase throws here (both directions
    // build toVariants inside the loop).
    let Some(to_base) = js_str(&to_base_v) else {
        if to_base_v.is_null() {
            return Err(type_error_read("null", "replace"));
        }
        if is_undef(&to_base_v) {
            return Err(type_error_read("undefined", "replace"));
        }
        return Err("toBase.replace is not a function".into());
    };
    let to_base = to_base.to_string();
    for from_base in &from_bases {
        let variants = [
            from_base.clone(),
            js_replace_first(from_base, "https://", "http://"),
            strip_protocol(from_base),
            js_replace_all(from_base, "/", "\\/"),
            js_replace_all(
                &js_replace_first(from_base, "https://", "http://"),
                "/",
                "\\/",
            ),
        ];
        let to_variants = [
            to_base.clone(),
            js_replace_first(&to_base, "https://", "http://"),
            to_base.clone(),
            js_replace_all(&to_base, "/", "\\/"),
            js_replace_all(&to_base, "/", "\\/"),
        ];
        for i in 0..variants.len() {
            let from_list = encoding_variants(&variants[i]);
            let to_list = encoding_variants(&to_variants[i]);
            for j in 0..from_list.len() {
                out = js_split_join(&out, &from_list[j], &to_list[j]);
            }
        }
    }

    // account.xiaomi.com block.
    let acct_origins = [
        "https://account.xiaomi.com",
        "http://account.xiaomi.com",
        "//account.xiaomi.com",
    ];
    if to_proxy {
        let to_l = encoding_variants(&js_to_string(&origin));
        for a in acct_origins {
            let from_l = encoding_variants(a);
            for i in 0..from_l.len() {
                out = js_split_join(&out, &from_l[i], &to_l[i]);
            }
        }
    } else {
        // `origin.replace(...)` — non-string origin throws here.
        let Some(origin_s) = js_str(&origin) else {
            if origin.is_null() {
                return Err(type_error_read("null", "replace"));
            }
            if is_undef(&origin) {
                return Err(type_error_read("undefined", "replace"));
            }
            return Err("origin.replace is not a function".into());
        };
        let origin_s = origin_s.to_string();
        let to_a = encoding_variants("https://account.xiaomi.com");
        let to_a_escaped = encoding_variants("https:\\/\\/account.xiaomi.com");
        let from_l = encoding_variants(&origin_s);
        let from_l_proto = encoding_variants(&strip_protocol(&origin_s));
        let from_l_escaped = encoding_variants(&js_replace_all(&origin_s, "/", "\\/"));
        for i in 0..from_l.len() {
            out = js_split_join(&out, &from_l[i], &to_a[i]);
            out = js_split_join(&out, &from_l_proto[i], &to_a[i]);
            out = js_split_join(&out, &from_l_escaped[i], &to_a_escaped[i]);
        }
    }
    Ok(Value::String(out))
}

/// Port of `deRewriteUrl` (`src/lib/mimoLoginSession.js:415`).
pub fn de_rewrite_url(
    raw_url: Value,
    origin: Value,
    upstream_base: Option<Value>,
) -> Result<Value, String> {
    rewrite_mimo_bases(
        raw_url,
        Value::String("toUpstream".into()),
        origin,
        upstream_base,
    )
}

/// Port of `isAccountProxyPath` (`src/lib/mimoLoginSession.js:419`).
/// The TypeError V8 raises for `recv.method(...)` when `recv` lacks the method:
/// null/undefined report a missing property read, everything else "not a function".
fn js_method_type_error(v: &Value, recv: &str, method: &str) -> String {
    match v {
        Value::Null => type_error_read("null", method),
        _ if is_undef(v) => type_error_read("undefined", method),
        _ => format!("{recv}.{method} is not a function"),
    }
}

/// `typeof v === "string"` values only; anything else is a JS TypeError on the
/// method call the original makes.
fn js_string_arg(v: &Value, recv: &str, method: &str) -> Result<String, String> {
    if js_typeof(v) != "string" {
        return Err(js_method_type_error(v, recv, method));
    }
    Ok(js_str_lossy(v).unwrap_or_default())
}

pub fn is_account_proxy_path(pathname: Value) -> Result<Value, String> {
    const APP_FILES: [&str; 10] = [
        "/favicon.svg",
        "/favicon.ico",
        "/file.svg",
        "/globe.svg",
        "/next.svg",
        "/vercel.svg",
        "/window.svg",
        "/sw.js",
        "/robots.txt",
        "/manifest.webmanifest",
    ];
    const APP_PREFIXES: [&str; 11] = [
        "/_next/",
        "/api/",
        "/dashboard",
        "/v1/",
        "/v1beta/",
        "/login",
        "/landing",
        "/__mimo_login/",
        "/i18n/",
        "/icons/",
        "/providers/",
    ];
    // `APP_FILES.has(pathname)` is SameValueZero: only a string can be a member,
    // so `APP_FILES.contains` below is reached only for strings (non-strings
    // throw inside `APP_PREFIXES.some` before the result is used).
    // `APP_PREFIXES.some(p => pathname === p || pathname.startsWith(...))`:
    // for a non-string `===` is false and `.startsWith` throws on the first prefix.
    let p = js_string_arg(&pathname, "pathname", "startsWith")?;
    let matches = APP_FILES.contains(&p.as_str())
        || APP_PREFIXES.iter().any(|pre| {
            if pre.ends_with('/') {
                p == *pre || p.starts_with(pre)
            } else {
                p == *pre || p.starts_with(&format!("{pre}/"))
            }
        });
    Ok(Value::Bool(!matches))
}

/// Port of `isMimoTakeoverPath` (`src/lib/mimoLoginSession.js:425`).
pub fn is_mimo_takeover_path(pathname: Value) -> Result<Value, String> {
    let p = js_string_arg(&pathname, "pathname", "startsWith")?;
    Ok(Value::Bool(p.starts_with("/__mimo_login/mimo/")))
}

/// Port of `takeoverUpstreamPath` (`src/lib/mimoLoginSession.js:430`).
pub fn takeover_upstream_path(pathname: Value) -> Result<Value, String> {
    // `pathname.slice(...)`: strings slice by UTF-16 units; arrays fall through
    // to `Array.prototype.slice(21)` and the result is always truthy.
    if let Value::Array(a) = &pathname {
        return Ok(Value::Array(a.iter().skip(21).cloned().collect()));
    }
    let p = js_string_arg(&pathname, "pathname", "slice")?;
    // The prefix is pure ASCII, so stripping it removes exactly 21 UTF-16
    // code units.
    let sliced = p
        .strip_prefix("/__mimo_login/mimo")
        .unwrap_or("")
        .to_string();
    if sliced.is_empty() {
        Ok(Value::String("/".into()))
    } else {
        Ok(Value::String(sliced))
    }
}
