//! RTK ("Rust Token Killer") helpers — Rust port of the root files of
//! `open-sse/rtk/` (`index.js`, `headroom.js`, `pxpipe.js`,
//! `autodetect.js`, `systemInject.js`, `customPrompt.js`, `registry.js`).
//!
//! The log formatters keep `serde_json::Value` arguments (JS property
//! reads and coercions). The filter-name helpers (`auto_detect_filter`,
//! `resolve_filter`, `all_filters`, `apply_filter`) delegate to
//! `rtk_autodetect` and `rtk_filters`; `inject_custom_prompt`
//! delegates to `rtk_system_inject::inject_system_prompt`. The
//! headroom compressor POSTs to the proxy over reqwest
//! (`compress_with_headroom_detailed` takes an injected client);
//! the pxpipe compressor runs a host-injected transform behind the
//! `PxpipeTransform` trait.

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

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

fn func_marker(name: &str) -> Value {
    serde_json::json!({ "$function": name })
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

/// JS `String(v)` / template-literal coercion.
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    if let Some(name) = is_func_marker(v) {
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

/// JS `Number(v)` (ToNumber) — the subset JSON values reach.
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_string_to_number(s),
        Value::Array(a) => {
            // Array → join(",") → ToNumber; empty array → "" → 0.
            if a.is_empty() {
                return 0.0;
            }
            let joined = a
                .iter()
                .map(|x| {
                    if x.is_null() || is_undef(x) {
                        String::new()
                    } else {
                        js_to_string(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            js_string_to_number(&joined)
        }
        _ => f64::NAN,
    }
}

/// JS string→number: trim JS whitespace, `""`→0, `Infinity`, hex `0x`,
/// otherwise a full-string decimal parse.
fn js_string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let body = t.strip_prefix('+').unwrap_or(t);
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return i64::from_str_radix(hex, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN);
        }
        return f64::NAN;
    }
    // Decimal: optional sign, digits with optional fraction/exponent — the
    // whole trimmed string must match JS's StrDecimalLiteral grammar.
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let mut ed = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            ed += 1;
        }
        if ed == 0 {
            return f64::NAN;
        }
    }
    if i != b.len() {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `a > b` with JS relational semantics (ToNumber both sides; NaN → false).
fn js_gt(a: &Value, b: &Value) -> bool {
    let (x, y) = (js_to_number(a), js_to_number(b));
    x > y
}

/// `a >= b` with JS relational semantics.
fn js_ge(a: &Value, b: &Value) -> bool {
    let (x, y) = (js_to_number(a), js_to_number(b));
    x >= y
}

/// ECMAScript `Number.prototype.toFixed(f)` — exact binary→decimal
/// expansion, half away from zero on magnitude; negative sign preserved even
/// when the rounded result is zero.
fn js_to_fixed(x: f64, f: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if x.abs() >= 1e21 {
        return js_values::js::number_to_string(x);
    }
    let neg = x < 0.0;
    let ax = x.abs();
    let bits = ax.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (m, e) = if raw_exp == 0 {
        (frac, -1074i64)
    } else {
        (frac | (1u64 << 52), raw_exp - 1075)
    };
    let scale: u128 = 10u128.pow(f as u32);
    let cents = if e >= 0 {
        (m as u128) * scale * (1u128 << e as usize)
    } else {
        let num = (m as u128) * scale;
        let k = (-e) as u32;
        if k >= 128 {
            0
        } else {
            let den = 1u128 << k;
            let q = num / den;
            let r = num % den;
            q + u128::from(r >= (den >> 1))
        }
    };
    let dollars = cents / scale;
    let frac_part = cents % scale;
    let body = if f == 0 {
        format!("{dollars}")
    } else {
        format!("{dollars}.{:0width$}", frac_part, width = f)
    };
    if neg { format!("-{body}") } else { body }
}

/// `x || 0` — falsy → number 0, otherwise the raw value.
fn or_zero(v: Option<&Value>) -> Value {
    match v {
        Some(x) if js_truthy(x) => x.clone(),
        _ => Value::Number(serde_json::Number::from(0)),
    }
}

// ---------------------------------------------------------------------------
// index.js — compressMessages mutates bodies via the filter functions;
// see `apply_filter` below.
// ---------------------------------------------------------------------------

/// Port of `formatRtkLog` (`open-sse/rtk/index.js:149`).
pub fn format_rtk_log_value(stats: serde_json::Value) -> Result<serde_json::Value, String> {
    // `if (!stats || !stats.hits || stats.hits.length === 0) return null;`
    if !js_truthy(&stats) {
        return Ok(Value::Null);
    }
    let hits = match prop(&stats, "hits") {
        Some(h) if js_truthy(h) => h,
        _ => return Ok(Value::Null),
    };
    // `stats.hits.length === 0` — strict equality; arrays use their real
    // length, other values read an own `length` prop that must be number 0.
    let len_is_zero = match hits {
        Value::Array(a) => a.is_empty(),
        _ => matches!(
            prop(hits, "length"),
            Some(Value::Number(n)) if n.as_f64() == Some(0.0)
        ),
    };
    if len_is_zero {
        return Ok(Value::Null);
    }
    // `stats.hits.map` exists only on real arrays.
    let hits_arr = match hits {
        Value::Array(a) => a,
        _ => {
            return Err("TypeError: stats.hits.map is not a function".to_string());
        }
    };

    let bytes_before = prop(&stats, "bytesBefore")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let bytes_after = prop(&stats, "bytesAfter")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let saved_num = js_to_number(&bytes_before) - js_to_number(&bytes_after);
    let saved = if saved_num.is_nan() {
        f64::NAN
    } else {
        saved_num
    };
    // `stats.bytesBefore > 0 ? ((saved / bytesBefore) * 100).toFixed(1) : "0"`
    let pct = if js_gt(&bytes_before, &Value::Number(serde_json::Number::from(0))) {
        let q = (saved / js_to_number(&bytes_before)) * 100.0;
        js_to_fixed(q, 1)
    } else {
        "0".to_string()
    };

    // `stats.hits.map(h => h.filter)` — null/undefined elements throw.
    let mut filters: Vec<Value> = Vec::new();
    for h in hits_arr {
        if h.is_null() || is_undef(h) {
            let kind = if h.is_null() { "null" } else { "undefined" };
            return Err(format!(
                "TypeError: Cannot read properties of {kind} (reading 'filter')"
            ));
        }
        // `h.filter` on an array resolves to Array.prototype.filter.
        let f = if matches!(h, Value::Array(_)) {
            func_marker("filter")
        } else {
            prop(h, "filter")
                .cloned()
                .unwrap_or_else(js_values::js::undefined)
        };
        // `new Set(...)`: SameValueZero dedup — primitives by value (NaN
        // included), objects/arrays/markers by identity (never dedup).
        let dup = filters.iter().any(|e| same_value_zero(e, &f));
        if !dup {
            filters.push(f);
        }
    }
    // `Array.from(set).join(",")` — null/undefined elements → "".
    let joined = filters
        .iter()
        .map(|f| {
            if f.is_null() || is_undef(f) {
                String::new()
            } else {
                js_to_string(f)
            }
        })
        .collect::<Vec<_>>()
        .join(",");

    let hits_len_disp = js_to_string(&Value::Number(
        serde_json::Number::from_f64(hits_arr.len() as f64).unwrap_or(serde_json::Number::from(0)),
    ));
    Ok(Value::String(format!(
        "[RTK] saved {}B / {}B ({}%) via [{}] hits={}",
        js_to_string(&number_value(saved)),
        js_to_string(&bytes_before),
        pct,
        joined,
        hits_len_disp
    )))
}

fn number_value(x: f64) -> Value {
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or_else(|| Value::String(js_values::js::number_to_string(x)))
}

/// Set's SameValueZero: NaN equals NaN; +0/-0 equal; objects by identity
/// (JSON trees have no shared refs, so objects never dedup).
fn same_value_zero(a: &Value, b: &Value) -> bool {
    if is_undef(a) && is_undef(b) {
        return true;
    }
    if let (Some(x), Some(y)) = (is_func_marker(a), is_func_marker(b)) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (
        js_values::js::string_units(a),
        js_values::js::string_units(b),
    ) {
        // $utf16-marked lone-surrogate strings dedup by code units.
        if matches!(a, Value::Object(_)) && matches!(b, Value::Object(_)) {
            return x == y;
        }
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (
                x.as_f64().unwrap_or(f64::NAN),
                y.as_f64().unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// headroom.js
// ---------------------------------------------------------------------------

/// Port of `formatHeadroomLog` (`open-sse/rtk/headroom.js:526`).
pub fn format_headroom_log_value(stats: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&stats) {
        return Ok(Value::Null);
    }
    let before = or_zero(prop(&stats, "tokens_before"));
    let after = or_zero(prop(&stats, "tokens_after"));
    let delta = or_zero(prop(&stats, "tokens_saved"));
    // `before > 0 ? ((delta / before) * 100).toFixed(1) : "0"`
    let pct = if js_gt(&before, &Value::Number(serde_json::Number::from(0))) {
        let q = (js_to_number(&delta) / js_to_number(&before)) * 100.0;
        js_to_fixed(q, 1)
    } else {
        "0".to_string()
    };
    let after_part = if js_truthy(&after) {
        format!(" after={}", js_to_string(&after))
    } else {
        String::new()
    };
    let msg = format!(
        "reported token delta={} before={}{} ({}%)",
        js_to_string(&delta),
        js_to_string(&before),
        after_part,
        pct
    );
    Ok(Value::String(msg.trim().to_string()))
}

/// Port of `formatHeadroomSizeLog` (`open-sse/rtk/headroom.js:535`).
pub fn format_headroom_size_log_value(
    diagnostics: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `diagnostics?.before` / `?.after` — primitives read as undefined.
    let before = prop(&diagnostics, "before").cloned().unwrap_or(Value::Null);
    let after = prop(&diagnostics, "after").cloned().unwrap_or(Value::Null);
    if !js_truthy(&before) || !js_truthy(&after) {
        return Ok(Value::String(String::new()));
    }
    let bb = prop(&before, "bodyBytes")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let ab = prop(&after, "bodyBytes")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let mb = prop(&before, "messageBytes")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let ma = prop(&after, "messageBytes")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let tb = or_zero(prop(&before, "toolSchemaBytes"));
    let ta = or_zero(prop(&after, "toolSchemaBytes"));
    let hb = or_zero(prop(&before, "toolHistoryBytes"));
    let ha = or_zero(prop(&after, "toolHistoryBytes"));

    // `before.bodyBytes > 0 ? (((bb - ab) / bb) * 100).toFixed(1) : "0.0"`
    let effective = if js_gt(&bb, &Value::Number(serde_json::Number::from(0))) {
        let q = ((js_to_number(&bb) - js_to_number(&ab)) / js_to_number(&bb)) * 100.0;
        js_to_fixed(q, 1)
    } else {
        "0.0".to_string()
    };
    Ok(Value::String(format!(
        "body={}B→{}B messages={}B→{}B tools={}B→{}B toolHistory={}B→{}B effective={}%",
        js_to_string(&bb),
        js_to_string(&ab),
        js_to_string(&mb),
        js_to_string(&ma),
        js_to_string(&tb),
        js_to_string(&ta),
        js_to_string(&hb),
        js_to_string(&ha),
        effective
    )))
}

/// Port of `isHeadroomPhantomSavings` (`open-sse/rtk/headroom.js:545`).
pub fn is_headroom_phantom_savings_value(
    stats: serde_json::Value,
    diagnostics: serde_json::Value,
    min_shrink_ratio: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `minShrinkRatio = 0.05` default applies to `undefined` only.
    let msr = if is_undef(&min_shrink_ratio) {
        0.05
    } else {
        js_to_number(&min_shrink_ratio)
    };
    // `!stats?.tokens_saved || stats.tokens_saved <= 0` → false.
    let saved = match prop(&stats, "tokens_saved") {
        Some(v) => v,
        None => return Ok(Value::Bool(false)),
    };
    if !js_truthy(saved) {
        return Ok(Value::Bool(false));
    }
    // `tokens_saved <= 0` — NaN compares false and proceeds.
    if js_to_number(saved) <= 0.0 {
        return Ok(Value::Bool(false));
    }
    // `diagnostics?.before?.[key] || 0` / `?.after?.[key] || 0`
    let diag_before = prop(&diagnostics, "before");
    let diag_after = prop(&diagnostics, "after");
    for key in ["bodyBytes", "messageBytes"] {
        let b = or_zero(diag_before.and_then(|d| prop(d, key)));
        let a = or_zero(diag_after.and_then(|d| prop(d, key)));
        // `before > 0 && after > 0 && after >= before * (1 - minShrinkRatio)`
        let rhs = Value::Number(
            serde_json::Number::from_f64(js_to_number(&b) * (1.0 - msr))
                .unwrap_or(serde_json::Number::from(0)),
        );
        if !(js_gt(&b, &Value::Number(serde_json::Number::from(0)))
            && js_gt(&a, &Value::Number(serde_json::Number::from(0)))
            && js_ge(&a, &rhs))
        {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

// ---------------------------------------------------------------------------
// headroom.js / pxpipe.js — compressors over an HTTP proxy / injected
// transform. Fail-open like the JS: any error returns null (headroom)
// or `{body: null, summary}` (pxpipe) and leaves the body untouched.
// ---------------------------------------------------------------------------

const HEADROOM_DEFAULT_TIMEOUT_MS: u64 = 3000;
const PXPIPE_DEFAULT_TIMEOUT_MS: u64 = 15000;
const PXPIPE_DEFAULT_MIN_CHARS: usize = 25000;
const PXPIPE_EST_CHARS_PER_TOKEN: f64 = 4.0;
const HEADROOM_TOOL_OUTPUT_MAX_DEPTH: usize = 8;

fn normalize_timeout(value: Option<&Value>, default_ms: u64) -> u64 {
    match value.and_then(Value::as_f64) {
        Some(ms) if ms.is_finite() && ms > 0.0 => ms as u64,
        _ => default_ms,
    }
}

fn json_bytes(value: &Value) -> usize {
    serde_json::to_string(value).map(|s| s.len()).unwrap_or(0)
}

/// A path into a `serde_json::Value` (object keys / array indices),
/// standing in for the JS object references the projections keep.
#[derive(Clone, Debug)]
enum PathSeg {
    Key(String),
    Index(usize),
}

fn get_at<'a>(mut cur: &'a Value, path: &[PathSeg]) -> Option<&'a Value> {
    for seg in path {
        cur = match (cur, seg) {
            (Value::Object(m), PathSeg::Key(k)) => m.get(k)?,
            (Value::Array(a), PathSeg::Index(i)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn set_at(cur: &mut Value, path: &[PathSeg], new: Value) -> bool {
    if path.is_empty() {
        *cur = new;
        return true;
    }
    match (&mut *cur, &path[0]) {
        (Value::Object(m), PathSeg::Key(k)) => {
            if let Some(child) = m.get_mut(k) {
                return set_at(child, &path[1..], new);
            }
            false
        }
        (Value::Array(a), PathSeg::Index(i)) => {
            if let Some(child) = a.get_mut(*i) {
                return set_at(child, &path[1..], new);
            }
            false
        }
        _ => false,
    }
}

fn set_diagnostic(diagnostics: &mut Value, reason: &str) {
    if let Some(obj) = diagnostics.as_object_mut()
        && !obj.contains_key("reason")
    {
        obj.insert("reason".to_string(), Value::String(reason.to_string()));
    }
}

/// `buildCompressEndpoint` (`headroom.js`): `<url>/v1/compress`,
/// preserving the query string, dropping the hash.
fn build_compress_endpoint(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            let path = parsed.path().trim_end_matches('/').to_string();
            parsed.set_path(&format!("{path}/v1/compress"));
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => {
            let raw = url.split('#').next().unwrap_or(url);
            let (base, query) = match raw.split_once('?') {
                Some((b, q)) => (b, Some(q)),
                None => (raw, None),
            };
            let endpoint = format!("{}/v1/compress", base.trim_end_matches('/'));
            match query {
                Some(q) => format!("{endpoint}?{q}"),
                None => endpoint,
            }
        }
    }
}

/// `maskEndpoint` (`headroom.js`): strip credentials, query, hash.
fn mask_endpoint(endpoint: &str) -> String {
    match url::Url::parse(endpoint) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => endpoint.to_string(),
    }
}

fn scrub_sensitive_url_text(text: &str) -> String {
    // JS `scrubSensitiveUrlText`: strip `//user@` credentials and
    // any `?query` / `#hash` after the URL path.
    let mut out = text.to_string();
    if let Some(scheme_end) = out.find("://") {
        let rest_start = scheme_end + 3;
        let rest = &out[rest_start..];
        let slash = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..slash].find('@') {
            out.replace_range(rest_start..rest_start + at + 1, "");
        }
    }
    if let Some(pos) = out.find(['?', '#'])
        && out[..pos].contains("://")
    {
        out.truncate(pos);
    }
    out
}

fn message_payload(body: &Value) -> Option<Value> {
    for key in ["messages", "input"] {
        if let Some(v) = prop(body, key)
            && v.is_array()
        {
            return Some(v.clone());
        }
    }
    if let Some(v) = prop(body, "params").and_then(|p| prop(p, "messages"))
        && v.is_array()
    {
        return Some(v.clone());
    }
    if let Some(v) = prop(body, "request").and_then(|p| prop(p, "contents"))
        && v.is_array()
    {
        return Some(v.clone());
    }
    if let Some(v) = prop(body, "contents")
        && v.is_array()
    {
        return Some(v.clone());
    }
    None
}

fn is_tool_history_message(m: &Value) -> bool {
    if prop(m, "role").is_some_and(|r| r == "tool" || r == "function") {
        return true;
    }
    if prop(m, "tool_calls").is_some_and(|t| t.as_array().is_some_and(|a| !a.is_empty())) {
        return true;
    }
    if prop(m, "type").is_some_and(|t| t == "function_call_output") {
        return true;
    }
    if let Some(parts) = prop(m, "parts").and_then(Value::as_array)
        && parts
            .iter()
            .any(|p| prop(p, "functionResponse").is_some() || prop(p, "functionCall").is_some())
    {
        return true;
    }
    if let Some(content) = prop(m, "content").and_then(Value::as_array) {
        return content.iter().any(|p| {
            prop(p, "type")
                .is_some_and(|t| t == "tool_use" || t == "tool_result" || t == "tool_call")
        });
    }
    false
}

fn capture_size_snapshot(body: &Value) -> Value {
    let messages = message_payload(body);
    let tool_history: Vec<Value> = messages
        .as_ref()
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|m| is_tool_history_message(m))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let tools = prop(body, "tools")
        .or_else(|| prop(body, "params").and_then(|p| prop(p, "tools")))
        .or_else(|| prop(body, "request").and_then(|p| prop(p, "tools")))
        .cloned()
        .unwrap_or_else(|| json!([]));
    json!({
        "bodyBytes": json_bytes(body),
        "messageBytes": messages.as_ref().map(json_bytes).unwrap_or(0),
        "toolSchemaBytes": json_bytes(&tools),
        "toolHistoryBytes": json_bytes(&Value::Array(tool_history)),
    })
}

/// POST messages to Headroom `/v1/compress`; returns the parsed
/// response (`{messages, ...}`) or `None` on any failure (fail-open),
/// recording the reason in `diagnostics` (`callCompress`).
async fn call_compress(
    client: &reqwest::Client,
    url: &str,
    messages: &Value,
    model: &str,
    timeout_ms: u64,
    compress_user_messages: bool,
    diagnostics: &mut Value,
) -> Option<Value> {
    let endpoint = build_compress_endpoint(url);
    if let Some(obj) = diagnostics.as_object_mut() {
        obj.insert(
            "endpoint".to_string(),
            Value::String(mask_endpoint(&endpoint)),
        );
    }
    let mut payload = json!({"messages": messages, "model": model});
    if compress_user_messages && let Some(obj) = payload.as_object_mut() {
        obj.insert(
            "config".to_string(),
            json!({"compress_user_messages": true}),
        );
    }
    let res = match client
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .json(&payload)
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            set_diagnostic(
                diagnostics,
                &format!(
                    "request failed: {}",
                    scrub_sensitive_url_text(&e.to_string())
                ),
            );
            return None;
        }
    };
    if !res.status().is_success() {
        set_diagnostic(
            diagnostics,
            &format!("proxy returned HTTP {}", res.status().as_u16()),
        );
        return None;
    }
    let data: Value = match res.json().await {
        Ok(v) => v,
        Err(e) => {
            set_diagnostic(
                diagnostics,
                &format!(
                    "request failed: {}",
                    scrub_sensitive_url_text(&e.to_string())
                ),
            );
            return None;
        }
    };
    if !prop(&data, "messages").is_some_and(Value::is_array) {
        set_diagnostic(diagnostics, "proxy response missing messages[]");
        return None;
    }
    Some(data)
}

fn text_from_headroom_message(message: &Value) -> Option<String> {
    let content = prop(message, "content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    let parts = content.as_array()?;
    let mut out = Vec::new();
    for part in parts {
        if let Some(s) = part.as_str() {
            out.push(s.to_string());
        } else if let Some(t) = prop(part, "text").and_then(Value::as_str) {
            out.push(t.to_string());
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out.join("\n"))
    }
}

struct Projection {
    messages: Vec<Value>,
    /// `None` entries are context-only messages (tool-call
    /// metadata); `Some(path)` is where the compressed text goes back.
    targets: Vec<Option<Vec<PathSeg>>>,
}

fn apply_projected(
    body: &mut Value,
    projection: &Projection,
    compressed: &Value,
    diagnostics: &mut Value,
    label: &str,
) -> bool {
    let Some(arr) = compressed.as_array() else {
        set_diagnostic(
            diagnostics,
            &format!("proxy response did not match {label} message count"),
        );
        return false;
    };
    if arr.len() != projection.messages.len() {
        set_diagnostic(
            diagnostics,
            &format!("proxy response did not match {label} message count"),
        );
        return false;
    }
    let mut updates: Vec<(Vec<PathSeg>, String)> = Vec::new();
    for (i, expected) in projection.messages.iter().enumerate() {
        let actual = &arr[i];
        let role_ok = prop(actual, "role") == prop(expected, "role");
        let id_ok = prop(actual, "tool_call_id") == prop(expected, "tool_call_id");
        if !role_ok || !id_ok {
            set_diagnostic(
                diagnostics,
                &format!("proxy response did not preserve {label} message order"),
            );
            return false;
        }
        let Some(text) = text_from_headroom_message(actual) else {
            set_diagnostic(
                diagnostics,
                &format!("proxy response missing {label} text content"),
            );
            return false;
        };
        if let Some(path) = &projection.targets[i] {
            updates.push((path.clone(), text));
        }
    }
    for (path, text) in updates {
        set_at(body, &path, Value::String(text));
    }
    true
}

fn has_unsafe_responses_input(body: &Value) -> bool {
    let Some(input) = prop(body, "input").and_then(Value::as_array) else {
        return false;
    };
    input.iter().any(|item| {
        item.is_object()
            && !item.as_array().is_some()
            && prop(item, "type")
                .and_then(Value::as_str)
                .is_some_and(|t| t != "message")
    })
}

/// `collectToolOutputText` (`headroom.js`): project only plain
/// tool-output leaves. Returns `None` when the format has no
/// tool-output path (then the caller falls through to the format
/// projections below).
fn collect_tool_output_text(body: &Value, format: &str) -> Option<Projection> {
    let mut messages = Vec::new();
    let mut targets: Vec<Option<Vec<PathSeg>>> = Vec::new();
    // Recursive visitor over a value at `path`, mirroring JS `visit`.
    fn visit(
        root: &Value,
        path: &[PathSeg],
        depth: usize,
        messages: &mut Vec<Value>,
        targets: &mut Vec<Option<Vec<PathSeg>>>,
    ) {
        if depth > HEADROOM_TOOL_OUTPUT_MAX_DEPTH {
            return;
        }
        let Some(value) = get_at(root, path) else {
            return;
        };
        match value {
            Value::String(s) => {
                if s.trim().is_empty() {
                    return;
                }
                if serde_json::from_str::<Value>(s).is_ok() {
                    return;
                }
                let id = format!("headroom-tool-{}", messages.len());
                messages.push(json!({"role": "tool", "tool_call_id": id, "content": s}));
                targets.push(Some(path.to_vec()));
            }
            Value::Array(arr) => {
                for i in 0..arr.len() {
                    let mut p = path.to_vec();
                    p.push(PathSeg::Index(i));
                    visit(root, &p, depth + 1, messages, targets);
                }
            }
            Value::Object(map) => {
                if let Some(t) = map.get("type").and_then(Value::as_str)
                    && t != "text"
                    && t != "input_text"
                {
                    return;
                }
                for field in ["result", "output", "content", "text"] {
                    if map.contains_key(field) {
                        let mut p = path.to_vec();
                        p.push(PathSeg::Key(field.to_string()));
                        visit(root, &p, depth + 1, messages, targets);
                    }
                }
            }
            _ => {}
        }
    }

    if format == "openai-responses" && has_unsafe_responses_input(body) {
        let input = prop(body, "input").and_then(Value::as_array)?;
        for (i, item) in input.iter().enumerate() {
            if prop(item, "type").is_some_and(|t| t == "function_call_output") {
                let p = vec![
                    PathSeg::Key("input".into()),
                    PathSeg::Index(i),
                    PathSeg::Key("output".into()),
                ];
                visit(body, &p, 0, &mut messages, &mut targets);
            }
        }
    } else if ["gemini", "gemini-cli", "antigravity", "vertex"].contains(&format) {
        let contents = prop(body, "request")
            .and_then(|r| prop(r, "contents"))
            .or_else(|| prop(body, "contents"));
        let contents = contents.and_then(Value::as_array)?;
        let base: Vec<PathSeg> = if prop(body, "request")
            .and_then(|r| prop(r, "contents"))
            .is_some()
        {
            vec![
                PathSeg::Key("request".into()),
                PathSeg::Key("contents".into()),
            ]
        } else {
            vec![PathSeg::Key("contents".into())]
        };
        for (ci, content) in contents.iter().enumerate() {
            let Some(parts) = prop(content, "parts").and_then(Value::as_array) else {
                continue;
            };
            for (pi, part) in parts.iter().enumerate() {
                if prop(part, "functionResponse").is_some() {
                    let mut p = base.clone();
                    p.push(PathSeg::Index(ci));
                    p.push(PathSeg::Key("parts".into()));
                    p.push(PathSeg::Index(pi));
                    p.push(PathSeg::Key("functionResponse".into()));
                    p.push(PathSeg::Key("response".into()));
                    visit(body, &p, 0, &mut messages, &mut targets);
                }
            }
        }
    } else {
        return None;
    }
    Some(Projection { messages, targets })
}

fn apply_tool_output_text(
    body: &mut Value,
    projection: &Projection,
    compressed: &Value,
    diagnostics: &mut Value,
) -> bool {
    let Some(arr) = compressed.as_array() else {
        set_diagnostic(
            diagnostics,
            "proxy response did not match tool-output count",
        );
        return false;
    };
    if arr.len() != projection.messages.len() {
        set_diagnostic(
            diagnostics,
            "proxy response did not match tool-output count",
        );
        return false;
    }
    let mut updates: Vec<(Vec<PathSeg>, String)> = Vec::new();
    for (i, actual) in arr.iter().enumerate() {
        let expected = &projection.messages[i];
        let role_ok = prop(actual, "role") == prop(expected, "role");
        let id_ok = prop(actual, "tool_call_id") == prop(expected, "tool_call_id");
        let content_ok = prop(actual, "content").is_some_and(Value::is_string);
        if !role_ok || !id_ok || !content_ok {
            set_diagnostic(
                diagnostics,
                "proxy response did not preserve tool-output IDs, order, roles or text",
            );
            return false;
        }
        let text = prop(actual, "content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let orig_len = prop(expected, "content")
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        if !text.trim().is_empty()
            && text.len() < orig_len
            && let Some(Some(path)) = projection.targets.get(i)
        {
            updates.push((path.clone(), text.to_string()));
        }
    }
    for (path, text) in updates {
        set_at(body, &path, Value::String(text));
    }
    true
}

/// `collectClaudeHeadroomMessages` (`headroom.js`): text leaves of a
/// Claude body, with assistant tool-use blocks as context messages.
fn collect_claude_messages(body: &Value) -> Option<Projection> {
    let mut messages = Vec::new();
    let mut targets: Vec<Option<Vec<PathSeg>>> = Vec::new();
    let add_text = |role: &str,
                    obj_path: Vec<PathSeg>,
                    key: &str,
                    extra: Option<Value>,
                    messages: &mut Vec<Value>,
                    targets: &mut Vec<Option<Vec<PathSeg>>>| {
        let mut p = obj_path.clone();
        p.push(PathSeg::Key(key.to_string()));
        if let Some(Value::String(s)) = get_at(body, &p) {
            let mut m = json!({"role": role, "content": s});
            if let Some(e) = extra
                && let (Some(mo), Some(eo)) = (m.as_object_mut(), e.as_object())
            {
                for (k, v) in eo {
                    mo.insert(k.clone(), v.clone());
                }
            }
            messages.push(m);
            targets.push(Some(p));
        }
    };
    let add_content = |role: &str,
                       obj_path: Vec<PathSeg>,
                       key: &str,
                       extra: Option<Value>,
                       body: &Value,
                       messages: &mut Vec<Value>,
                       targets: &mut Vec<Option<Vec<PathSeg>>>| {
        let mut p = obj_path.clone();
        p.push(PathSeg::Key(key.to_string()));
        match get_at(body, &p) {
            Some(Value::String(_)) => add_text(role, obj_path, key, extra, messages, targets),
            Some(Value::Array(blocks)) => {
                for (bi, block) in blocks.iter().enumerate() {
                    if prop(block, "type").is_some_and(|t| t == "text") {
                        let mut bp = obj_path.clone();
                        bp.push(PathSeg::Key(key.to_string()));
                        bp.push(PathSeg::Index(bi));
                        add_text(role, bp, "text", extra.clone(), messages, targets);
                    }
                }
            }
            _ => {}
        }
    };

    add_content(
        "system",
        vec![],
        "system",
        None,
        body,
        &mut messages,
        &mut targets,
    );
    let arr = prop(body, "messages").and_then(Value::as_array)?;
    for (mi, message) in arr.iter().enumerate() {
        let base = vec![PathSeg::Key("messages".into()), PathSeg::Index(mi)];
        let blocks: Vec<Value> = prop(message, "content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tool_uses: Vec<&Value> = blocks
            .iter()
            .filter(|b| prop(b, "type").is_some_and(|t| t == "tool_use"))
            .collect();
        if prop(message, "role").is_some_and(|r| r == "assistant") && !tool_uses.is_empty() {
            let calls: Vec<Value> = tool_uses
                .iter()
                .map(|b| {
                    json!({
                        "id": prop(b, "id").cloned().unwrap_or(Value::Null),
                        "type": "function",
                        "function": {
                            "name": prop(b, "name").cloned().unwrap_or(Value::Null),
                            "arguments": serde_json::to_string(prop(b, "input").unwrap_or(&json!({}))).unwrap_or_default(),
                        },
                    })
                })
                .collect();
            messages.push(json!({"role": "assistant", "content": "", "tool_calls": calls}));
            targets.push(None);
        }
        add_content(
            prop(message, "role").and_then(Value::as_str).unwrap_or(""),
            base.clone(),
            "content",
            None,
            body,
            &mut messages,
            &mut targets,
        );
        for (bi, block) in blocks.iter().enumerate() {
            if prop(block, "type").is_some_and(|t| t == "tool_result") {
                let mut bp = base.clone();
                bp.push(PathSeg::Key("content".into()));
                bp.push(PathSeg::Index(bi));
                let extra = prop(block, "tool_use_id").map(|id| json!({"tool_call_id": id}));
                add_content(
                    "tool",
                    bp,
                    "content",
                    extra,
                    body,
                    &mut messages,
                    &mut targets,
                );
            }
        }
    }
    if targets.iter().any(|t| t.is_some()) {
        Some(Projection { messages, targets })
    } else {
        None
    }
}

/// `collectKiroHeadroomMessages` (`headroom.js`).
fn collect_kiro_messages(body: &Value) -> Option<Projection> {
    let state = prop(body, "conversationState")?;
    if !state.is_object() {
        return None;
    }
    let mut messages = Vec::new();
    let mut targets: Vec<Option<Vec<PathSeg>>> = Vec::new();
    let visit_item = |item_path: Vec<PathSeg>,
                      body: &Value,
                      messages: &mut Vec<Value>,
                      targets: &mut Vec<Option<Vec<PathSeg>>>| {
        let item = get_at(body, &item_path);
        let Some(user) = item.and_then(|i| prop(i, "userInputMessage")) else {
            if let Some(asst) = item.and_then(|i| prop(i, "assistantResponseMessage")) {
                let mut ap = item_path.clone();
                ap.push(PathSeg::Key("assistantResponseMessage".into()));
                let tool_uses = prop(asst, "toolUses")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let calls: Vec<Value> = tool_uses
                    .iter()
                    .map(|tu| {
                        json!({
                            "id": prop(tu, "toolUseId").cloned().unwrap_or(Value::Null),
                            "type": "function",
                            "function": {
                                "name": prop(tu, "name").cloned().unwrap_or(json!("")),
                                "arguments": serde_json::to_string(prop(tu, "input").unwrap_or(&json!({}))).unwrap_or_default(),
                            },
                        })
                    })
                    .filter(|c| prop(c, "id").is_some() || prop(c, "function").and_then(|f| prop(f, "name")).is_some_and(|n| n != ""))
                    .collect();
                let mut extra = json!({});
                if !calls.is_empty() {
                    extra = json!({"tool_calls": calls});
                }
                let mut cp = ap.clone();
                cp.push(PathSeg::Key("content".into()));
                if let Some(Value::String(s)) = get_at(body, &cp) {
                    let mut m = json!({"role": "assistant", "content": s});
                    if let (Some(mo), Some(eo)) = (m.as_object_mut(), extra.as_object()) {
                        for (k, v) in eo {
                            mo.insert(k.clone(), v.clone());
                        }
                    }
                    messages.push(m);
                    targets.push(Some(cp));
                }
            }
            return;
        };
        let mut up = item_path.clone();
        up.push(PathSeg::Key("userInputMessage".into()));
        for key in ["systemInstruction", "content"] {
            let role = if key == "systemInstruction" {
                "system"
            } else {
                "user"
            };
            let mut p = up.clone();
            p.push(PathSeg::Key(key.to_string()));
            if let Some(Value::String(s)) = get_at(body, &p) {
                messages.push(json!({"role": role, "content": s}));
                targets.push(Some(p));
            }
        }
        if let Some(results) = prop(user, "userInputMessageContext")
            .and_then(|c| prop(c, "toolResults"))
            .and_then(Value::as_array)
        {
            for (ri, result) in results.iter().enumerate() {
                let Some(content) = prop(result, "content").and_then(Value::as_array) else {
                    continue;
                };
                for (ci, _) in content.iter().enumerate() {
                    let mut p = up.clone();
                    p.push(PathSeg::Key("userInputMessageContext".into()));
                    p.push(PathSeg::Key("toolResults".into()));
                    p.push(PathSeg::Index(ri));
                    p.push(PathSeg::Key("content".into()));
                    p.push(PathSeg::Index(ci));
                    p.push(PathSeg::Key("text".into()));
                    if let Some(Value::String(s)) = get_at(body, &p) {
                        let mut m = json!({"role": "tool", "content": s});
                        if let Some(id) = prop(result, "toolUseId") {
                            m.as_object_mut()
                                .unwrap()
                                .insert("tool_call_id".to_string(), id.clone());
                        }
                        messages.push(m);
                        targets.push(Some(p));
                    }
                }
            }
        }
    };
    if let Some(history) = prop(state, "history").and_then(Value::as_array) {
        for i in 0..history.len() {
            visit_item(
                vec![
                    PathSeg::Key("conversationState".into()),
                    PathSeg::Key("history".into()),
                    PathSeg::Index(i),
                ],
                body,
                &mut messages,
                &mut targets,
            );
        }
    }
    if prop(state, "currentMessage").is_some() {
        visit_item(
            vec![
                PathSeg::Key("conversationState".into()),
                PathSeg::Key("currentMessage".into()),
            ],
            body,
            &mut messages,
            &mut targets,
        );
    }
    if messages.is_empty() {
        None
    } else {
        Some(Projection { messages, targets })
    }
}

/// `collectCommandCodeHeadroomMessages` (`headroom.js`).
fn collect_commandcode_messages(body: &Value) -> Option<Projection> {
    let params = prop(body, "params")?;
    let arr = prop(params, "messages").and_then(Value::as_array)?;
    let mut messages = Vec::new();
    let mut targets: Vec<Option<Vec<PathSeg>>> = Vec::new();
    let add_text = |role: &str,
                    path: Vec<PathSeg>,
                    messages: &mut Vec<Value>,
                    targets: &mut Vec<Option<Vec<PathSeg>>>| {
        if let Some(Value::String(s)) = get_at(body, &path) {
            messages.push(json!({"role": role, "content": s}));
            targets.push(Some(path));
        }
    };
    let sys_path = vec![PathSeg::Key("params".into()), PathSeg::Key("system".into())];
    if let Some(Value::String(s)) = get_at(body, &sys_path) {
        messages.push(json!({"role": "system", "content": s}));
        targets.push(Some(sys_path));
    }
    for (mi, message) in arr.iter().enumerate() {
        let base = vec![
            PathSeg::Key("params".into()),
            PathSeg::Key("messages".into()),
            PathSeg::Index(mi),
        ];
        let Some(content) = prop(message, "content").and_then(Value::as_array) else {
            continue;
        };
        let tool_calls: Vec<&Value> = content
            .iter()
            .filter(|p| prop(p, "type").is_some_and(|t| t == "tool_call"))
            .collect();
        if prop(message, "role").is_some_and(|r| r == "assistant") && !tool_calls.is_empty() {
            let calls: Vec<Value> = tool_calls
                .iter()
                .map(|p| {
                    json!({
                        "id": prop(p, "toolCallId").cloned().unwrap_or(Value::Null),
                        "type": "function",
                        "function": {
                            "name": prop(p, "toolName").cloned().unwrap_or(Value::Null),
                            "arguments": serde_json::to_string(prop(p, "input").unwrap_or(&json!({}))).unwrap_or_default(),
                        },
                    })
                })
                .collect();
            messages.push(json!({"role": "assistant", "content": "", "tool_calls": calls}));
            targets.push(None);
        }
        for (pi, part) in content.iter().enumerate() {
            let mut pp = base.clone();
            pp.push(PathSeg::Key("content".into()));
            pp.push(PathSeg::Index(pi));
            if prop(part, "type").is_some_and(|t| t == "text") {
                let mut tp = pp.clone();
                tp.push(PathSeg::Key("text".into()));
                add_text(
                    prop(message, "role").and_then(Value::as_str).unwrap_or(""),
                    tp,
                    &mut messages,
                    &mut targets,
                );
            } else if prop(part, "type").is_some_and(|t| t == "tool_result") {
                let out = prop(part, "output");
                if out.is_some_and(|o| prop(o, "type").is_some_and(|t| t == "text")) {
                    let mut tp = pp.clone();
                    tp.push(PathSeg::Key("output".into()));
                    tp.push(PathSeg::Key("value".into()));
                    let role = "tool";
                    let path = tp;
                    if let Some(Value::String(s)) = get_at(body, &path) {
                        let mut m = json!({"role": role, "content": s});
                        if let Some(id) = prop(part, "toolCallId") {
                            m.as_object_mut()
                                .unwrap()
                                .insert("tool_call_id".to_string(), id.clone());
                        }
                        if let Some(name) = prop(part, "toolName") {
                            m.as_object_mut()
                                .unwrap()
                                .insert("name".to_string(), name.clone());
                        }
                        messages.push(m);
                        targets.push(Some(path));
                    }
                }
            }
        }
    }
    if messages.is_empty() {
        None
    } else {
        Some(Projection { messages, targets })
    }
}

/// Port of `compressWithHeadroom` (`open-sse/rtk/headroom.js`) over
/// an injected HTTP client. Fail-open: returns `(None, diagnostics)`
/// on any error and leaves `body` untouched. The public wrapper
/// `compress_with_headroom` returns the proxy response data, or
/// `null` when nothing was compressed.
pub async fn compress_with_headroom_detailed(
    body: &mut serde_json::Value,
    arg1: Option<serde_json::Value>,
    client: &reqwest::Client,
) -> (Option<serde_json::Value>, serde_json::Value) {
    let opts = arg1.unwrap_or_else(|| json!({}));
    let mut diagnostics = json!({});
    let timeout_ms = normalize_timeout(prop(&opts, "timeoutMs"), HEADROOM_DEFAULT_TIMEOUT_MS);
    let enabled = prop(&opts, "enabled").is_some_and(js_truthy);
    if !enabled {
        set_diagnostic(&mut diagnostics, "disabled");
        return (None, diagnostics);
    }
    let url = prop(&opts, "url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if url.is_empty() {
        set_diagnostic(&mut diagnostics, "missing proxy URL");
        return (None, diagnostics);
    }
    if body.is_null() {
        set_diagnostic(&mut diagnostics, "missing request body");
        return (None, diagnostics);
    }
    let model = prop(&opts, "model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let format = prop(&opts, "format")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let compress_user_messages = prop(&opts, "compressUserMessages").is_some_and(js_truthy);

    diagnostics
        .as_object_mut()
        .unwrap()
        .insert("before".to_string(), capture_size_snapshot(body));

    // Tool-output path first (any format).
    if let Some(tool_outputs) = collect_tool_output_text(body, &format) {
        if tool_outputs.messages.is_empty() {
            set_diagnostic(&mut diagnostics, "no eligible plain-text tool output");
            return (None, diagnostics);
        }
        let data = call_compress(
            client,
            &url,
            &Value::Array(tool_outputs.messages.clone()),
            &model,
            timeout_ms,
            compress_user_messages,
            &mut diagnostics,
        )
        .await;
        let Some(data) = data else {
            return (None, diagnostics);
        };
        if !apply_tool_output_text(
            body,
            &tool_outputs,
            prop(&data, "messages").unwrap_or(&Value::Null),
            &mut diagnostics,
        ) {
            return (None, diagnostics);
        }
        diagnostics
            .as_object_mut()
            .unwrap()
            .insert("after".to_string(), capture_size_snapshot(body));
        return (Some(data), diagnostics);
    }

    // Claude projection.
    if format == "claude" {
        let Some(projection) = collect_claude_messages(body) else {
            set_diagnostic(
                &mut diagnostics,
                "Claude request has no eligible text content",
            );
            return (None, diagnostics);
        };
        let data = call_compress(
            client,
            &url,
            &Value::Array(projection.messages.clone()),
            &model,
            timeout_ms,
            compress_user_messages,
            &mut diagnostics,
        )
        .await;
        let Some(data) = data else {
            return (None, diagnostics);
        };
        if !apply_projected(
            body,
            &projection,
            prop(&data, "messages").unwrap_or(&Value::Null),
            &mut diagnostics,
            "Claude",
        ) {
            return (None, diagnostics);
        }
        diagnostics
            .as_object_mut()
            .unwrap()
            .insert("after".to_string(), capture_size_snapshot(body));
        return (Some(data), diagnostics);
    }

    // OpenAI Responses shape: translate to OpenAI, compress,
    // translate back (`#1998`).
    if format == "openai-responses" {
        if has_unsafe_responses_input(body) {
            set_diagnostic(
                &mut diagnostics,
                "skipped: openai-responses tool/reasoning input is not safe to compress",
            );
            return (None, diagnostics);
        }
        let empty = json!({});
        let model_v = json!(model);
        let stream_v = json!(false);
        let oai = match openproxy_translate::responses::openai_responses_request::openai_responses_to_open_ai_request(
            &model_v, body, &stream_v, &empty, &empty,
        ) {
            Ok(v) => v,
            Err(e) => {
                set_diagnostic(&mut diagnostics, &format!("unexpected error: {e}"));
                return (None, diagnostics);
            }
        };
        let Some(oai_messages) = prop(&oai, "messages").and_then(Value::as_array).cloned() else {
            set_diagnostic(
                &mut diagnostics,
                "openai-responses request did not translate to messages[]",
            );
            return (None, diagnostics);
        };
        let data = call_compress(
            client,
            &url,
            &Value::Array(oai_messages),
            &model,
            timeout_ms,
            compress_user_messages,
            &mut diagnostics,
        )
        .await;
        let Some(data) = data else {
            return (None, diagnostics);
        };
        let mut rebuilt = oai.clone();
        if let Some(obj) = rebuilt.as_object_mut() {
            obj.remove("input");
            obj.insert(
                "messages".to_string(),
                prop(&data, "messages").cloned().unwrap_or(Value::Null),
            );
        }
        match openproxy_translate::responses::openai_responses_request::openai_to_open_ai_responses_request(
            &model_v, &rebuilt, &stream_v, &empty, &empty,
        ) {
            Ok(responses_body) => {
                if let Some(input) = prop(&responses_body, "input").and_then(Value::as_array).cloned()
                    && let Some(obj) = body.as_object_mut()
                {
                    obj.insert("input".to_string(), Value::Array(input));
                }
            }
            Err(e) => {
                set_diagnostic(&mut diagnostics, &format!("unexpected error: {e}"));
                return (None, diagnostics);
            }
        }
        diagnostics
            .as_object_mut()
            .unwrap()
            .insert("after".to_string(), capture_size_snapshot(body));
        return (Some(data), diagnostics);
    }

    // Kiro projection.
    if format == "kiro" {
        let Some(projection) = collect_kiro_messages(body) else {
            set_diagnostic(
                &mut diagnostics,
                "Kiro request did not project to messages[]",
            );
            return (None, diagnostics);
        };
        let data = call_compress(
            client,
            &url,
            &Value::Array(projection.messages.clone()),
            &model,
            timeout_ms,
            compress_user_messages,
            &mut diagnostics,
        )
        .await;
        let Some(data) = data else {
            return (None, diagnostics);
        };
        if !apply_projected(
            body,
            &projection,
            prop(&data, "messages").unwrap_or(&Value::Null),
            &mut diagnostics,
            "Kiro",
        ) {
            return (None, diagnostics);
        }
        diagnostics
            .as_object_mut()
            .unwrap()
            .insert("after".to_string(), capture_size_snapshot(body));
        return (Some(data), diagnostics);
    }

    // CommandCode projection.
    if format == "commandcode" {
        let Some(projection) = collect_commandcode_messages(body) else {
            set_diagnostic(
                &mut diagnostics,
                "CommandCode request did not project to messages[]",
            );
            return (None, diagnostics);
        };
        let data = call_compress(
            client,
            &url,
            &Value::Array(projection.messages.clone()),
            &model,
            timeout_ms,
            compress_user_messages,
            &mut diagnostics,
        )
        .await;
        let Some(data) = data else {
            return (None, diagnostics);
        };
        if !apply_projected(
            body,
            &projection,
            prop(&data, "messages").unwrap_or(&Value::Null),
            &mut diagnostics,
            "CommandCode",
        ) {
            return (None, diagnostics);
        }
        diagnostics
            .as_object_mut()
            .unwrap()
            .insert("after".to_string(), capture_size_snapshot(body));
        return (Some(data), diagnostics);
    }

    // OpenAI shape: messages/input go straight to the proxy.
    let key = if prop(body, "messages").is_some_and(Value::is_array) {
        Some("messages")
    } else if prop(body, "input").is_some_and(Value::is_array) {
        Some("input")
    } else {
        None
    };
    let Some(key) = key else {
        set_diagnostic(
            &mut diagnostics,
            &format!(
                "unsupported {} request shape",
                if format.is_empty() {
                    "unknown".to_string()
                } else {
                    format
                }
            ),
        );
        return (None, diagnostics);
    };
    let payload = prop(body, key).cloned().unwrap_or(Value::Null);
    let data = call_compress(
        client,
        &url,
        &payload,
        &model,
        timeout_ms,
        compress_user_messages,
        &mut diagnostics,
    )
    .await;
    let Some(data) = data else {
        return (None, diagnostics);
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            key.to_string(),
            prop(&data, "messages").cloned().unwrap_or(Value::Null),
        );
    }
    diagnostics
        .as_object_mut()
        .unwrap()
        .insert("after".to_string(), capture_size_snapshot(body));
    (Some(data), diagnostics)
}

fn headroom_client() -> reqwest::Client {
    reqwest::Client::new()
}

/// Port of `compressWithHeadroom` (`open-sse/rtk/headroom.js`) —
/// POSTs the body to the Headroom proxy. Fail-open: returns the
/// proxy response data, or `null` on any error (body untouched).
/// Diagnostics are available via `compress_with_headroom_detailed`.
pub async fn compress_with_headroom(
    body: &mut serde_json::Value,
    arg1: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let client = headroom_client();
    let (data, _) = compress_with_headroom_detailed(body, arg1, &client).await;
    Ok(data.unwrap_or(Value::Null))
}

/// The pxpipe image transform, injected by the host (`pxpipe.js`:
/// `opts.transform` is host-injected so open-sse stays free of
/// filesystem/install concerns). Input is the JSON-encoded body;
/// output is the transformed body bytes (or `applied: false`).
pub struct PxpipeTransformResult {
    pub applied: bool,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub body: Option<Vec<u8>>,
    pub info: Value,
    pub cache_owns_control: bool,
}

pub trait PxpipeTransform: Send + Sync {
    fn transform(
        &self,
        body_bytes: &[u8],
        model: &str,
        min_compress_chars: usize,
    ) -> Result<PxpipeTransformResult, String>;
}

fn pxpipe_skipped(reason: &str, extra: Value) -> Value {
    let mut summary = json!({"applied": false, "reason": reason});
    if let (Some(s), Some(e)) = (summary.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            s.insert(k.clone(), v.clone());
        }
    }
    json!({"body": Value::Null, "summary": summary})
}

fn est_tokens(chars: usize) -> i64 {
    (chars as f64 / PXPIPE_EST_CHARS_PER_TOKEN).round() as i64
}

/// Port of `compressWithPxpipe` (`open-sse/rtk/pxpipe.js`) over an
/// injected transform. `transform: None` is the JS "transform is not
/// a function" case → `skipped("not_installed")`. The transform runs
/// on a detached thread so the timeout race can discard a slow
/// result (JS `Promise.race`); the input body is never mutated.
pub async fn compress_with_pxpipe_with_transform(
    body: serde_json::Value,
    arg1: Option<serde_json::Value>,
    transform: Option<std::sync::Arc<dyn PxpipeTransform>>,
) -> Result<serde_json::Value, String> {
    let opts = arg1.unwrap_or_else(|| json!({}));
    if !prop(&opts, "enabled").is_some_and(js_truthy) {
        return Ok(pxpipe_skipped("disabled", json!({})));
    }
    let Some(transform) = transform else {
        return Ok(pxpipe_skipped("not_installed", json!({})));
    };
    if body.is_null() {
        return Ok(pxpipe_skipped("missing_body", json!({})));
    }
    let format = prop(&opts, "format").and_then(Value::as_str).unwrap_or("");
    if format != "claude" {
        return Ok(pxpipe_skipped(
            "unsupported_format",
            json!({"detail": format}),
        ));
    }
    let started = std::time::Instant::now();
    let original_chars = json_bytes(&body);
    let threshold = match prop(&opts, "minChars").and_then(Value::as_f64) {
        Some(n) if n > 0.0 => n as usize,
        _ => PXPIPE_DEFAULT_MIN_CHARS,
    };
    if original_chars < threshold {
        return Ok(pxpipe_skipped(
            "below_threshold",
            json!({"originalChars": original_chars, "threshold": threshold}),
        ));
    }
    let model = prop(&opts, "model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let budget_ms = match prop(&opts, "timeoutMs").and_then(Value::as_f64) {
        Some(n) if n > 0.0 => n as u64,
        _ => PXPIPE_DEFAULT_TIMEOUT_MS,
    };
    let encoded = serde_json::to_vec(&body).unwrap_or_default();
    // The transform is local CPU work and cannot be aborted; race a
    // timer and discard the result if it loses (input never mutated).
    // A detached thread + channel: the wait is bounded by the budget
    // even when the transform runs long.
    let (tx, rx) = std::sync::mpsc::channel::<Result<PxpipeTransformResult, String>>();
    let transform_owned = transform.clone();
    std::thread::spawn(move || {
        let _ = tx.send(transform_owned.transform(&encoded, &model, threshold));
    });
    let run = rx.recv_timeout(std::time::Duration::from_millis(budget_ms));
    let result = match run {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            return Ok(pxpipe_skipped(
                "transform_error",
                json!({"detail": e, "originalChars": original_chars, "durationMs": started.elapsed().as_millis() as u64}),
            ));
        }
        Err(_) => {
            return Ok(pxpipe_skipped(
                "timeout",
                json!({"originalChars": original_chars, "durationMs": started.elapsed().as_millis() as u64}),
            ));
        }
    };
    if !result.applied {
        return Ok(pxpipe_skipped(
            result.reason.as_deref().unwrap_or("passthrough"),
            json!({
                "detail": result.detail,
                "originalChars": original_chars,
                "durationMs": started.elapsed().as_millis() as u64,
            }),
        ));
    }
    let Some(new_bytes) = result.body else {
        return Ok(pxpipe_skipped(
            "transform_error",
            json!({"detail": "transform applied without a body", "originalChars": original_chars, "durationMs": started.elapsed().as_millis() as u64}),
        ));
    };
    let new_body: Value = match serde_json::from_slice(&new_bytes) {
        Ok(v) => v,
        Err(e) => {
            return Ok(pxpipe_skipped(
                "transform_error",
                json!({"detail": e.to_string(), "originalChars": original_chars, "durationMs": started.elapsed().as_millis() as u64}),
            ));
        }
    };
    let compressed_body_chars = json_bytes(&new_body);
    let info = &result.info;
    let imaged_chars = prop(info, "compressedChars")
        .and_then(Value::as_u64)
        .unwrap_or(0) as i64;
    let image_tokens_est = prop(info, "imageTokens")
        .and_then(Value::as_u64)
        .map(|n| n as i64)
        .or_else(|| {
            prop(info, "imagePixels")
                .and_then(Value::as_f64)
                .map(|p| (p / 750.0).round() as i64)
        })
        .unwrap_or_else(|| {
            prop(info, "imageCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as i64
                * 4761
        });
    let tokens_before_est = prop(info, "baselineTokens")
        .and_then(Value::as_u64)
        .map(|n| n as i64)
        .unwrap_or_else(|| est_tokens(original_chars));
    let tokens_after_est =
        est_tokens(original_chars.saturating_sub(imaged_chars as usize)) + image_tokens_est;
    let tokens_saved_est = (tokens_before_est - tokens_after_est).max(0);
    let saved_pct = if tokens_before_est > 0 {
        ((tokens_saved_est as f64 / tokens_before_est as f64) * 100.0 * 100.0).round() / 100.0
    } else {
        0.0
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    Ok(json!({
        "body": new_body,
        "summary": {
            "applied": true,
            "reason": "applied",
            "originalChars": original_chars,
            "compressedBodyChars": compressed_body_chars,
            "imagedChars": imaged_chars,
            "imageCount": prop(info, "imageCount").cloned().unwrap_or(json!(0)),
            "imageBytes": prop(info, "imageBytes").cloned().unwrap_or(json!(0)),
            "tokensBeforeEst": tokens_before_est,
            "tokensAfterEst": tokens_after_est,
            "durationMs": duration_ms,
            "cacheOwnsControl": result.cache_owns_control,
            "tokensSavedEst": tokens_saved_est,
            "savedPct": saved_pct,
        },
    }))
}

/// Port of `compressWithPxpipe` (`open-sse/rtk/pxpipe.js`) — runs the
/// pxpipe image transform. Without an injected transform there is
/// nothing to run (`skipped("not_installed")`); use
/// `compress_with_pxpipe_with_transform` to inject one.
pub async fn compress_with_pxpipe(
    body: serde_json::Value,
    arg1: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    compress_with_pxpipe_with_transform(body, arg1, None).await
}

/// Port of `formatPxpipeLog` (`open-sse/rtk/pxpipe.js:100`).
pub fn format_pxpipe_log_value(summary: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&summary) {
        return Ok(Value::Null);
    }
    let applied = prop(&summary, "applied");
    if !applied.is_some_and(js_truthy) {
        return Ok(Value::Null);
    }
    let get = |k: &str| -> String {
        match prop(&summary, k) {
            Some(v) => js_to_string(v),
            None => "undefined".to_string(),
        }
    };
    Ok(Value::String(format!(
        "imaged {}ch → {} image(s) | est {}→{} tokens (-{}%) | {}ms",
        get("imagedChars"),
        get("imageCount"),
        get("tokensBeforeEst"),
        get("tokensAfterEst"),
        get("savedPct"),
        get("durationMs")
    )))
}

// ---------------------------------------------------------------------------
// Autodetect / registry / custom-prompt injection.
// ---------------------------------------------------------------------------

/// The twelve RTK filter names, in `FILTERS` order (`constants.js`):
/// git-diff, git-status, git-log, grep, find, ls, tree, dedup-log,
/// smart-truncate, read-numbered, search-list, build-output.
const FILTER_NAMES: [&str; 12] = [
    "git-diff",
    "git-status",
    "git-log",
    "grep",
    "find",
    "ls",
    "tree",
    "dedup-log",
    "smart-truncate",
    "read-numbered",
    "search-list",
    "build-output",
];

/// Port of `autoDetectFilter` (`open-sse/rtk/autodetect.js`) — the JS
/// returns a filter function; here the detected filter *name* as a
/// string, or `null` when nothing matches (or `text` is not a string).
pub fn auto_detect_filter(text: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(s) = text.as_str() else {
        return Ok(Value::Null);
    };
    Ok(match crate::rtk_autodetect::auto_detect_filter_name(s) {
        Some(filter) => Value::String(filter.as_str().to_string()),
        None => Value::Null,
    })
}

/// Port of `injectCustomPrompt` (`open-sse/rtk/customPrompt.js`):
/// inject `text` into `body`'s system message via the shared
/// `injectSystemPrompt`. Returns `false` (body untouched) when `text`
/// is not a string or is blank; otherwise applies and returns `true`.
pub fn inject_custom_prompt(
    body: &mut serde_json::Value,
    format: &serde_json::Value,
    text: &serde_json::Value,
) -> Result<bool, String> {
    let Some(s) = text.as_str() else {
        return Ok(false);
    };
    if s.trim().is_empty() {
        return Ok(false);
    }
    let fmt = format.as_str();
    crate::rtk_system_inject::inject_system_prompt(body, fmt, text);
    Ok(true)
}

/// Port of `resolveFilter` (`open-sse/rtk/registry.js`) — the JS
/// returns the filter function for `name`; here the name itself when
/// it is one of the twelve registry names, else `null`.
pub fn resolve_filter(name: serde_json::Value) -> Result<serde_json::Value, String> {
    match name.as_str() {
        Some(s) if FILTER_NAMES.contains(&s) => Ok(Value::String(s.to_string())),
        _ => Ok(Value::Null),
    }
}

/// Port of `allFilters` (`open-sse/rtk/registry.js`) — the twelve
/// registry names (keys are the contract), each mapping to itself,
/// in `constants.js` `FILTERS` order.
pub fn all_filters() -> Result<serde_json::Value, String> {
    let mut map = serde_json::Map::new();
    for name in FILTER_NAMES {
        map.insert(name.to_string(), Value::String(name.to_string()));
    }
    Ok(Value::Object(map))
}

/// Apply the named RTK filter (`rtk_filters`) to `text`. Returns
/// `None` for unknown names. `git-diff`/`git-log` use their JS
/// default line caps (`None`).
pub fn apply_filter(name: &str, text: &str) -> Option<String> {
    use crate::rtk_filters as f;
    match name {
        "git-log" => Some(f::git_log(text, None)),
        "git-diff" => Some(f::git_diff(text, None)),
        "git-status" => Some(f::git_status(text)),
        "build-output" => Some(f::build_output(text)),
        "grep" => Some(f::grep(text)),
        "find" => Some(f::find(text)),
        "tree" => Some(f::tree(text)),
        "ls" => Some(f::ls(text)),
        "search-list" => Some(f::search_list(text)),
        "read-numbered" => Some(f::read_numbered(text)),
        "dedup-log" => Some(f::dedup_log(text)),
        "smart-truncate" => Some(f::smart_truncate(text)),
        _ => None,
    }
}

// ---- typed wrappers ----
// The Value-formatters above are the implementation; the typed API
// below collapses their `Value::String`/`Value::Null` results (and
// `minShrinkRatio`'s default) to `Option<String>`/`Option<&Value>`.
//
// Documented divergences (`INTENTIONAL_CHANGE` candidates — see
// docs/migration/real-crate-migration.md):
// - **Wire-marker objects** (`{"$undefined":…}`, `{"$num":…}`,
//   `{"$utf16":…}`, `{"$bytes":…}`, `{"$map":…}`, `{"$set":…}`,
//   `{"$function":…}`) are a transport artifact the typed API treats
//   as ordinary marker-aware values via `js`/`port` helpers;
//   plain-JSON callers never produce them.
// - **`min_shrink_ratio`** is `Option<&Value>`: `None` models JS
//   `undefined` (the `= 0.05` default applies); `Some(Value::Null)`
//   models JS `null` → `Number(null)` → `0`, matching the original.

/// `port::` returns `Value::String` or `Value::Null` for the log
/// formatters; collapse that to the typed `Option<String>` (`None` ≡
/// JS `null`).
fn string_or_null(v: Value, fname: &str) -> Result<Option<String>, String> {
    match v {
        Value::String(s) => Ok(Some(s)),
        Value::Null => Ok(None),
        other => Err(format!(
            "rtk: {fname} returned a non-string/non-null value: {other}"
        )),
    }
}

/// `formatRtkLog(stats)` → the `[RTK] saved …` log line, or `None`
/// (JS `null`) when there is nothing to report.
///
/// Port of `formatRtkLog` (`open-sse/rtk/index.js:149`).
pub fn format_rtk_log(stats: &Value) -> Result<Option<String>, String> {
    string_or_null(format_rtk_log_value(stats.clone())?, "formatRtkLog")
}

/// `formatHeadroomLog(stats)` → the `reported token delta=…` log line,
/// or `None` (JS `null`) when `stats` is falsy.
///
/// Port of `formatHeadroomLog` (`open-sse/rtk/headroom.js:526`).
pub fn format_headroom_log(stats: &Value) -> Result<Option<String>, String> {
    string_or_null(
        format_headroom_log_value(stats.clone())?,
        "formatHeadroomLog",
    )
}

/// `formatHeadroomSizeLog(diagnostics)` → the `body=…B→…B …` size
/// diagnostics line. Returns `Some("")` (JS `""`, not `null`) when the
/// before/after snapshots are missing or falsy.
///
/// Port of `formatHeadroomSizeLog` (`open-sse/rtk/headroom.js:535`).
pub fn format_headroom_size_log(diagnostics: &Value) -> Result<Option<String>, String> {
    string_or_null(
        format_headroom_size_log_value(diagnostics.clone())?,
        "formatHeadroomSizeLog",
    )
}

/// `isHeadroomPhantomSavings(stats, diagnostics, minShrinkRatio)` →
/// whether reported token savings came with no real byte shrink.
///
/// `min_shrink_ratio`: `None` ≡ JS `undefined` (default `0.05` applies);
/// `Some(v)` is the raw JS value (`null` → `Number(null)` → `0`).
///
/// Port of `isHeadroomPhantomSavings` (`open-sse/rtk/headroom.js:545`).
pub fn is_headroom_phantom_savings(
    stats: &Value,
    diagnostics: &Value,
    min_shrink_ratio: Option<&Value>,
) -> Result<bool, String> {
    let msr = min_shrink_ratio
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    match is_headroom_phantom_savings_value(stats.clone(), diagnostics.clone(), msr)? {
        Value::Bool(b) => Ok(b),
        other => Err(format!(
            "rtk: isHeadroomPhantomSavings returned a non-boolean value: {other}"
        )),
    }
}

/// `formatPxpipeLog(summary)` → the `imaged …ch → …` log line, or `None`
/// (JS `null`) when the summary is absent or `applied` is falsy.
///
/// Port of `formatPxpipeLog` (`open-sse/rtk/pxpipe.js:100`).
pub fn format_pxpipe_log(summary: &Value) -> Result<Option<String>, String> {
    string_or_null(format_pxpipe_log_value(summary.clone())?, "formatPxpipeLog")
}
