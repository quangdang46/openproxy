#![forbid(unsafe_code)]

use serde_json::{Map, Value};

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------

fn is_marker(v: &Value, key: &str) -> bool {
    matches!(v, Value::Object(o) if o.len() == 1 && o.contains_key(key))
}

/// JS `typeof` (markers included; `typeof null === "object"`).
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
                if o.contains_key("$utf16") {
                    return "string";
                }
                if o.contains_key("$num") {
                    return "number";
                }
                if o.contains_key("$bigint") {
                    return "bigint";
                }
            }
            "object"
        }
    }
}

fn is_undef(v: &Value) -> bool {
    is_marker(v, "$undefined")
}

fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Null) || is_undef(v)
}

fn js_num_marker(v: &Value) -> f64 {
    match v.get("$num").and_then(|n| n.as_str()) {
        Some("NaN") => f64::NAN,
        Some("Infinity") => f64::INFINITY,
        Some("-Infinity") => f64::NEG_INFINITY,
        Some("-0") => -0.0,
        _ => f64::NAN,
    }
}

fn js_num_value(v: &Value) -> f64 {
    if is_marker(v, "$num") {
        js_num_marker(v)
    } else {
        js_values::js::as_number(v).unwrap_or(f64::NAN)
    }
}

/// JS truthiness.
fn js_truthy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "object" => !matches!(v, Value::Null),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => {
            let n = js_num_value(v);
            n != 0.0 && !n.is_nan()
        }
        "bigint" => !matches!(v.get("$bigint"), Some(Value::String(s)) if s == "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => true,
    }
}

/// JS property read `v[key]`; `Ok(None)` = absent. `Err` where JS throws.
fn js_get<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if is_marker(v, "$object")
        && let Some(inner) = v.get("$object")
    {
        return js_get(inner, key);
    }
    if is_undef(v) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        ));
    }
    if matches!(v, Value::Null) {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        ));
    }
    Ok(match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// JS `v.prop ?? undefined` (owned).
fn js_prop(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_get(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// `a ?? b` (owned).
fn js_qq(a: &Value, b: &Value) -> Value {
    if is_nullish(a) { b.clone() } else { a.clone() }
}

fn js_trim_units(units: &[u16]) -> Vec<u16> {
    let is_ws = |u: u16| {
        matches!(
            u,
            0x0009 | 0x000a | 0x000b | 0x000c | 0x000d | 0x0020 | 0x00a0 | 0xfeff
        ) || (0x2000..=0x200a).contains(&u)
            || matches!(u, 0x1680 | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
    };
    let mut s = 0;
    let mut e = units.len();
    while s < e && is_ws(units[s]) {
        s += 1;
    }
    while e > s && is_ws(units[e - 1]) {
        e -= 1;
    }
    units[s..e].to_vec()
}

/// `Number(string)` on UTF-16 units.
fn js_str_to_number_units(units: &[u16]) -> f64 {
    let t = js_trim_units(units);
    if t.is_empty() {
        return 0.0;
    }
    js_str_to_number(&String::from_utf16_lossy(&t))
}

fn js_str_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let lower = t.to_ascii_lowercase();
    if lower == "infinity" || lower == "+infinity" {
        return f64::INFINITY;
    }
    if lower == "-infinity" {
        return f64::NEG_INFINITY;
    }
    let body = t
        .strip_prefix('+')
        .or_else(|| t.strip_prefix('-'))
        .unwrap_or(t);
    if body.len() > 2 && body[..2].eq_ignore_ascii_case("0x") {
        let neg = t.starts_with('-');
        let v = i64::from_str_radix(&body[2..], 16).unwrap_or(0) as f64;
        return if neg { -v } else { v };
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `Object.prototype.toString` tag for typed-array/collection markers.
fn js_object_tag(v: &Value) -> Option<&'static str> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    if o.contains_key("$bytes") {
        Some("[object Uint8Array]")
    } else if o.contains_key("$map") {
        Some("[object Map]")
    } else if o.contains_key("$set") {
        Some("[object Set]")
    } else {
        None
    }
}

/// JS `ToString` → UTF-16 units (markers included).
fn js_to_string_units(v: &Value) -> Result<Vec<u16>, String> {
    match js_typeof(v) {
        "undefined" => Ok("undefined".encode_utf16().collect()),
        "object" => {
            if matches!(v, Value::Null) {
                return Ok("null".encode_utf16().collect());
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(units);
            }
            if let Some(d) = v.get("$date") {
                return Ok(d.as_str().unwrap_or("").encode_utf16().collect());
            }
            if is_marker(v, "$buffer")
                && let Some(bytes) = v.get("$buffer").and_then(|b| b.as_array())
            {
                let raw: Vec<u8> = bytes
                    .iter()
                    .filter_map(|b| b.as_u64().map(|n| n as u8))
                    .collect();
                return Ok(String::from_utf8_lossy(&raw).encode_utf16().collect());
            }
            if let Some(tag) = js_object_tag(v) {
                return Ok(tag.encode_utf16().collect());
            }
            if let Value::Array(items) = v {
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    if !is_nullish(item) {
                        out.extend(js_to_string_units(item)?);
                    }
                }
                return Ok(out);
            }
            Ok("[object Object]".encode_utf16().collect())
        }
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            "true".encode_utf16().collect()
        } else {
            "false".encode_utf16().collect()
        }),
        "number" => Ok(js_values::js::number_to_string(js_num_value(v))
            .encode_utf16()
            .collect()),
        "bigint" => Ok(v
            .get("$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or("0")
            .encode_utf16()
            .collect()),
        "string" => Ok(js_values::js::string_units(v).unwrap_or_default()),
        _ => Ok("undefined".encode_utf16().collect()),
    }
}

/// JS `Number(v)` / `ToNumber`. `Err` where JS throws (BigInt).
fn js_to_number(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "undefined" => Ok(f64::NAN),
        "object" => {
            if matches!(v, Value::Null) {
                return Ok(0.0);
            }
            if is_marker(v, "$num") {
                return Ok(js_num_marker(v));
            }
            if let Some(d) = v.get("$date").and_then(|d| d.as_str()) {
                return Ok(parse_iso_ms(d).unwrap_or(f64::NAN));
            }
            if let Value::Array(_) = v {
                let s = js_to_string_units(v)?;
                return Ok(js_str_to_number_units(&s));
            }
            // plain object → "[object Object]" → NaN
            Ok(f64::NAN)
        }
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "number" => Ok(js_num_value(v)),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "string" => Ok(js_str_to_number_units(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        _ => Ok(f64::NAN),
    }
}

/// `Number.isInteger(Number(v))` — false on NaN/Infinity/non-integer.
/// `Err` where `Number(v)` throws (BigInt).
fn is_integer_number(v: &Value) -> Result<bool, String> {
    Ok(js_to_number(v)?.is_finite() && js_to_number(v)?.fract() == 0.0)
}

fn to_number_value(v: &Value) -> Result<Value, String> {
    js_to_number(v).map(js_values::js::number)
}

/// JS `JSON.stringify(value)` for JSON+marker values → JSON text.
fn js_json_stringify(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    js_json_write(v, &mut out)?;
    Ok(out)
}

fn js_json_write(v: &Value, out: &mut String) -> Result<(), String> {
    if is_undef(v) {
        out.push_str("null");
        return Ok(());
    }
    match js_typeof(v) {
        "undefined" => {
            out.push_str("null");
            Ok(())
        }
        "object" => {
            if matches!(v, Value::Null) {
                out.push_str("null");
                return Ok(());
            }
            if is_marker(v, "$bigint") {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if is_marker(v, "$date") {
                match v.get("$date").and_then(|d| d.as_str()) {
                    Some("Invalid") | None => out.push_str("null"),
                    Some(iso) => js_json_quote_str(iso, out),
                }
                return Ok(());
            }
            if is_marker(v, "$num") {
                match v.get("$num").and_then(|n| n.as_str()) {
                    Some("NaN") | Some("Infinity") | Some("-Infinity") => out.push_str("null"),
                    Some("-0") => out.push('0'),
                    _ => out.push_str("null"),
                }
                return Ok(());
            }
            if is_marker(v, "$bytes") || is_marker(v, "$buffer") {
                let is_buffer = is_marker(v, "$buffer");
                let key = if is_buffer { "$buffer" } else { "$bytes" };
                let bytes = v.get(key).cloned().unwrap_or(Value::Null);
                if is_buffer {
                    out.push_str("{\"type\":\"Buffer\",\"data\":");
                    js_json_write(&bytes, out)?;
                    out.push('}');
                } else {
                    out.push('{');
                    if let Value::Array(items) = &bytes {
                        for (i, b) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            out.push_str(&format!("\"{i}\":"));
                            js_json_write(b, out)?;
                        }
                    }
                    out.push('}');
                }
                return Ok(());
            }
            if is_marker(v, "$map") || is_marker(v, "$set") {
                out.push_str("{}");
                return Ok(());
            }
            if is_marker(v, "$object")
                && let Some(inner) = v.get("$object")
            {
                return js_json_write(inner, out);
            }
            if let Value::Array(items) = v {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    js_json_write(item, out)?;
                }
                out.push(']');
                return Ok(());
            }
            out.push('{');
            let mut first = true;
            if let Value::Object(o) = v {
                for (k, val) in o {
                    if is_undef(val) {
                        continue;
                    }
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    js_json_quote_str(k, out);
                    out.push(':');
                    js_json_write(val, out)?;
                }
            }
            out.push('}');
            Ok(())
        }
        "boolean" => {
            out.push_str(if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            });
            Ok(())
        }
        "number" => {
            let n = js_num_value(v);
            if n.is_nan() || n.is_infinite() {
                out.push_str("null");
            } else if n == 0.0 {
                out.push('0');
            } else {
                out.push_str(&js_values::js::number_to_string(n));
            }
            Ok(())
        }
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        "string" => {
            let units = js_values::js::string_units(v).unwrap_or_default();
            js_json_quote_units(&units, out);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn js_json_quote_str(s: &str, out: &mut String) {
    js_json_quote_units(&s.encode_utf16().collect::<Vec<u16>>(), out);
}

/// JSON string literal escaping per `JSON.stringify`.
fn js_json_quote_units(units: &[u16], out: &mut String) {
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x00..=0x1f => out.push_str(&format!("\\u{:04x}", u)),
            0xd800..=0xdbff => {
                if i + 1 < units.len() && (0xdc00..=0xdfff).contains(&units[i + 1]) {
                    let cp =
                        0x10000 + (((u as u32) - 0xd800) << 10) + ((units[i + 1] as u32) - 0xdc00);
                    if let Some(c) = char::from_u32(cp) {
                        out.push(c);
                    }
                    i += 1;
                } else {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            0xdc00..=0xdfff => out.push_str(&format!("\\u{:04x}", u)),
            _ => {
                if let Some(c) = char::from_u32(u as u32) {
                    out.push(c);
                }
            }
        }
        i += 1;
    }
    out.push('"');
}

fn parse_iso_ms(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |i: usize, n: usize| -> Option<i64> { s.get(i..i + n)?.parse().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi) = (num(11, 2)?, num(14, 2)?);
    let se = num(17, 2)?;
    let mut ms = 0.0;
    if s.len() > 20 {
        let frac = &s[20..];
        let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            ms = format!("0.{digits}").parse::<f64>().unwrap_or(0.0) * 1000.0;
        }
    }
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + se) as f64) * 1000.0 + ms)
}

// ---------------------------------------------------------------------------
// Ports
// ---------------------------------------------------------------------------

/// Port of `parseCommandCodeError` (`open-sse/executors/commandcode.js:80`).
pub fn parse_command_code_error(event: serde_json::Value) -> Result<serde_json::Value, String> {
    // if (!event || typeof event !== "object") return {503,...}
    if !js_truthy(&event) || js_typeof(&event) != "object" {
        let mut o = Map::new();
        o.insert("statusCode".into(), Value::from(503));
        o.insert(
            "message".into(),
            Value::String("CommandCode upstream error".into()),
        );
        o.insert("type".into(), Value::String("server_error".into()));
        return Ok(Value::Object(o));
    }

    // const errVal = event.error ?? event.message ?? "unknown"
    let err_val = js_qq(&js_prop(&event, "error")?, &js_prop(&event, "message")?);
    let err_val = js_qq(&err_val, &Value::String("unknown".into()));

    let message: Value;
    let mut status_code: Option<Value> = None;
    let mut err_type: Value = Value::String("server_error".into());

    if js_typeof(&err_val) == "object" && !matches!(err_val, Value::Null) {
        // message = errVal.message || errVal.error || JSON.stringify(errVal)
        let m = js_prop(&err_val, "message")?;
        let e = js_prop(&err_val, "error")?;
        message = if js_truthy(&m) {
            m
        } else if js_truthy(&e) {
            e
        } else {
            Value::String(js_json_stringify(&err_val)?)
        };
        // statusCode / status → Number.isInteger(Number(x))
        let sc = js_prop(&err_val, "statusCode")?;
        let st = js_prop(&err_val, "status")?;
        if js_truthy(&sc) && is_integer_number(&sc)? {
            status_code = Some(to_number_value(&sc)?);
        } else if js_truthy(&st) && is_integer_number(&st)? {
            status_code = Some(to_number_value(&st)?);
        }
        // if (errVal.type) type = errVal.type
        let t = js_prop(&err_val, "type")?;
        if js_truthy(&t) {
            err_type = t;
        }
    } else if js_typeof(&err_val) == "string" {
        message = err_val;
    } else {
        message = Value::String(js_json_stringify(&err_val)?);
    }

    // if (event.statusCode && Number.isInteger(Number(event.statusCode)))
    let ev_sc = js_prop(&event, "statusCode")?;
    if js_truthy(&ev_sc) && is_integer_number(&ev_sc)? {
        status_code = Some(to_number_value(&ev_sc)?);
    }

    // if (!statusCode || statusCode < 400 || statusCode > 599)
    let sc_num = status_code.as_ref().and_then(js_values::js::as_number);
    let needs_fallback = match sc_num {
        None => true, // statusCode === null
        Some(n) => !(400.0..=599.0).contains(&n),
    };
    // `!statusCode` is also true for 0 — covered by range check (0 < 400).
    if needs_fallback {
        // const lower = message.toLowerCase() — throws on non-strings.
        if js_typeof(&message) != "string" {
            return Err("TypeError: message.toLowerCase is not a function".into());
        }
        let units = js_values::js::string_units(&message).unwrap_or_default();
        let lower = String::from_utf16_lossy(&units).to_lowercase();
        let lower = lower.as_str();
        if lower.contains("rate limit") || lower.contains("too many requests") {
            status_code = Some(js_values::js::number(429.0));
            err_type = Value::String("rate_limit_error".into());
        } else if lower.contains("unauthorized")
            || lower.contains("invalid api key")
            || lower.contains("authentication")
        {
            status_code = Some(js_values::js::number(401.0));
            err_type = Value::String("authentication_error".into());
        } else if lower.contains("payment required") || lower.contains("billing") {
            status_code = Some(js_values::js::number(402.0));
            err_type = Value::String("billing_error".into());
        } else if lower.contains("quota")
            || lower.contains("forbidden")
            || lower.contains("permission")
        {
            status_code = Some(js_values::js::number(403.0));
            err_type = Value::String("permission_error".into());
        } else if lower.contains("not found") {
            status_code = Some(js_values::js::number(404.0));
            err_type = Value::String("invalid_request_error".into());
        } else if lower.contains("unavailable")
            || lower.contains("overloaded")
            || lower.contains("server error")
        {
            status_code = Some(js_values::js::number(503.0));
            err_type = Value::String("server_error".into());
        } else {
            status_code = Some(js_values::js::number(503.0));
            // type keeps whatever errVal.type set (or "server_error")
        }
    }

    let mut o = Map::new();
    o.insert("statusCode".into(), status_code.unwrap_or(Value::Null));
    o.insert("message".into(), message);
    o.insert("type".into(), err_type);
    Ok(Value::Object(o))
}

/// Port of `inspectAndWrapCommandCodeResponse`
/// (`open-sse/executors/commandcode.js:87-174`) over a buffered body:
/// scan NDJSON/SSE lines until the first meaningful event; an
/// `error` event becomes the mapped error response descriptor,
/// otherwise the original body passes through for the host's
/// NDJSON->SSE wrap (`{passthrough: true, body, model}`).
/// `original_response` is `{status, body}` (or a raw body string).
pub async fn inspect_and_wrap_command_code_response(
    original_response: serde_json::Value,
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let body = match &original_response {
        serde_json::Value::String(s) => s.clone(),
        v => v
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };
    let mut detected_error: Option<serde_json::Value> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let json_str = trimmed
            .strip_prefix("data:")
            .map(str::trim)
            .unwrap_or(trimmed);
        if json_str.is_empty() || json_str == "[DONE]" {
            break;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(json_str) else {
            continue;
        };
        match event.get("type").and_then(serde_json::Value::as_str) {
            Some("error") => {
                detected_error = Some(event);
                break;
            }
            Some(
                "text-delta" | "reasoning-delta" | "tool-input-start" | "tool-call" | "finish"
                | "finish-step",
            ) => break,
            _ => {}
        }
    }
    if let Some(event) = detected_error {
        let parsed = parse_command_code_error(event)?;
        let status = parsed
            .get("statusCode")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(502);
        let message = parsed
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let err_type = parsed
            .get("type")
            .cloned()
            .unwrap_or_else(|| serde_json::json!("server_error"));
        let status_text = match status {
            503 => "Service Unavailable",
            429 => "Too Many Requests",
            _ => "Bad Gateway",
        };
        return Ok(serde_json::json!({
            "status": status,
            "statusText": status_text,
            "headers": {
                "Content-Type": "application/json",
                "Access-Control-Allow-Origin": "*",
            },
            "body": serde_json::json!({
                "error": {
                    "message": format!("[CommandCode error: {message}]"),
                    "type": err_type,
                    "code": status,
                }
            }).to_string(),
        }));
    }
    Ok(serde_json::json!({
        "passthrough": true,
        "status": original_response.get("status").cloned().unwrap_or(serde_json::json!(200)),
        "body": body,
        "model": model,
    }))
}
