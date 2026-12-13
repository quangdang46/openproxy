//! The Rust port of `open-sse/utils/streamHelpers.js`.
//!
//! SSE line parsing, chunk-value checks, stream tool-call id repair,
//! invalid-id repair, SSE formatting, and stream error bytes. `Date.now()`
//! fallbacks use the system clock (nondeterministic — verified by smoke,
//! excluded from recorded diff like `sessionManager`).

use serde_json::Value;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// JS value helpers
// ---------------------------------------------------------------------------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn as_bytes(v: &Value) -> Option<Vec<u8>> {
    marker(v, "$bytes")?.as_array().map(|a| {
        a.iter()
            .filter_map(|x| x.as_u64().map(|n| n as u8))
            .collect()
    })
}

/// JS truthiness for wire values.
fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0 && !x.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.contains_key("$num")
                && let Some(n) = js_values::js::as_number(v)
            {
                return n != 0.0 && !n.is_nan();
            }
            true
        }
    }
}

const JS_WS: &[char] = &[
    ' ', '\t', '\n', '\r', '\u{0b}', '\u{0c}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}',
    '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}',
    '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}',
];

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c| JS_WS.contains(&c))
}

/// `String(v)` for template interpolation / property keys.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if is_undef(v) {
                return "undefined".into();
            }
            if let Some(units) = js_values::js::string_units(v) {
                return String::from_utf16_lossy(&units);
            }
            if let Some(n) = js_values::js::as_number(v) {
                return js_values::js::number_to_string(n);
            }
            if let Some(b) = as_bytes(v) {
                return b
                    .iter()
                    .map(|b| b.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
            }
            if marker(v, "$date").is_some() {
                return "Invalid Date".into(); // approximation; rare in this module
            }
            if marker(v, "$map").is_some() {
                return "[object Map]".into();
            }
            if marker(v, "$set").is_some() {
                return "[object Set]".into();
            }
            if marker(v, "$bigint").is_some() {
                return marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .unwrap_or_default()
                    .to_string();
            }
            "[object Object]".into()
        }
    }
}

/// A wire string value (plain or `$utf16`) → Rust String. Non-strings → None.
fn as_js_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
        _ => None,
    }
}

/// `v.length` as a JS number-ish for `> 0` / `< 8` comparisons.
fn js_length(v: &Value) -> Option<f64> {
    match v {
        Value::String(_) => as_js_string(v).map(|s| s.encode_utf16().count() as f64),
        Value::Array(a) => Some(a.len() as f64),
        Value::Object(o) => {
            if o.len() == 1
                && let Some(units) = js_values::js::string_units(v)
            {
                return Some(units.len() as f64);
            }
            let l = o.get("length")?;
            Some(to_number(l))
        }
        _ => None,
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn base36(mut n: u64) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut s = Vec::new();
    while n > 0 {
        s.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
    }
    s.iter().rev().collect()
}

// ---------------------------------------------------------------------------
// JS JSON.stringify (markers included) — same engine as rust/sse
// ---------------------------------------------------------------------------

fn write_json(v: &Value, out: &mut String) -> Result<(), String> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                out.push_str(&js_values::js::number_to_string(f));
            } else {
                out.push_str("null");
            }
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if is_undef(item) {
                    out.push_str("null");
                } else {
                    write_json(item, out)?;
                }
            }
            out.push(']');
        }
        Value::Object(o) => {
            if let Some(b) = as_bytes(v) {
                out.push('{');
                for (i, byte) in b.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{i}\":{byte}"));
                }
                out.push('}');
                return Ok(());
            }
            if o.len() == 1 {
                if marker(v, "$bigint").is_some() {
                    return Err("TypeError: Do not know how to serialize a BigInt".into());
                }
                // Revived non-JSON types: Date → ISO (toJSON) or null;
                // Map/Set → "{}"; Buffer → {"type":"Buffer","data":[…]}.
                if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                    if d == "Invalid" {
                        out.push_str("null");
                    } else if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(d) {
                        out.push_str(
                            &serde_json::to_string(
                                &dt.with_timezone(&chrono::Utc)
                                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                                    .to_string(),
                            )
                            .unwrap_or_default(),
                        );
                    } else {
                        out.push_str("null");
                    }
                    return Ok(());
                }
                if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                    out.push_str("{}");
                    return Ok(());
                }
                if let Some(arr) = marker(v, "$buffer").and_then(|b| b.as_array()) {
                    out.push_str("{\"type\":\"Buffer\",\"data\":[");
                    for (i, b) in arr.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        write_json(b, out)?;
                    }
                    out.push_str("]}");
                    return Ok(());
                }
                if let Some(n) = js_values::js::as_number(v) {
                    if n.is_finite() {
                        out.push_str(&js_values::js::number_to_string(n));
                    } else {
                        out.push_str("null");
                    }
                    return Ok(());
                }
                if let Some(s) = js_values::js::string_units(v) {
                    out.push_str(
                        &serde_json::to_string(&String::from_utf16_lossy(&s)).unwrap_or_default(),
                    );
                    return Ok(());
                }
            }
            out.push('{');
            let mut first = true;
            for (k, val) in o {
                if is_undef(val) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_json(val, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `JSON.stringify(v)`; top-level `undefined` → None (callers print "null"
/// or "undefined" per their template).
fn js_json_stringify(v: &Value) -> Result<Option<String>, String> {
    if is_undef(v) {
        return Ok(None);
    }
    let mut out = String::new();
    write_json(v, &mut out)?;
    Ok(Some(out))
}

// ---------------------------------------------------------------------------
// linked as dependencies without leaking their exports)
// ---------------------------------------------------------------------------

static ERROR_TYPES: LazyLock<Vec<(&'static str, &'static str, &'static str)>> =
    LazyLock::new(|| {
        vec![
            ("400", "invalid_request_error", "bad_request"),
            ("401", "authentication_error", "invalid_api_key"),
            ("402", "billing_error", "payment_required"),
            ("403", "permission_error", "insufficient_quota"),
            ("404", "invalid_request_error", "model_not_found"),
            ("406", "invalid_request_error", "model_not_supported"),
            ("429", "rate_limit_error", "rate_limit_exceeded"),
            ("500", "server_error", "internal_server_error"),
            ("502", "server_error", "bad_gateway"),
            ("503", "server_error", "service_unavailable"),
            ("504", "server_error", "gateway_timeout"),
        ]
    });

static DEFAULT_ERROR_MESSAGES: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    vec![
        ("400", "Bad request"),
        ("401", "Invalid API key provided"),
        ("402", "Payment required"),
        ("403", "You exceeded your current quota"),
        ("404", "Model not found"),
        ("406", "Model not supported"),
        ("429", "Rate limit exceeded"),
        ("500", "Internal server error"),
        ("502", "Bad gateway - upstream provider error"),
        ("503", "Service temporarily unavailable"),
        ("504", "Gateway timeout"),
    ]
});

/// JS `ToPropertyKey` → string for plain JSON values.
fn to_key_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    to_key_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(n) = js_values::js::as_number(v) {
                js_values::js::number_to_string(n)
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units).to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS `Number(str)` — trim JS whitespace, empty→0, Infinity (exact case),
/// 0x/0X/0o/0O/0b/0B radix literals, decimal with optional exponent.
fn js_str_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let had_sign = t.starts_with('-') || t.starts_with('+');
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1.0f64, r),
        None => (1.0, t.strip_prefix('+').unwrap_or(t)),
    };
    let is_radix = ["0x", "0X", "0o", "0O", "0b", "0B"]
        .iter()
        .any(|p| rest.starts_with(p));
    if had_sign && is_radix {
        return f64::NAN;
    }
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    let lower = rest.to_ascii_lowercase();
    let (radix, digits) = if let Some(d) = lower.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = lower.strip_prefix("0o") {
        (8, d)
    } else if let Some(d) = lower.strip_prefix("0b") {
        (2, d)
    } else {
        (10, rest)
    };
    if radix != 10 {
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return f64::NAN;
        }
        if let Ok(v) = u128::from_str_radix(digits, radix) {
            return sign * v as f64;
        }
        let mut acc = 0.0f64;
        for c in digits.chars() {
            acc = acc * radix as f64 + c.to_digit(radix).unwrap() as f64;
        }
        return sign * acc;
    }
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        saw_digit = true;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            saw_digit = true;
        }
    }
    if !saw_digit {
        return f64::NAN;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == exp_start {
            return f64::NAN;
        }
        i = j;
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    sign * rest.parse::<f64>().unwrap_or(f64::NAN)
}

/// JS `ToNumber` for arbitrary JSON-representable values.
fn to_number(v: &Value) -> f64 {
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
        Value::String(s) => js_str_to_number(s),
        Value::Array(items) => {
            let joined = items
                .iter()
                .map(|x| match x {
                    Value::Null => String::new(),
                    Value::String(s) => s.clone(),
                    Value::Number(n) => {
                        js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
                    }
                    Value::Bool(b) => b.to_string(),
                    Value::Array(_) | Value::Object(_) => {
                        js_values::js::to_json(x).unwrap_or_default()
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            js_str_to_number(&joined)
        }
        Value::Object(_) => {
            if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else {
                f64::NAN
            }
        }
    }
}

fn build_error_body(status_code: &Value, message: &Value) -> Value {
    let key = to_key_string(status_code);
    let error_info = ERROR_TYPES
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, t, c)| (*t, *c))
        .unwrap_or_else(|| {
            if to_number(status_code) >= 500.0 {
                ("server_error", "internal_server_error")
            } else {
                ("invalid_request_error", "")
            }
        });
    let msg = if js_truthy(message) {
        message.clone()
    } else {
        DEFAULT_ERROR_MESSAGES
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, m)| Value::String((*m).to_string()))
            .unwrap_or_else(|| Value::String("An error occurred".to_string()))
    };
    serde_json::json!({
        "error": {
            "message": msg,
            "type": error_info.0,
            "code": error_info.1,
        }
    })
}

// ---------------------------------------------------------------------------
// parseSSELine
// ---------------------------------------------------------------------------

/// JS `JSON.parse` via serde_json (strict JSON; trailing whitespace ok).
fn json_parse(s: &str) -> Option<Value> {
    serde_json::from_str::<Value>(s).ok()
}

/// Port of `parseSSELine` (`streamHelpers.js:9`). `format` default `null`;
/// `undefined`/`null` are equivalent here (only `=== "ollama"` matters).
pub fn parse_sse_line(line: Value, format: Option<Value>) -> Result<Value, String> {
    let format = format.unwrap_or_else(js_values::js::undefined);
    let fmt_ollama = as_js_string(&format).as_deref() == Some("ollama");

    // `if (!line) return null`
    if !js_truthy(&line) {
        return Ok(Value::Null);
    }
    // `line.trim()` / `line.charCodeAt` require a string (or $utf16 marker).
    let Some(line_str) = as_js_string(&line) else {
        return Err(if fmt_ollama {
            "TypeError: line.trim is not a function".to_string()
        } else {
            "TypeError: line.charCodeAt is not a function".to_string()
        });
    };

    if fmt_ollama {
        let trimmed = js_trim(&line_str);
        if trimmed.starts_with('{') {
            return Ok(json_parse(trimmed).unwrap_or(Value::Null));
        }
        return Ok(Value::Null);
    }

    // `line.charCodeAt(0) !== 100` — first UTF-16 code unit must be 'd'.
    let first = line_str.encode_utf16().next().unwrap_or(0);
    if first != 100 {
        return Ok(Value::Null);
    }
    // `line.slice(5)` — UTF-16 code-unit slice.
    let units: Vec<u16> = line_str.encode_utf16().collect();
    let data = if units.len() > 5 {
        String::from_utf16_lossy(&units[5..])
    } else {
        String::new()
    };
    let data = js_trim(&data).to_string();
    if data == "[DONE]" {
        return Ok(serde_json::json!({ "done": true }));
    }
    // JSON.parse failure → console.warn (dropped: stdout side effect) + null.
    Ok(json_parse(&data).unwrap_or(Value::Null))
}

// ---------------------------------------------------------------------------
// hasValuableContent
// ---------------------------------------------------------------------------

fn prop<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    obj.as_object()?.get(key)
}

/// `delta.content && delta.content !== ""` ≡ truthy ( "" is falsy anyway ).
fn delta_has_content(delta: &Value, key: &str) -> bool {
    prop(delta, key).map(js_truthy).unwrap_or(false)
}

/// Port of `hasValuableContent` (`streamHelpers.js:42`).
pub fn has_valuable_content(chunk: Value, format: Value) -> Result<Value, String> {
    let fmt = as_js_string(&format);
    let is_openai = fmt.as_deref() == Some("openai");
    let is_claude = fmt.as_deref() == Some("claude");

    if is_openai {
        // `chunk.choices?.[0]?.delta` — `chunk.choices` throws on null/undefined.
        if matches!(chunk, Value::Null) {
            return Err("TypeError: Cannot read properties of null (reading 'choices')".into());
        }
        if is_undef(&chunk) {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'choices')".into(),
            );
        }
        let choices = prop(&chunk, "choices");
        let first = choices.and_then(|c| match c {
            Value::Array(a) => a.first(),
            Value::Object(o) => o.get("0"),
            _ => None,
        });
        let delta = first.and_then(|c| prop(c, "delta"));
        if let Some(d) = delta
            && js_truthy(d)
        {
            // `a && a !== ""` → falsy operand itself, else `true`.
            let and_neq = |v: Option<&Value>| -> Value {
                match v {
                    Some(x) if js_truthy(x) => Value::Bool(true),
                    Some(x) => x.clone(),
                    None => js_values::js::undefined(),
                }
            };
            let operands = [
                and_neq(prop(d, "content")),
                and_neq(prop(d, "reasoning_content")),
                // `delta.tool_calls && delta.tool_calls.length > 0`
                match prop(d, "tool_calls") {
                    Some(tc) if js_truthy(tc) => {
                        Value::Bool(js_length(tc).map(|l| l > 0.0).unwrap_or(false))
                    }
                    Some(tc) => tc.clone(),
                    None => js_values::js::undefined(),
                },
                first
                    .and_then(|c| prop(c, "finish_reason"))
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined),
                prop(d, "role")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined),
            ];
            // `||` chain: first truthy operand's value, else the last one.
            let mut result = operands[4].clone();
            for op in &operands {
                if js_truthy(op) {
                    result = op.clone();
                    break;
                }
            }
            return Ok(result);
        }
        // delta falsy → falls through to `return true` (format!=='claude').
        return Ok(Value::Bool(true));
    }

    if is_claude {
        // `chunk.type` throws on null/undefined.
        if matches!(chunk, Value::Null) {
            return Err("TypeError: Cannot read properties of null (reading 'type')".into());
        }
        if is_undef(&chunk) {
            return Err("TypeError: Cannot read properties of undefined (reading 'type')".into());
        }
        let is_cbd =
            matches!(prop(&chunk, "type"), Some(Value::String(s)) if s == "content_block_delta");
        let delta = prop(&chunk, "delta");
        let has_text = delta.map(|d| delta_has_content(d, "text")).unwrap_or(false);
        let has_thinking = delta
            .map(|d| delta_has_content(d, "thinking"))
            .unwrap_or(false);
        let has_json = delta
            .map(|d| delta_has_content(d, "partial_json"))
            .unwrap_or(false);
        if is_cbd && !has_text && !has_thinking && !has_json {
            return Ok(Value::Bool(false));
        }
        return Ok(Value::Bool(true));
    }

    Ok(Value::Bool(true))
}

// ---------------------------------------------------------------------------
// ensureStreamToolCallIds — mutation via edits replay
// ---------------------------------------------------------------------------

struct SeenMap {
    pairs: Vec<(Value, Value)>,
}

impl SeenMap {
    /// `seenIds` must be a Map (`$map` marker). Other values throw the same
    /// TypeError V8 raises on `.get`/`.set`.
    fn get_method_err(v: &Value, method: &str) -> String {
        if matches!(v, Value::Null) {
            format!("TypeError: Cannot read properties of null (reading '{method}')")
        } else if is_undef(v) {
            format!("TypeError: Cannot read properties of undefined (reading '{method}')")
        } else {
            format!("TypeError: seenIds.{method} is not a function")
        }
    }

    fn from_wire(v: &Value) -> Result<Self, String> {
        if let Some(arr) = marker(v, "$map").and_then(|m| m.as_array()) {
            let mut pairs = Vec::new();
            for entry in arr {
                if let Value::Array(kv) = entry
                    && kv.len() == 2
                {
                    pairs.push((kv[0].clone(), kv[1].clone()));
                }
            }
            return Ok(SeenMap { pairs });
        }
        // Validated lazily — seenIds is only touched inside the loop.
        Ok(SeenMap { pairs: Vec::new() })
    }

    fn is_map(v: &Value) -> bool {
        marker(v, "$map").is_some()
    }

    /// SameValueZero approximation: numbers (NaN/-0 equal), strings, bools,
    /// null; objects compared structurally (JS uses identity — documented
    /// limitation for object keys).
    fn key_eq(a: &Value, b: &Value) -> bool {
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
            (Value::Array(x), Value::Array(y)) => x == y,
            (Value::Object(x), Value::Object(y)) => x == y,
            _ => false,
        }
    }

    fn get(&self, key: &Value) -> Option<&Value> {
        self.pairs
            .iter()
            .rev()
            .find(|(k, _)| Self::key_eq(k, key))
            .map(|(_, v)| v)
    }

    fn set(&mut self, key: Value, val: Value) {
        if let Some(slot) = self
            .pairs
            .iter_mut()
            .rev()
            .find(|(k, _)| Self::key_eq(k, &key))
        {
            slot.1 = val;
        } else {
            self.pairs.push((key, val));
        }
    }
}

fn fallback_tool_call_id(index: Option<&Value>) -> String {
    let now = now_millis();
    match index {
        None => format!("call_{now}"),
        Some(v) => format!("call_{}_{now}", js_to_string(v)),
    }
}

struct EnsureResult {
    changed: bool,
    tc_ids: Vec<Value>,
    seen: Vec<(Value, Value)>,
}

fn ensure_core(chunk: &Value, seen_ids: &Value) -> Result<EnsureResult, String> {
    let mut res = EnsureResult {
        changed: false,
        tc_ids: Vec::new(),
        seen: Vec::new(),
    };
    // `!chunk?.choices?.length` → false. Optional chaining: null/undefined
    // chunk short-circuits; everything else reads `.choices?.length`.
    let choices = match chunk {
        Value::Null => return Ok(res),
        v if is_undef(v) => return Ok(res),
        v => prop(v, "choices"),
    };
    let Some(choices) = choices else {
        // `chunk.choices` undefined → `?.length` → undefined → falsy.
        return Ok(res);
    };
    // `chunk.choices?.length` — raw truthiness of the length value.
    let len_truthy = match choices {
        Value::Array(a) => !a.is_empty(),
        Value::String(s) => !s.is_empty(),
        Value::Object(o) if o.len() == 1 => {
            if js_values::js::string_units(choices).is_some() {
                // $utf16 string → utf16 length.
                js_values::js::string_units(choices)
                    .map(|u| !u.is_empty())
                    .unwrap_or(false)
            } else if marker(choices, "$map").is_some()
                || marker(choices, "$set").is_some()
                || marker(choices, "$undefined").is_some()
                || marker(choices, "$num").is_some()
                || marker(choices, "$bigint").is_some()
            {
                // Revived Map/Set/undefined/number/bigint: `.length` is
                // undefined (number) / absent → falsy.
                false
            } else if marker(choices, "$bytes").is_some() {
                as_bytes(choices).map(|b| !b.is_empty()).unwrap_or(false)
            } else {
                o.get("length").map(js_truthy).unwrap_or(false)
            }
        }
        Value::Object(o) => o.get("length").map(js_truthy).unwrap_or(false),
        _ => false,
    };
    if !len_truthy {
        return Ok(res);
    }

    // `for (const choice of chunk.choices)` — must be iterable.
    let choice_vals: Vec<Value> = match choices {
        Value::Array(a) => a.clone(),
        Value::String(s) => s
            .encode_utf16()
            .map(|u| Value::String(String::from_utf16_lossy(&[u])))
            .collect(),
        Value::Object(_) if marker(choices, "$set").is_some() => marker(choices, "$set")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default(),
        Value::Object(_) if marker(choices, "$bytes").is_some() => as_bytes(choices)
            .unwrap_or_default()
            .into_iter()
            .map(Value::from)
            .collect(),
        Value::Object(_) if marker(choices, "$map").is_some() => {
            // Map iterates [k,v] entries — neither has .delta → all skipped.
            Vec::new()
        }
        _ => {
            return Err("TypeError: chunk.choices is not iterable".into());
        }
    };

    let mut seen = SeenMap::from_wire(seen_ids)?;
    let seen_is_map = SeenMap::is_map(seen_ids);

    for (ci, choice) in choice_vals.iter().enumerate() {
        let calls = prop(choice, "delta").and_then(|d| prop(d, "tool_calls"));
        // `Array.isArray(calls)` — only real arrays (and revived arrays).
        let Some(Value::Array(calls)) = calls else {
            continue;
        };
        for (ti, tc) in calls.iter().enumerate() {
            // `!tc || typeof tc !== "object"` → skip. Revived markers for
            // undefined/number/string/bigint are NOT objects; Date/Map/Set/
            // Buffer/Uint8Array/plain objects/arrays are.
            let is_obj = match tc {
                Value::Null => false,
                Value::Array(_) => true,
                Value::Object(o) => {
                    !(o.len() == 1
                        && (marker(tc, "$undefined").is_some()
                            || marker(tc, "$num").is_some()
                            || marker(tc, "$utf16").is_some()
                            || marker(tc, "$bigint").is_some()))
                }
                _ => false,
            };
            if !is_obj {
                continue;
            }
            let tc_index = prop(tc, "index")
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let index_defined = !is_undef(&tc_index);
            let tc_id = prop(tc, "id");
            let has_id = matches!(tc_id, Some(Value::String(s)) if !s.is_empty())
                || matches!(tc_id, Some(v) if as_js_string(v).map(|s| !s.is_empty()).unwrap_or(false));

            if has_id {
                // `seenIds.set(tc.index, tc.id)` when index defined.
                if index_defined {
                    if !seen_is_map {
                        return Err(SeenMap::get_method_err(seen_ids, "set"));
                    }
                    let id_val = tc_id.cloned().unwrap_or(Value::Null);
                    seen.set(tc_index.clone(), id_val.clone());
                    res.seen.push((tc_index, id_val));
                }
                continue;
            }

            // No id: `known = index!==undefined ? seenIds.get(index) : undefined`
            let known = if index_defined {
                if !seen_is_map {
                    return Err(SeenMap::get_method_err(seen_ids, "get"));
                }
                seen.get(&tc_index).cloned()
            } else {
                None
            };
            let id = match known {
                Some(k) if js_truthy(&k) => k,
                _ => Value::String(fallback_tool_call_id(index_defined.then_some(&tc_index))),
            };
            res.tc_ids.push(serde_json::json!({
                "choice": ci,
                "call": ti,
                "id": id.clone(),
            }));
            res.changed = true;
            if index_defined {
                if !seen_is_map {
                    return Err(SeenMap::get_method_err(seen_ids, "set"));
                }
                seen.set(tc_index.clone(), id.clone());
                res.seen.push((tc_index, id));
            }
        }
    }
    Ok(res)
}

/// Port of `ensureStreamToolCallIds` — returns `changed` (bool) like the
/// original; mutations are exposed via `ensure_stream_tool_call_ids_edits`.
pub fn ensure_stream_tool_call_ids(chunk: Value, seen_ids: Value) -> Result<Value, String> {
    Ok(Value::Bool(ensure_core(&chunk, &seen_ids)?.changed))
}

/// Adapter export: `{ changed, tc_ids: [{choice, call, id}], seen: [[k, v]] }`.
pub fn ensure_stream_tool_call_ids_edits(chunk: Value, seen_ids: Value) -> Result<Value, String> {
    let r = ensure_core(&chunk, &seen_ids)?;
    Ok(serde_json::json!({
        "changed": r.changed,
        "tc_ids": r.tc_ids,
        "seen": r.seen.iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>(),
    }))
}

// ---------------------------------------------------------------------------
// fixInvalidId — mutation via edits replay
// ---------------------------------------------------------------------------

/// `parsed.id && (id==="chat" || id==="completion" || id.length < 8)`
fn needs_fix(parsed: &Value) -> bool {
    let Some(id) = prop(parsed, "id") else {
        return false;
    };
    if !js_truthy(id) {
        return false;
    }
    if matches!(id, Value::String(s) if s == "chat" || s == "completion") {
        return true;
    }
    js_length(id).map(|l| l < 8.0).unwrap_or(false)
}

fn fix_core(parsed: &Value) -> Result<Option<String>, String> {
    // `parsed.id` on null/undefined throws.
    if matches!(parsed, Value::Null) {
        return Err("TypeError: Cannot read properties of null (reading 'id')".into());
    }
    if is_undef(parsed) {
        return Err("TypeError: Cannot read properties of undefined (reading 'id')".into());
    }
    if !needs_fix(parsed) {
        return Ok(None);
    }
    let ext = prop(parsed, "extend_fields");
    let pick = |k: &str| ext.and_then(|e| prop(e, k)).filter(|v| js_truthy(v));
    let fallback = pick("requestId")
        .or_else(|| pick("traceId"))
        .map(js_to_string)
        .unwrap_or_else(|| base36(now_millis()));
    Ok(Some(format!("chatcmpl-{fallback}")))
}

/// Port of `fixInvalidId` — returns `true`/`false` like the original.
pub fn fix_invalid_id(parsed: Value) -> Result<Value, String> {
    Ok(Value::Bool(fix_core(&parsed)?.is_some()))
}

/// Adapter export: `{ changed, id }` — JS assigns `parsed.id = id` when set.
pub fn fix_invalid_id_edits(parsed: Value) -> Result<Value, String> {
    let id = fix_core(&parsed)?;
    Ok(match id {
        Some(id) => serde_json::json!({ "changed": true, "id": id }),
        None => serde_json::json!({ "changed": false }),
    })
}

// ---------------------------------------------------------------------------
// cleanUsagePayload + formatSSE
// ---------------------------------------------------------------------------

/// Returns `(cleaned, changed)` — `changed` mirrors the JS `!==` reference
/// check (true only when the payload was rebuilt).
fn clean_usage_payload(payload: &Value) -> (Value, bool) {
    // `!payload || typeof payload !== "object" || Array.isArray(payload)`
    let is_obj = match payload {
        Value::Null => false,
        Value::Array(_) => false,
        Value::Object(_) => true,
        _ => false,
    };
    if !js_truthy(payload) || !is_obj {
        return (payload.clone(), false);
    }

    let mut cleaned = payload.clone();
    let mut changed = false;

    // `"usage" in cleaned` — own+inherited; JSON objects only have own props.
    let has_usage = cleaned
        .as_object()
        .map(|o| o.contains_key("usage"))
        .unwrap_or(false);
    if has_usage {
        let usage = prop(&cleaned, "usage").cloned().unwrap_or(Value::Null);
        if matches!(usage, Value::Null) {
            // `const { usage, ...rest } = cleaned`
            if let Value::Object(mut o) = cleaned {
                o.shift_remove("usage");
                cleaned = Value::Object(o);
                changed = true;
            }
        } else if matches!(usage, Value::Object(_))
            && !usage.as_array().is_some()
            && prop(&usage, "perf_metrics")
                .map(|p| matches!(p, Value::Null))
                .unwrap_or(false)
        {
            // `typeof usage === "object" && usage.perf_metrics === null`
            // (arrays pass typeof object; `[].perf_metrics` → undefined ≠ null)
            if let (Value::Object(mut co), Value::Object(mut uo)) = (cleaned.clone(), usage.clone())
            {
                uo.shift_remove("perf_metrics");
                co.insert("usage".into(), Value::Object(uo));
                cleaned = Value::Object(co);
                changed = true;
            }
        }
    }

    // `cleaned.response && typeof === "object" && !Array.isArray`
    let resp_ok = prop(&cleaned, "response")
        .map(|r| js_truthy(r) && matches!(r, Value::Object(_)) && !matches!(r, Value::Array(_)))
        .unwrap_or(false);
    if resp_ok {
        let resp = prop(&cleaned, "response").cloned().unwrap_or(Value::Null);
        let (new_resp, resp_changed) = clean_usage_payload(&resp);
        if resp_changed && let Value::Object(mut o) = cleaned {
            o.insert("response".into(), new_resp);
            cleaned = Value::Object(o);
            changed = true;
        }
    }

    (cleaned, changed)
}

/// Port of `formatSSE` (`streamHelpers.js:153`).
pub fn format_sse(data: Value, source_format: Value) -> Result<Value, String> {
    // `data === null || data === undefined` → "data: null\n\n"
    if matches!(data, Value::Null) || is_undef(&data) {
        return Ok(Value::String("data: null\n\n".into()));
    }
    // `data && data.done` → DONE frame
    if js_truthy(&data) && prop(&data, "done").map(js_truthy).unwrap_or(false) {
        return Ok(Value::String("data: [DONE]\n\n".into()));
    }
    // `data && data.event && data.data` → Responses API event frame
    let event = prop(&data, "event");
    let event_data = prop(&data, "data");
    if js_truthy(&data)
        && event.map(js_truthy).unwrap_or(false)
        && event_data.map(js_truthy).unwrap_or(false)
    {
        let (cleaned, _) = clean_usage_payload(&event_data.cloned().unwrap_or(Value::Null));
        let json = js_json_stringify(&cleaned)?.unwrap_or_else(|| "undefined".into());
        return Ok(Value::String(format!(
            "event: {}\ndata: {}\n\n",
            js_to_string(event.unwrap_or(&Value::Null)),
            json
        )));
    }

    let (cleaned, _) = clean_usage_payload(&data);

    // Claude format: `event: ${data.type}` frame
    if as_js_string(&source_format).as_deref() == Some("claude")
        && js_truthy(&cleaned)
        && prop(&cleaned, "type").map(js_truthy).unwrap_or(false)
    {
        let json = js_json_stringify(&cleaned)?.unwrap_or_else(|| "undefined".into());
        return Ok(Value::String(format!(
            "event: {}\ndata: {}\n\n",
            js_to_string(prop(&cleaned, "type").unwrap_or(&Value::Null)),
            json
        )));
    }

    let json = js_json_stringify(&cleaned)?.unwrap_or_else(|| "undefined".into());
    Ok(Value::String(format!("data: {json}\n\n")))
}

// ---------------------------------------------------------------------------
// buildStreamErrorBytes
// ---------------------------------------------------------------------------

/// Port of `buildStreamErrorBytes` (`streamHelpers.js:184`).
pub fn build_stream_error_bytes(
    status_code: Value,
    message: Value,
    client_format: Value,
) -> Result<Value, String> {
    let body = build_error_body(&status_code, &message);
    let error = prop(&body, "error").cloned().unwrap_or(Value::Null);

    let sse = if as_js_string(&client_format).as_deref() == Some("claude") {
        // formatSSE({type:"error", error}, "claude") — no SSE_DONE appended.
        let frame = serde_json::json!({ "type": "error", "error": error });
        format_sse(frame, Value::String("claude".into()))?
            .as_str()
            .unwrap_or("")
            .to_string()
    } else {
        let frame = serde_json::json!({ "error": error });
        let f = format_sse(frame, client_format)?;
        format!("{}{}", f.as_str().unwrap_or(""), "data: [DONE]\n\n")
    };

    let bytes: Vec<u64> = sse.as_bytes().iter().map(|b| *b as u64).collect();
    Ok(serde_json::json!({ "$bytes": bytes }))
}
