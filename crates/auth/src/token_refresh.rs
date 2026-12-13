//! Token-refresh classification, lead times, credential formatting (`tokenRefresh.js`).

use js_values::js::{as_number, is_undefined, number, number_to_string, string_units};
use serde_json::{Map, Value, json};

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` for the marker-carrying wire values.
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if string_units(v).is_some() {
                "string"
            } else if as_number(v).is_some() {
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

/// JS truthiness for wire values (marker-aware).
fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// JS null/undefined.
fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss (JS boxes
/// primitives). Fixed field names never collide with `Object.prototype`
/// members, so own-key lookup is sufficient.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `String(v)` / `ToPropertyKey(v)` — enough fidelity for the coercions
/// this module performs (provider keys, table lookups).
fn js_to_string(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "undefined".into(),
        "object" => {
            if v.is_null() {
                "null".into()
            } else if let Some(units) = string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; approximation
                // documented (same convention as other crates).
                "Invalid Date".into()
            } else if marker(v, "$map").is_some() {
                "[object Map]".into()
            } else if marker(v, "$set").is_some() {
                "[object Set]".into()
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .unwrap_or_default()
                    .to_string()
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                bytes
                    .iter()
                    .map(|b| {
                        as_number(b)
                            .map(|n| {
                                if !n.is_finite() {
                                    0
                                } else {
                                    n.trunc().rem_euclid(256.0) as u8
                                }
                            })
                            .unwrap_or(0)
                            .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                match v {
                    Value::Array(items) => items
                        .iter()
                        .map(|x| {
                            if is_nullish(x) {
                                String::new()
                            } else {
                                js_to_string(x)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                    Value::Object(_) => "[object Object]".into(),
                    _ => unreachable!(),
                }
            }
        }
        "number" => number_to_string(as_number(v).unwrap_or(f64::NAN)),
        "boolean" => matches!(v, Value::Bool(true)).to_string(),
        "string" => String::from_utf16_lossy(&string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => unreachable!(),
    }
}

/// UTF-16-unit equality against an ASCII literal (JS `===` on strings).
fn units_is(u: &[u16], s: &str) -> bool {
    u.len() == s.len() && u.iter().copied().eq(s.encode_utf16())
}

/// `v === "literal"` for string literals (unit-faithful for `$utf16`).
fn is_str(v: &Value, s: &str) -> bool {
    string_units(v).is_some_and(|u| units_is(&u, s))
}

/// `v === "literal"` strict equality for the `error` field checks —
/// non-strings never match.
fn strict_str_eq(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && is_str(v, s)
}

// ---- config snapshots ---------------------------------------------------------

/// Own enumerable keys of `PROVIDERS` (`open-sse/config/providers.js`),
/// snapshot at port time. `PROVIDERS[k]` is also truthy for `Object.prototype`
/// member names (`constructor`, `__proto__`, …) via the prototype chain.
const PROVIDERS_OWN: &[&str] = &[
    "agnes",
    "alicode",
    "alicode-intl",
    "alims-intl",
    "alitp-intl",
    "anthropic",
    "antigravity",
    "api-airforce",
    "assemblyai",
    "atria",
    "azure",
    "baidu",
    "bai",
    "bazaarlink",
    "bedrock",
    "bedrock-xai",
    "blackbox",
    "bluesminds",
    "byteplus",
    "cerebras",
    "chatgpt-web",
    "chutes",
    "claude",
    "cline",
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "codex",
    "cohere",
    "commandcode",
    "cursor",
    "dahl",
    "deepgram",
    "deepseek",
    "deepseek-web",
    "featherless",
    "fireworks",
    "gemini",
    "gemini-cli",
    "gemini-web",
    "github",
    "gitlab",
    "glm",
    "glm-cn",
    "grok-cli",
    "grok-web",
    "groq",
    "hyperbolic",
    "iflow",
    "kilo-gateway",
    "kilocode",
    "kimchi",
    "kimi",
    "kiro",
    "llm7",
    "mimo-free",
    "minimax",
    "minimax-cn",
    "minimax-code",
    "minimax-code-global",
    "mistral",
    "mmf",
    "morph",
    "muse",
    "muse-web",
    "nanobanana",
    "nebius",
    "nous",
    "nvidia",
    "ollama",
    "ollama-local",
    "openai",
    "opencode",
    "opencode-go",
    "opencode-zen",
    "openrouter",
    "perplexity",
    "perplexity-agent",
    "perplexity-web",
    "poolside",
    "qoder",
    "qoder-cn",
    "runcrate",
    "sambanova",
    "sensenova",
    "sensenova-intl",
    "siliconflow",
    "synthetic",
    "tencent",
    "together",
    "tokenharbor",
    "tokenrouter",
    "uc-web",
    "venice",
    "vercel-ai-gateway",
    "vertex",
    "vertex-partner",
    "volcengine-ark",
    "xai",
    "xiaomi-mimo",
    "xiaomi-tokenplan",
    "zed",
];

/// `REFRESH_LEAD_MS` (`Object.fromEntries` over `PROVIDER_OAUTH` entries with
/// `refreshLeadMs`) — snapshot at port time.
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

/// Own property names of `Object.prototype` — `TABLE[name]` resolves to a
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

/// `PROVIDERS[provider]` truthiness: own key OR inherited
/// `Object.prototype` member (all of which are truthy).
fn providers_truthy(key: &str) -> bool {
    PROVIDERS_OWN.contains(&key) || OBJECT_PROTO_MEMBERS.contains(&key)
}

// ---- isUnrecoverableRefreshError ----------------------------------------------

/// `isUnrecoverableRefreshError(result)` — note the `&&` chain returns the
/// falsy input itself (0, "", null, false, NaN, `undefined`), not `false`.
pub fn is_unrecoverable_refresh_error(result: &Value) -> Value {
    if !js_truthy(result) {
        return result.clone();
    }
    if js_typeof(result) != "object" {
        return Value::Bool(false);
    }
    let hit = safe_prop(result, "error").is_some_and(|e| {
        [
            "unrecoverable_refresh_error",
            "refresh_token_reused",
            "invalid_request",
            "invalid_grant",
        ]
        .iter()
        .any(|s| strict_str_eq(e, s))
    });
    Value::Bool(hit)
}

// ---- getRefreshLeadMs -----------------------------------------------------------

/// `REFRESH_LEAD_MS[key]`: own entry → number; `Object.prototype` member →
/// the inherited value, emitted as `$aliasproto` so callers can revive the
/// real member (function / `Object.prototype` itself) — the same wire
/// convention the scaffold used.
fn refresh_lead_lookup(key: &str) -> Option<Value> {
    for (id, ms) in REFRESH_LEAD_MS {
        if *id == key {
            return Some(number(*ms));
        }
    }
    if OBJECT_PROTO_MEMBERS.contains(&key) {
        return Some(serde_json::json!({ "$aliasproto": key }));
    }
    None
}

/// `getRefreshLeadMs(provider)` — `TOKEN_EXPIRY_BUFFER_MS` = 300000.
/// Returns a JS number `Value`, or `{"$aliasproto": key}` when the
/// provider name resolves to an inherited `Object.prototype` member
/// (a function/object JS value no plain `Value` can express).
pub fn get_refresh_lead_ms(provider: &Value) -> Value {
    let key = js_to_string(provider);
    if let Some(v) = refresh_lead_lookup(&key) {
        return v;
    }
    // Legacy id after kimi-coding → kimi merge.
    if is_str(provider, "kimi-coding")
        && let Some(v) = refresh_lead_lookup("kimi")
    {
        return v;
    }
    number(300000.0)
}

// ---- parseVertexSaJson ------------------------------------------------------------

/// Shape-check half of `parseVertexSaJson(apiKey)`. `api_key` is the raw
/// JS argument: non-strings return `None` (JS `typeof` guard); strings
/// are `JSON.parse`d with `serde_json` (V8 accepts a few literals serde
/// rejects — lone-surrogate escapes — where the shape check would fail
/// anyway in practice). Returns the parsed value when it is a
/// service-account JSON, else `None` (JS `null`). Parse errors are
/// swallowed exactly like the JS `try/catch`.
pub fn parse_vertex_sa_json(api_key: &Value) -> Option<Value> {
    let units = string_units(api_key)?;
    let text = String::from_utf16_lossy(&units);
    let parsed: Value = serde_json::from_str(&text).ok()?;
    if is_nullish(&parsed) {
        return None;
    }
    let is_sa = safe_prop(&parsed, "type")
        .and_then(|t| t.as_str())
        .is_some_and(|t| t == "service_account");
    if !is_sa {
        return None;
    }
    for field in ["client_email", "private_key", "project_id"] {
        if !safe_prop(&parsed, field).is_some_and(js_truthy) {
            return None;
        }
    }
    Some(parsed)
}

// ---- formatProviderCredentials ------------------------------------------------------

/// `credentials.key` — throws the V8 TypeError message on nullish
/// receivers; the first field read per switch case determines the
/// reported key name. Error strings are the JS `error.message` form
/// (no `TypeError:` prefix), matching the recorded corpus.
fn prop_or_throw<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if v.is_null() {
        return Err(format!("Cannot read properties of null (reading '{key}')"));
    }
    if is_undef(v) {
        return Err(format!(
            "Cannot read properties of undefined (reading '{key}')"
        ));
    }
    Ok(safe_prop(v, key))
}

fn field(v: &Value, key: &str) -> Result<Value, String> {
    Ok(prop_or_throw(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// `formatProviderCredentials(provider, credentials)` — the
/// `log?.warn?.` call for unknown providers stays in the JS adapter
/// (returns `Value::Null` here). Missing credential fields surface as
/// `{"$undefined": true}` markers, matching the JS `undefined` values
/// the recorder captured.
pub fn format_provider_credentials(provider: &Value, credentials: &Value) -> Result<Value, String> {
    let key = js_to_string(provider);
    if !providers_truthy(&key) {
        return Ok(Value::Null);
    }

    // `switch (provider)` — strict ===, so only real strings match.
    enum Shape {
        Gemini,
        Pair,
        AccessRefreshProject,
        Default,
    }
    let shape = if is_str(provider, "gemini") {
        Shape::Gemini
    } else if is_str(provider, "claude")
        || ["codex", "iflow", "openai", "openrouter", "xai", "grok-cli"]
            .iter()
            .any(|s| is_str(provider, s))
    {
        Shape::Pair
    } else if ["antigravity", "gemini-cli"]
        .iter()
        .any(|s| is_str(provider, s))
    {
        Shape::AccessRefreshProject
    } else {
        Shape::Default
    };

    let mut out = Map::new();
    match shape {
        Shape::Gemini => {
            out.insert("apiKey".into(), field(credentials, "apiKey")?);
            out.insert("accessToken".into(), field(credentials, "accessToken")?);
            out.insert("projectId".into(), field(credentials, "projectId")?);
        }
        Shape::Pair => {
            out.insert("apiKey".into(), field(credentials, "apiKey")?);
            out.insert("accessToken".into(), field(credentials, "accessToken")?);
        }
        Shape::AccessRefreshProject => {
            out.insert("accessToken".into(), field(credentials, "accessToken")?);
            out.insert("refreshToken".into(), field(credentials, "refreshToken")?);
            out.insert("projectId".into(), field(credentials, "projectId")?);
        }
        Shape::Default => {
            out.insert("apiKey".into(), field(credentials, "apiKey")?);
            out.insert("accessToken".into(), field(credentials, "accessToken")?);
            out.insert("refreshToken".into(), field(credentials, "refreshToken")?);
        }
    }
    Ok(Value::Object(out))
}

// ---- provider refresh classification (`tokenRefresh/providers.js`) ----

/// Port of `classifyOAuthRefreshError` (`providers.js:236`).
///
/// `error_text`: the raw provider error body — parsed as JSON when
/// non-empty (`errorText ? JSON.parse(errorText) : null`, parse
/// failures → `null`, matching the JS try/catch). `status`: the HTTP
/// status echoed into the result (`None` → `0`, the JS default).
pub fn classify_o_auth_refresh_error(error_text: Option<&str>, status: Option<f64>) -> Value {
    // `errorText ? JSON.parse(errorText) : null` inside try/catch.
    let parsed = match error_text {
        Some(t) if !t.is_empty() => serde_json::from_str::<Value>(t).unwrap_or(Value::Null),
        _ => Value::Null,
    };

    let error = prop_p(&parsed, "error");
    // `parsed?.error?.code` — `.code` only exists on object receivers.
    let error_code = error.and_then(|e| prop_p(e, "code"));
    let p_error_code = prop_p(&parsed, "error_code");
    let empty = Value::String(String::new());

    // `error?.code || error || parsed?.error_code || ""`.
    let code = or_chain_p(&[error_code, error, p_error_code, Some(&empty)], &empty);

    // `parsed?.error_description || parsed?.message || errorText || ""`.
    let error_text_v = error_text
        .filter(|t| !t.is_empty())
        .map(|t| Value::String(t.to_string()));
    let description = or_chain_p(
        &[
            prop_p(&parsed, "error_description"),
            prop_p(&parsed, "message"),
            error_text_v.as_ref(),
            Some(&empty),
        ],
        &empty,
    );

    let combined =
        format!("{} {}", js_to_string_p(&code), js_to_string_p(&description)).to_lowercase();
    let permanent = [
        "refresh_token_expired",
        "refresh_token_reused",
        "refresh_token_invalidated",
        "invalid_grant",
    ]
    .iter()
    .any(|m| combined.contains(m));

    let mut out = Map::new();
    // `status` echoes the raw JS value; `serde_json` maps non-finite
    // f64 to null (documented divergence).
    out.insert("status".into(), js_number_value_p(status.unwrap_or(0.0)));
    out.insert("code".into(), code);
    out.insert("description".into(), description);
    out.insert("permanent".into(), Value::Bool(permanent));
    Value::Object(out)
}

/// Port of `refreshZedToken` (`providers.js:693`) — always `null`.
pub fn refresh_zed_token() -> Value {
    Value::Null
}

/// Port of `refreshWindsurfToken` (`providers.js:687`) — always `null`
/// (the JS body only logs; arguments are unused).
pub fn refresh_windsurf_token() -> Value {
    Value::Null
}

// ---- plain-JSON JS-semantics helpers -----------------------------------------

/// `obj[key]` on a plain JSON object; `None` for non-objects/missing.
fn prop_p<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    obj.as_object().and_then(|o| o.get(key))
}

/// JS truthiness over plain JSON: `null`, `false`, `0`, `""` are falsy;
/// objects/arrays are always truthy.
fn js_truthy_p(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JSON number that round-trips like the JS original: integral values
/// serialize as integers (`1`, not `1.0`); non-finite f64 → `null`
/// (`serde_json` cannot represent NaN/Infinity — documented divergence).
fn js_number_value_p(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e18 {
        return json!(x as i64);
    }
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// `a || b || … || fallback` — first JS-truthy candidate, else `fallback`.
fn or_chain_p<'a>(cands: &[Option<&'a Value>], fallback: &'a Value) -> Value {
    for c in cands.iter().flatten() {
        if js_truthy_p(c) {
            return (*c).clone();
        }
    }
    fallback.clone()
}

/// `String(v)` for the template literal `` `${code} ${description}` ``:
/// strings as-is, numbers via JS `Number::toString`, `null` → `"null"`,
/// booleans → `"true"`/`"false"`, arrays → `Array#toString`
/// (`,`-join, nullish elements → `""`), other objects →
/// `"[object Object]"`.
fn js_to_string_p(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        Value::Number(n) => number_to_string_p(n.as_f64().unwrap_or(f64::NAN)),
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
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `Number.prototype.toString()` (what `${n}` and `String(n)` print):
/// `1e+21`, `5e-324`, `0` for `-0`, `NaN`, `Infinity`, and the shortest
/// digits that read back as the same number. Copied verbatim from the
/// scaffold's `src/js.rs` (same implementation used across crates).
fn number_to_string_p(x: f64) -> String {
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
    let json = serde_json::to_string(&x).unwrap_or_default();
    let (sign, json) = match json.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json.as_str()),
    };
    let (mantissa, exponent) = match json.find(['e', 'E']) {
        Some(i) => (&json[..i], json[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json, 0),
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
