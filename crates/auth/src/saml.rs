//! SAML configuration, claim picking, X.509 formatting (`lib/auth/saml.js`) + start-route URL/cookie helpers (`saml/start/route.js`).

use serde_json::{Value, json};

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = js_values::js::string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

/// A `{"$function": name}` marker — the wire shape recordings use for a JS
/// function value (same convention as `rust/embedding-providers`).
fn func_marker(name: &str) -> Value {
    json!({ "$function": name })
}

fn is_func_marker(v: &Value) -> Option<String> {
    v.as_object().and_then(|o| {
        if o.len() == 1 {
            o.get("$function")?.as_str().map(str::to_string)
        } else {
            None
        }
    })
}

fn proto_fn(name: &str) -> Value {
    func_marker(name)
}

/// Prototype members reachable through `obj[key]` on primitives and plain
/// objects. Only names that can collide with real lookups are needed; the
/// tables list the standard built-ins whose `.name` equals the key (except
/// `constructor`, whose function name is the constructor's).
fn object_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Object"),
        "toString"
        | "toLocaleString"
        | "valueOf"
        | "hasOwnProperty"
        | "isPrototypeOf"
        | "propertyIsEnumerable"
        | "__defineGetter__"
        | "__defineSetter__"
        | "__lookupGetter__"
        | "__lookupSetter__" => proto_fn(key),
        "__proto__" => json!({}),
        _ => return None,
    })
}

fn array_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Array"),
        "length" => json!(0),
        "at" | "concat" | "copyWithin" | "entries" | "every" | "fill" | "filter" | "find"
        | "findIndex" | "findLast" | "findLastIndex" | "flat" | "flatMap" | "forEach"
        | "includes" | "indexOf" | "join" | "keys" | "lastIndexOf" | "map" | "pop" | "push"
        | "reduce" | "reduceRight" | "reverse" | "shift" | "slice" | "some" | "sort" | "splice"
        | "toLocaleString" | "toReversed" | "toSorted" | "toSpliced" | "toString" | "unshift"
        | "values" | "with" | "group" | "groupToMap" => proto_fn(key),
        _ => return None,
    })
}

fn string_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("String"),
        "length" => json!(0),
        "anchor" | "at" | "big" | "blink" | "bold" | "charAt" | "charCodeAt" | "codePointAt"
        | "concat" | "endsWith" | "fixed" | "fontcolor" | "fontsize" | "includes" | "indexOf"
        | "isWellFormed" | "italics" | "lastIndexOf" | "link" | "localeCompare" | "match"
        | "matchAll" | "normalize" | "padEnd" | "padStart" | "repeat" | "replace"
        | "replaceAll" | "search" | "slice" | "small" | "split" | "strike" | "sub" | "substr"
        | "substring" | "sup" | "toLocaleLowerCase" | "toLocaleUpperCase" | "toLowerCase"
        | "toString" | "toUpperCase" | "toWellFormed" | "trim" | "trimEnd" | "trimStart"
        | "valueOf" => proto_fn(key),
        _ => return None,
    })
}

fn number_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Number"),
        "toExponential" | "toFixed" | "toLocaleString" | "toPrecision" | "toString" | "valueOf" => {
            proto_fn(key)
        }
        _ => return None,
    })
}

fn bool_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Boolean"),
        "toString" | "valueOf" => proto_fn(key),
        _ => return None,
    })
}

/// Canonical array-index check: `"0"`, `"1"`, … but not `"01"` or `"-0"`.
fn array_index(key: &str) -> Option<usize> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<usize>().ok().filter(|&i| i < u32::MAX as usize)
}

/// JS `v[key]` property read including primitive boxing and the prototype
/// chain (the subset JSON-representable inputs can reach). `undefined` own
/// values read as absent.
fn js_get(v: &Value, key: &str) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key) {
                return if is_undef(x) { None } else { Some(x.clone()) };
            }
            object_proto_get(key)
        }
        Value::Array(a) => {
            if let Some(i) = array_index(key) {
                return a.get(i).map(|x| {
                    if is_undef(x) {
                        js_values::js::undefined()
                    } else {
                        x.clone()
                    }
                });
            }
            if key == "length" {
                return Some(json!(a.len()));
            }
            array_proto_get(key)
        }
        Value::String(s) => {
            // String exotic object: canonical indices and `length` first.
            if let Some(i) = array_index(key) {
                // UTF-16 code-unit indexing, not bytes/chars.
                let units: Vec<u16> = s.encode_utf16().collect();
                return units.get(i).map(|&u| js_values::js::utf16_string(&[u]));
            }
            if key == "length" {
                return Some(json!(s.encode_utf16().count()));
            }
            string_proto_get(key)
        }
        Value::Number(_) => number_proto_get(key),
        Value::Bool(_) => bool_proto_get(key),
        _ => None,
    }
}

/// JS `String(v)` / template-literal coercion (subset: no Map/Set/Date/BigInt).
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    if let Some(name) = is_func_marker(v) {
        // V8 native-function source shape.
        return format!("function {name}() {{ [native code] }}");
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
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
                if let Some(x) = js_values::js::as_number(v) {
                    return js_values::js::number_to_string(x);
                }
                if let Some(u) = js_values::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `EXPR || ""` then `.trim()`: falsy input yields `""`; a truthy non-string
/// has no `.trim` and throws a TypeError whose message names `err_expr`.
fn trim_or_empty(v: Option<&Value>, err_expr: &str) -> Result<String, String> {
    let v = match v {
        Some(v) if !is_undef(v) && js_truthy(v) => v,
        _ => return Ok(String::new()),
    };
    match v {
        Value::String(s) => Ok(s.trim().to_string()),
        _ => Err(format!("TypeError: {err_expr}.trim is not a function")),
    }
}

/// `(value || "").trim().replace(/\/+$/, "")` — the `trimTrailingSlashes`
/// helper (`value` is its parameter name).
pub fn trim_trailing_slashes(v: Option<&Value>) -> Result<String, String> {
    Ok(trim_or_empty(v, "(value || \"\")")?
        .trim_end_matches('/')
        .to_string())
}

/// `fn (x = {})` default parameter: `undefined` (the `$undefined` marker)
/// becomes `{}`; `null` stays `null`.
fn default_empty_object(v: Value) -> Value {
    if is_undef(&v) { json!({}) } else { v }
}

// ---------------------------------------------------------------------------
// saml.js
// ---------------------------------------------------------------------------

/// Port of `formatX509Certificate` (`src/lib/auth/saml.js:9`).
pub fn format_x509_certificate(cert_str: String) -> Result<String, String> {
    if cert_str.is_empty() {
        return Ok(String::new());
    }
    // Strip PEM armor (case-insensitive), then every char outside the base64
    // alphabet. Both steps are ASCII-only so byte ops are exact.
    let armor = regex::Regex::new(r"(?i)-----BEGIN CERTIFICATE-----|-----END CERTIFICATE-----")
        .map_err(|e| e.to_string())?;
    let stripped = armor.replace_all(&cert_str, "");
    let mut clean = String::with_capacity(stripped.len());
    for c in stripped.chars() {
        if c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=' {
            clean.push(c);
        }
    }
    if clean.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for (i, chunk) in clean.as_bytes().chunks(64).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        // INFALLIBLE: `clean` only holds ASCII.
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    out.push_str("\n-----END CERTIFICATE-----");
    Ok(out)
}

/// Port of `isSamlConfigured` (`src/lib/auth/saml.js:27`).
pub fn is_saml_configured(settings: serde_json::Value) -> Result<bool, String> {
    let entry = js_get(&settings, "samlEntryPoint");
    let cert = js_get(&settings, "samlCert");
    Ok(entry.as_ref().is_some_and(js_truthy) && cert.as_ref().is_some_and(js_truthy))
}

/// Port of `getSamlRuntimeConfig` (`src/lib/auth/saml.js:39-45`).
/// Thin wrapper over `openproxy_core::lib_auth` (the single
/// implementation; this module keeps the `openproxy-auth` surface
/// the N-API bridge binds). Reads settings from the default store.
/// `get_saml_runtime_config_with_store` is the injection entry point.
pub async fn get_saml_runtime_config() -> Result<serde_json::Value, String> {
    openproxy_core::lib_auth::get_saml_runtime_config().await
}

/// `getSamlRuntimeConfig` over an injected store.
pub async fn get_saml_runtime_config_with_store(
    store: &openproxy_db::sqlite_store::SqliteStore,
) -> Result<serde_json::Value, String> {
    openproxy_core::lib_auth::get_saml_runtime_config_with_store(store).await
}

/// `getSamlRuntimeConfig` over already-read settings.
pub fn get_saml_runtime_config_from_settings(
    settings: serde_json::Value,
) -> Result<serde_json::Value, String> {
    openproxy_core::lib_auth::get_saml_runtime_config_from_settings(settings)
}

/// Port of `createSamlInstance` (`src/lib/auth/saml.js:81-96`).
/// Thin wrapper over `openproxy_core::lib_auth`: returns the SAML
/// client configuration `new SAML({...})` receives (see the core
/// docs — there is no live `@node-saml` client in Rust).
pub fn create_saml_instance(
    settings: serde_json::Value,
    origin: serde_json::Value,
) -> Result<serde_json::Value, String> {
    openproxy_core::lib_auth::create_saml_instance_value(settings, origin)
}

/// Port of `generateSamlMetadata` (`src/lib/auth/saml.js:171-176`).
/// Thin wrapper over `openproxy_core::lib_auth`: standard SAML 2.0
/// SP metadata built from the SP issuer, ACS URL and certificate.
pub fn generate_saml_metadata(
    origin: String,
    settings: serde_json::Value,
) -> Result<String, String> {
    openproxy_core::lib_auth::generate_saml_metadata_value(origin, settings)
}

/// `Array.isArray(val) ? val[0] : String(val)` — the raw picked value (may be
/// `undefined`, a number, a function marker, …), exactly as JS returns it.
fn pick_value(val: &Value) -> Value {
    if let Value::Array(a) = val {
        a.first()
            .cloned()
            .map(|x| {
                if is_undef(&x) {
                    js_values::js::undefined()
                } else {
                    x
                }
            })
            .unwrap_or_else(js_values::js::undefined)
    } else {
        Value::String(js_to_string(val))
    }
}

/// Shared claim scan for `pickSamlEmail` and the `pickSamlDisplayName`
/// fallback. `profile`/`settings` are the default-normalized values.
fn saml_pick_email(profile: &Value, settings: &Value) -> Result<Value, String> {
    if settings.is_null() {
        return Err(
            "TypeError: Cannot read properties of null (reading 'samlAttributeEmail')".into(),
        );
    }
    // 1. Configured custom attribute — `profile[customAttr]` uses the dynamic
    //    key, so prototype members are reachable.
    if let Some(attr) = js_get(settings, "samlAttributeEmail").filter(js_truthy)
        && let Some(val) = js_get(profile, &js_to_string(&attr)).filter(js_truthy)
    {
        return Ok(pick_value(&val));
    }
    // 2. Common email claims.
    const EMAIL_KEYS: [&str; 9] = [
        "email",
        "emailAddress",
        "mail",
        "nameID",
        "nameId",
        "upn",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/nameidentifier",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn",
    ];
    for key in EMAIL_KEYS {
        if let Some(val) = js_get(profile, key).filter(js_truthy) {
            return Ok(pick_value(&val));
        }
    }
    // 3. `profile.attributes` fallback.
    if let Some(attrs) = js_get(profile, "attributes").filter(js_truthy) {
        for key in EMAIL_KEYS {
            if let Some(val) = js_get(&attrs, key).filter(js_truthy) {
                return Ok(pick_value(&val));
            }
        }
    }
    Ok(Value::String(String::new()))
}

/// Port of `pickSamlEmail` (`src/lib/auth/saml.js:182`).
pub fn pick_saml_email(
    profile: serde_json::Value,
    settings: serde_json::Value,
) -> Result<Value, String> {
    let profile = default_empty_object(profile);
    if !js_truthy(&profile) {
        return Ok(Value::String(String::new()));
    }
    let settings = default_empty_object(settings);
    saml_pick_email(&profile, &settings)
}

/// Port of `pickSamlDisplayName` (`src/lib/auth/saml.js:231`).
pub fn pick_saml_display_name(
    profile: serde_json::Value,
    settings: serde_json::Value,
) -> Result<Value, String> {
    let profile = default_empty_object(profile);
    if !js_truthy(&profile) {
        return Ok(Value::String(String::new()));
    }
    let settings = default_empty_object(settings);
    if settings.is_null() {
        return Err(
            "TypeError: Cannot read properties of null (reading 'samlAttributeName')".into(),
        );
    }

    // 1. Configured custom attribute.
    if let Some(attr) = js_get(&settings, "samlAttributeName").filter(js_truthy)
        && let Some(val) = js_get(&profile, &js_to_string(&attr)).filter(js_truthy)
    {
        return Ok(pick_value(&val));
    }
    // 2. Common name claims.
    const NAME_KEYS: [&str; 6] = [
        "displayName",
        "name",
        "cn",
        "commonName",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/givenname",
    ];
    for key in NAME_KEYS {
        if let Some(val) = js_get(&profile, key).filter(js_truthy) {
            return Ok(pick_value(&val));
        }
    }
    // 3. `profile.givenName || profile.sn || profile.surname` gate, then
    //    `${givenName || ""} ${sn || surname || ""}`.trim().
    let any_name_part = ["givenName", "sn", "surname"]
        .iter()
        .any(|k| js_get(&profile, k).as_ref().is_some_and(js_truthy));
    if any_name_part {
        let pick = |keys: &[&str]| -> Value {
            for k in keys {
                if let Some(v) = js_get(&profile, k).filter(js_truthy) {
                    return v;
                }
            }
            Value::String(String::new())
        };
        let given = pick(&["givenName"]);
        let surname = pick(&["sn", "surname"]);
        let combined = format!("{} {}", js_to_string(&given), js_to_string(&surname))
            .trim()
            .to_string();
        if !combined.is_empty() {
            return Ok(Value::String(combined));
        }
    }
    // 4. Fallback to email — same normalized args.
    saml_pick_email(&profile, &settings)
}

// ---- saml/start route ----

/// `trimTrailingSlashes` (`saml.js:57`).
pub fn trim_trailing_slashes_str(s: &str) -> String {
    s.trim_end_matches('/').to_string()
}

/// `getSamlBaseUrl(request, settings)` (`saml.js:61`) over explicit
/// inputs: `settings_base_url` (already trimmed by caller logic
/// here via JS `(settings?.baseUrl || "").trim()`), `env_base_url`,
/// `env_next_public_base_url`, forwarded proto/host, host, and the
/// request URL/origin. Fallback `http://localhost:20128`.
/// Eight inputs mirror the oracle's `getSamlBaseUrl` argument list.
#[allow(clippy::too_many_arguments)]
pub fn get_saml_base_url(
    settings_base_url: &str,
    env_base_url: Option<&str>,
    env_next_public_base_url: Option<&str>,
    forwarded_proto: Option<&str>,
    forwarded_host: Option<&str>,
    host: Option<&str>,
    request_origin: Option<&str>,
    request_protocol: Option<&str>,
) -> String {
    let configured = env_base_url
        .filter(|s| !s.is_empty())
        .or_else(|| env_next_public_base_url.filter(|s| !s.is_empty()))
        .unwrap_or("");
    if !configured.is_empty() {
        return trim_trailing_slashes_str(configured);
    }
    let settings_trimmed = settings_base_url.trim();
    if !settings_trimmed.is_empty() {
        return trim_trailing_slashes_str(settings_trimmed);
    }
    let host_val = forwarded_host
        .filter(|s| !s.is_empty())
        .or_else(|| host.filter(|s| !s.is_empty()));
    if let Some(h) = host_val {
        let proto_raw = forwarded_proto
            .filter(|s| !s.is_empty())
            .or_else(|| request_protocol.filter(|s| !s.is_empty()))
            .unwrap_or("http:");
        let protocol = proto_raw.strip_suffix(':').unwrap_or(proto_raw);
        return trim_trailing_slashes_str(&format!("{protocol}://{h}"));
    }
    if let Some(origin) = request_origin {
        return trim_trailing_slashes_str(origin);
    }
    "http://localhost:20128".to_string()
}

/// Not-configured redirect target (`route.js:11`).
pub fn not_configured_redirect(origin: &str) -> String {
    format!(
        "{}/login?error=saml_not_configured",
        trim_trailing_slashes_str(origin).trim_end_matches('/')
    )
}

/// Error redirect target (`route.js:25`): error message or
/// `"saml_start_failed"`, URI-encoded.
pub fn error_redirect(origin: &str, message: Option<&str>) -> String {
    let msg = message
        .filter(|m| !m.is_empty())
        .unwrap_or("saml_start_failed");
    format!(
        "{}/login?error={}",
        trim_trailing_slashes_str(origin),
        uri_encode(msg)
    )
}

fn uri_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `saml_state` cookie options (`route.js:16-22`); `secure` is the
/// already-computed `shouldUseSecureCookie(request)` verdict.
pub fn state_cookie_options(secure: bool) -> Value {
    json!({"httpOnly": true, "secure": secure, "sameSite": "lax", "path": "/", "maxAge": 600})
}
