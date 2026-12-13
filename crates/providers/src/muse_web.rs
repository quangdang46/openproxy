#![forbid(unsafe_code)]

use serde_json::{Map, Value};

// ============================ JS value helpers ==============================

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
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
            if string_units(v).is_some() {
                "string"
            } else if as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if is_undef(v) {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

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

/// `obj.key` on plain objects only; primitives read as `undefined`.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if !is_undef(v) => o.get(key),
        _ => None,
    }
}

/// `v.key` reproducing the V8 property-access TypeError on nullish receivers.
fn js_prop_read<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if is_nullish(v) {
        let kind = if v.is_null() { "null" } else { "undefined" };
        return Err(format!(
            "Cannot read properties of {kind} (reading '{key}')"
        ));
    }
    Ok(safe_prop(v, key))
}

// ------------------------------ strings (UTF-16) ----------------------------

const JS_WS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_space(u: u16) -> bool {
    JS_WS.contains(&u)
}

/// `String.prototype.trim` over UTF-16 units.
fn js_trim(u: &[u16]) -> Vec<u16> {
    let mut s = 0;
    let mut e = u.len();
    while s < e && is_js_space(u[s]) {
        s += 1;
    }
    while e > s && is_js_space(u[e - 1]) {
        e -= 1;
    }
    u[s..e].to_vec()
}

fn units(v: &[u16]) -> Value {
    utf16_string(v)
}

/// `String(v)` over UTF-16 units (lossless for strings, JS rules for the rest).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; recorded inputs never
                // depend on the exact text.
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
                            as_number(b)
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
                                out.push_str(&js_to_string_lossy(x));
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
            number_to_string(as_number(v).unwrap_or(f64::NAN))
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
        "string" => Some(string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

fn js_to_string_lossy(v: &Value) -> String {
    js_to_string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

/// `String(v)` → UTF-16 units; missing (unreachable symbol/function) → "".
fn js_to_string(v: &Value) -> Vec<u16> {
    js_to_string_units(v).unwrap_or_default()
}

// ------------------------------ JSON.stringify ------------------------------

/// JSON string quoting over UTF-16 units: lone surrogates escape as \uXXXX,
/// surrogate pairs decode to the scalar, control chars use short escapes.
fn js_json_quote_units(u: &[u16], out: &mut String) {
    out.push('"');
    let mut i = 0;
    while i < u.len() {
        let c = u[i];
        i += 1;
        match c {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0xd800..=0xdbff if i < u.len() && (0xdc00..=0xdfff).contains(&u[i]) => {
                let cp = 0x10000 + (((c as u32) - 0xd800) << 10) + ((u[i] as u32) - 0xdc00);
                i += 1;
                if let Some(ch) = char::from_u32(cp) {
                    out.push(ch);
                }
            }
            0xd800..=0xdfff => out.push_str(&format!("\\u{:04x}", c)),
            c if c < 0x20 => out.push_str(&format!("\\u{:04x}", c)),
            c => {
                if let Ok(s) = String::from_utf16(&[c]) {
                    out.push_str(&s);
                }
            }
        }
    }
    out.push('"');
}

fn js_json_quote_str(s: &str, out: &mut String) {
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
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `JSON.stringify(v)` for the wire value. `Err("__undefined__")` marks the
/// JS `undefined` result (functions/symbols/undefined at top level).
fn js_json_write(v: &Value, out: &mut String, depth: usize) -> Result<(), String> {
    if depth > 10_000 {
        return Err("Converting circular structure to JSON".into());
    }
    // Marker objects first: they name a JS value, not a plain object.
    if is_undef(v) {
        return Err("__undefined__".into());
    }
    if marker(v, "$bigint").is_some() {
        return Err("Do not know how to serialize a BigInt".into());
    }
    if let Some(n) = as_number(v) {
        if n.is_nan() || n.is_infinite() {
            out.push_str("null");
        } else {
            out.push_str(&number_to_string(n));
        }
        return Ok(());
    }
    if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
        if d == "Invalid" {
            out.push_str("null");
        } else {
            js_json_quote_str(d, out);
        }
        return Ok(());
    }
    if let Some(b) = marker(v, "$bytes") {
        // Uint8Array → {"0":b,...}
        out.push('{');
        if let Some(arr) = b.as_array() {
            for (i, x) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(&i.to_string());
                out.push_str("\":");
                js_json_write(x, out, depth + 1)?;
            }
        }
        out.push('}');
        return Ok(());
    }
    if let Some(b) = marker(v, "$buffer") {
        // Buffer → {"type":"Buffer","data":[...]}
        out.push_str("{\"type\":\"Buffer\",\"data\":");
        js_json_write(b, out, depth + 1)?;
        out.push('}');
        return Ok(());
    }
    if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
        // Map/Set have no enumerable own properties → "{}".
        out.push_str("{}");
        return Ok(());
    }
    // Strings (plain or $utf16-marked) — JSON.stringify escapes lone
    // surrogates as \uXXXX.
    if let Some(u) = string_units(v) {
        js_json_quote_units(&u, out);
        return Ok(());
    }
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_nan() || f.is_infinite() {
                out.push_str("null");
            } else {
                out.push_str(&number_to_string(f));
            }
        }
        Value::String(s) => js_json_quote_str(s, out),
        Value::Array(arr) => {
            out.push('[');
            for (i, x) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match js_json_write(x, out, depth + 1) {
                    Ok(()) => {}
                    Err(e) if e == "__undefined__" => out.push_str("null"),
                    Err(e) => return Err(e),
                }
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut first = true;
            for (k, x) in o {
                // Undefined-valued properties are dropped like JSON.stringify;
                // a BigInt value throws via js_json_write below.
                let mut tmp = String::new();
                match js_json_write(x, &mut tmp, depth + 1) {
                    Ok(()) => {}
                    Err(e) if e == "__undefined__" => continue,
                    Err(e) => return Err(e),
                }
                if !first {
                    out.push(',');
                }
                first = false;
                js_json_quote_str(k, out);
                out.push(':');
                out.push_str(&tmp);
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `JSON.stringify(v)` → the script text; JS `undefined` result → "undefined"
/// (what a template literal renders for it).
fn q(v: &Value) -> Result<String, String> {
    if is_undef(v) {
        return Ok("undefined".to_string());
    }
    let mut out = String::new();
    match js_json_write(v, &mut out, 0) {
        Ok(()) => Ok(out),
        Err(e) if e == "__undefined__" => Ok("undefined".to_string()),
        Err(e) => Err(e),
    }
}

// ============================ dom.js script builders ========================
// Constants inlined from dom.js (INPUT etc.); `q()` is JSON.stringify.

const FILE_INPUT_Q: &str = "\"input[type=\\\"file\\\"]\"";

/// Port of `fillInputScript` (`open-sse/executors/muse-web/dom.js:112`).
pub fn fill_input_script(text: &Value) -> Result<String, String> {
    let script = format!(
        "(() => {{\n  const ta = document.querySelector(\"textarea\");\n  if (!ta) return {{ ok: false, err: 'no-input' }};\n  ta.focus();\n  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;\n  setter.call(ta, {});\n  ta.dispatchEvent(new Event('input', {{ bubbles: true }}));\n  return {{ ok: true, len: ta.value.length }};\n}})()",
        q(text)?
    );
    Ok(script)
}

/// Port of `attachFileScript` (`open-sse/executors/muse-web/dom.js:137`).
pub fn attach_file_script(b64: &Value, mime: &Value, filename: &Value) -> Result<String, String> {
    let script = format!(
        "(() => {{\n  try {{\n    const input = document.querySelector({});\n    if (!input) return {{ ok: false, err: 'no-file-input' }};\n    const bin = atob({});\n    const bytes = new Uint8Array(bin.length);\n    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);\n    const dt = new DataTransfer();\n    dt.items.add(new File([bytes], {}, {{ type: {} }}));\n    input.files = dt.files;\n    input.dispatchEvent(new Event('change', {{ bubbles: true }}));\n    return {{ ok: true }};\n  }} catch (e) {{ return {{ ok: false, err: String(e) }}; }}\n}})()",
        FILE_INPUT_Q,
        q(b64)?,
        q(filename)?,
        q(mime)?
    );
    Ok(script)
}

/// Port of `fetchAsBase64Script` (`open-sse/executors/muse-web/dom.js:154`).
pub fn fetch_as_base64_script(url: &Value) -> Result<String, String> {
    let script = format!(
        "(async () => {{\n  try {{\n    const r = await fetch({});\n    const b = await r.blob();\n    const buf = new Uint8Array(await b.arrayBuffer());\n    let s = '';\n    for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));\n    return {{ ok: true, mime: b.type || '', b64: btoa(s) }};\n  }} catch (e) {{ return {{ ok: false, err: String(e) }}; }}\n}})()",
        q(url)?
    );
    Ok(script)
}

// ============================ session.js cookie fns ==========================

const SESSION_COOKIES: [&str; 4] = [
    "hatch_sess",
    "hatch_gw",
    "hatch_vml",
    "hatch_native_auth_device",
];

const COOKIE_ATTR_NAMES: [&str; 7] = [
    "path", "domain", "expires", "max-age", "secure", "httponly", "samesite",
];

const SEMICOLON: u16 = 0x3b; // ';'
const EQUALS: u16 = 0x3d; // '='

fn split_units(u: &[u16], sep: u16) -> Vec<Vec<u16>> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &c) in u.iter().enumerate() {
        if c == sep {
            out.push(u[start..i].to_vec());
            start = i + 1;
        }
    }
    out.push(u[start..].to_vec());
    out
}

fn index_of_unit(u: &[u16], needle: u16) -> Option<usize> {
    u.iter().position(|&c| c == needle)
}

/// Port of `parseCookiePairs` (`open-sse/executors/muse-web/session.js:59`).
pub fn parse_cookie_pairs(raw: &Value) -> Result<Value, String> {
    // String(raw || "") — falsy → "", truthy → String(raw).
    let s = if js_truthy(raw) {
        js_to_string(raw)
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for part in split_units(&s, SEMICOLON) {
        let part = js_trim(&part);
        if part.is_empty() {
            continue;
        }
        let Some(eq) = index_of_unit(&part, EQUALS) else {
            continue;
        };
        let name = js_trim(&part[..eq]);
        let value = js_trim(&part[eq + 1..]);
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let name_lower = String::from_utf16_lossy(&name).to_lowercase();
        if COOKIE_ATTR_NAMES.contains(&name_lower.as_str()) {
            continue;
        }
        let mut o = Map::new();
        o.insert("name".to_string(), units(&name));
        o.insert("value".to_string(), units(&value));
        out.push(Value::Object(o));
    }
    Ok(Value::Array(out))
}

/// `pairs.filter(...)`/`pairs.map(...)` receiver check: non-array receivers
/// fail the way V8 fails the method call.
fn array_method<'a>(pairs: &'a Value, method: &str) -> Result<&'a Vec<Value>, String> {
    match pairs {
        Value::Array(items) => Ok(items),
        Value::Null => Err(format!(
            "Cannot read properties of null (reading '{method}')"
        )),
        v if is_undef(v) => Err(format!(
            "Cannot read properties of undefined (reading '{method}')"
        )),
        _ => Err(format!("pairs.{method} is not a function")),
    }
}

/// `${x}` template interpolation: `String(x)`, with missing props → "undefined".
fn template_string(v: Option<&Value>) -> Vec<u16> {
    match v {
        None => "undefined".encode_utf16().collect(),
        Some(v) => js_to_string(v),
    }
}

/// Port of `cookieHeaderOf` (`open-sse/executors/muse-web/session.js:76`).
pub fn cookie_header_of(pairs: &Value) -> Result<String, String> {
    let items = array_method(pairs, "filter")?;
    let mut parts: Vec<Vec<u16>> = Vec::new();
    for p in items {
        // filter: keep pairs whose `value` prop is truthy.
        let value = js_prop_read(p, "value")?;
        if !value.is_some_and(js_truthy) {
            continue;
        }
        // map: `${p.name}=${p.value}` — String() coercion of both.
        let name = js_prop_read(p, "name")?;
        let mut s = template_string(name);
        s.push(EQUALS);
        s.extend(template_string(value));
        parts.push(s);
    }
    // join("; ")
    let sep: Vec<u16> = "; ".encode_utf16().collect();
    let mut out: Vec<u16> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend(&sep);
        }
        out.extend(p);
    }
    // JS string result; lone surrogates degrade lossily (documented).
    Ok(String::from_utf16_lossy(&out))
}

/// Port of `missingSessionCookies` (`open-sse/executors/muse-web/session.js:84`).
pub fn missing_session_cookies(pairs: &Value) -> Result<Vec<String>, String> {
    let items = array_method(pairs, "map")?;
    // Set of p.name values; only strings can equal a SESSION_COOKIES entry
    // under SameValueZero.
    let mut names: Vec<Vec<u16>> = Vec::new();
    for p in items {
        let name = js_prop_read(p, "name")?;
        if let Some(n) = name
            && let Some(u) = string_units(n)
            && !names.contains(&u)
        {
            names.push(u);
        }
    }
    let mut out = Vec::new();
    for c in SESSION_COOKIES {
        let cu: Vec<u16> = c.encode_utf16().collect();
        if !names.contains(&cu) {
            out.push(c.to_string());
        }
    }
    Ok(out)
}

/// Port of `toMuseCookies` (`open-sse/executors/muse-web/session.js:90`).
pub fn to_muse_cookies(header: &Value) -> Result<Value, String> {
    let pairs = parse_cookie_pairs(header)?;
    let Value::Array(items) = pairs else {
        return Err("pairs.map is not a function".into());
    };
    let mut out = Vec::new();
    for p in &items {
        let name = safe_prop(p, "name").cloned().unwrap_or(Value::Null);
        let value = safe_prop(p, "value").cloned().unwrap_or(Value::Null);
        let mut o = Map::new();
        o.insert("name".to_string(), name);
        o.insert("value".to_string(), value);
        o.insert("domain".to_string(), Value::String(".muse.ai".into()));
        o.insert("path".to_string(), Value::String("/".into()));
        o.insert("secure".to_string(), Value::Bool(true));
        o.insert("httpOnly".to_string(), Value::Bool(false));
        o.insert("sameSite".to_string(), Value::String("Lax".into()));
        o.insert("expires".to_string(), Value::from(-1));
        out.push(Value::Object(o));
    }
    Ok(Value::Array(out))
}

// ---- wire-marker JS-semantics helpers (plain-JSON + recorded markers) -------

/// `{"$undefined":true}` — the JS `undefined` marker.
fn is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// The UTF-16 code units of a string value, plain or `{"$utf16":[…]}`.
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

/// A JS string from UTF-16 code units (same shape as the scaffold's
/// `js::utf16_string`).
fn utf16_string(units: &[u16]) -> Value {
    match String::from_utf16(units) {
        Ok(s) => Value::String(s),
        Err(_) => serde_json::json!({ "$utf16": units }),
    }
}

/// `{"$num": "…"}` → f64 (NaN/±Infinity/-0), plus plain JSON numbers.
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

/// JS `Number.prototype.toString()` — copied from the scaffold's
/// `src/js.rs` (same implementation used across crates).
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

// ---- ported engine section ----

// ============================ JS value helpers ==============================

fn is_undef_value(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof_value(v: &Value) -> &'static str {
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
            } else if marker_value(v, "$bigint").is_some() {
                "bigint"
            } else if is_undef_value(v) {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn is_nullish_value(v: &Value) -> bool {
    v.is_null() || is_undef_value(v)
}

fn js_truthy_value(v: &Value) -> bool {
    if is_undef_value(v) {
        return false;
    }
    match js_typeof_value(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker_value(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// `obj.key` on plain objects only; primitives read as `undefined`.
fn safe_prop_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if !is_undef_value(v) => o.get(key),
        _ => None,
    }
}

/// `v.key` reproducing the V8 property-access TypeError on nullish receivers.
fn js_prop_read_value<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if is_nullish_value(v) {
        let kind = if v.is_null() { "null" } else { "undefined" };
        return Err(format!(
            "TypeError: Cannot read properties of {kind} (reading '{key}')"
        ));
    }
    Ok(safe_prop_value(v, key))
}

// ------------------------------ strings (UTF-16) ----------------------------

const JS_WS_ENGINE: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_space_value(u: u16) -> bool {
    JS_WS_ENGINE.contains(&u)
}

/// `String.prototype.trim` over UTF-16 units.
fn js_trim_value(u: &[u16]) -> Vec<u16> {
    let mut s = 0;
    let mut e = u.len();
    while s < e && is_js_space_value(u[s]) {
        s += 1;
    }
    while e > s && is_js_space_value(u[e - 1]) {
        e -= 1;
    }
    u[s..e].to_vec()
}

fn units_value(v: &[u16]) -> Value {
    js_values::js::utf16_string(v)
}

/// `String(v)` over UTF-16 units_value(lossless for strings, JS rules for the rest).
fn js_to_string_units_value(v: &Value) -> Option<Vec<u16>> {
    match js_typeof_value(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker_value(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; recorded inputs never
                // depend on the exact text.
                Some("Invalid Date".encode_utf16().collect())
            } else if marker_value(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker_value(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker_value(v, "$bigint").is_some() {
                marker_value(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker_value(v, "$bytes").is_some() || marker_value(v, "$buffer").is_some() {
                let bytes = marker_value(v, "$bytes")
                    .or_else(|| marker_value(v, "$buffer"))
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
                            if !is_nullish_value(x) {
                                out.push_str(&js_to_string_lossy_value(x));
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
        "bigint" => marker_value(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

fn js_to_string_lossy_value(v: &Value) -> String {
    js_to_string_units_value(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

/// `String(v)` → UTF-16 units; missing (unreachable symbol/function) → "".
fn js_to_string_value(v: &Value) -> Vec<u16> {
    js_to_string_units_value(v).unwrap_or_default()
}

// ------------------------------ JSON.stringify ------------------------------

/// JSON string quoting over UTF-16 units: lone surrogates escape as \uXXXX,
/// surrogate pairs decode to the scalar, control chars use short escapes.
fn js_json_quote_units_value(u: &[u16], out: &mut String) {
    out.push('"');
    let mut i = 0;
    while i < u.len() {
        let c = u[i];
        i += 1;
        match c {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0xd800..=0xdbff if i < u.len() && (0xdc00..=0xdfff).contains(&u[i]) => {
                let cp = 0x10000 + (((c as u32) - 0xd800) << 10) + ((u[i] as u32) - 0xdc00);
                i += 1;
                if let Some(ch) = char::from_u32(cp) {
                    out.push(ch);
                }
            }
            0xd800..=0xdfff => out.push_str(&format!("\\u{:04x}", c)),
            c if c < 0x20 => out.push_str(&format!("\\u{:04x}", c)),
            c => {
                if let Ok(s) = String::from_utf16(&[c]) {
                    out.push_str(&s);
                }
            }
        }
    }
    out.push('"');
}

fn js_json_quote_str_value(s: &str, out: &mut String) {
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
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `JSON.stringify(v)` for the wire value. `Err("__undefined__")` marks the
/// JS `undefined` result (functions/symbols/undefined at top level).
fn js_json_write_value(v: &Value, out: &mut String, depth: usize) -> Result<(), String> {
    if depth > 10_000 {
        return Err("TypeError: Converting circular structure to JSON".into());
    }
    // Marker objects first: they name a JS value, not a plain object.
    if is_undef_value(v) {
        return Err("__undefined__".into());
    }
    if marker_value(v, "$bigint").is_some() {
        return Err("TypeError: Do not know how to serialize a BigInt".into());
    }
    if let Some(n) = js_values::js::as_number(v) {
        if n.is_nan() || n.is_infinite() {
            out.push_str("null");
        } else {
            out.push_str(&js_values::js::number_to_string(n));
        }
        return Ok(());
    }
    if let Some(d) = marker_value(v, "$date").and_then(|d| d.as_str()) {
        if d == "Invalid" {
            out.push_str("null");
        } else {
            js_json_quote_str_value(d, out);
        }
        return Ok(());
    }
    if let Some(b) = marker_value(v, "$bytes") {
        // Uint8Array → {"0":b,...}
        out.push('{');
        if let Some(arr) = b.as_array() {
            for (i, x) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(&i.to_string());
                out.push_str("\":");
                js_json_write_value(x, out, depth + 1)?;
            }
        }
        out.push('}');
        return Ok(());
    }
    if let Some(b) = marker_value(v, "$buffer") {
        // Buffer → {"type":"Buffer","data":[...]}
        out.push_str("{\"type\":\"Buffer\",\"data\":");
        js_json_write_value(b, out, depth + 1)?;
        out.push('}');
        return Ok(());
    }
    if marker_value(v, "$map").is_some() || marker_value(v, "$set").is_some() {
        // Map/Set have no enumerable own properties → "{}".
        out.push_str("{}");
        return Ok(());
    }
    // Strings (plain or $utf16-marked) — JSON.stringify escapes lone
    // surrogates as \uXXXX.
    if let Some(u) = js_values::js::string_units(v) {
        js_json_quote_units_value(&u, out);
        return Ok(());
    }
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_nan() || f.is_infinite() {
                out.push_str("null");
            } else {
                out.push_str(&js_values::js::number_to_string(f));
            }
        }
        Value::String(s) => js_json_quote_str_value(s, out),
        Value::Array(arr) => {
            out.push('[');
            for (i, x) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match js_json_write_value(x, out, depth + 1) {
                    Ok(()) => {}
                    Err(e) if e == "__undefined__" => out.push_str("null"),
                    Err(e) => return Err(e),
                }
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut first = true;
            for (k, x) in o {
                // Undefined-valued properties are dropped like JSON.stringify;
                // a BigInt value throws via js_json_write below.
                let mut tmp = String::new();
                match js_json_write_value(x, &mut tmp, depth + 1) {
                    Ok(()) => {}
                    Err(e) if e == "__undefined__" => continue,
                    Err(e) => return Err(e),
                }
                if !first {
                    out.push(',');
                }
                first = false;
                js_json_quote_str_value(k, out);
                out.push(':');
                out.push_str(&tmp);
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `JSON.stringify(v)` → the script text; JS `undefined` result → "undefined"
/// (what a template literal renders for it).
fn q_value(v: &Value) -> Result<String, String> {
    if is_undef_value(v) {
        return Ok("undefined".to_string());
    }
    let mut out = String::new();
    match js_json_write_value(v, &mut out, 0) {
        Ok(()) => Ok(out),
        Err(e) if e == "__undefined__" => Ok("undefined".to_string()),
        Err(e) => Err(e),
    }
}

// ============================ dom.js script builders ========================
// Constants inlined from dom.js (INPUT etc.); `q_value()` is JSON.stringify.

const FILE_INPUT_Q_ENGINE: &str = "\"input[type=\\\"file\\\"]\"";

/// Port of `fillInputScript` (`open-sse/executors/muse-web/dom.js:112`).
pub fn fill_input_script_value(text: Value) -> Result<Value, String> {
    let script = format!(
        "(() => {{\n  const ta_ENGINE = document.querySelector(\"textarea\");\n  if (!ta) return {{ ok: false, err: 'no-input' }};\n  ta.focus();\n  const setter_ENGINE = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;\n  setter.call(ta, {});\n  ta.dispatchEvent(new Event('input', {{ bubbles: true }}));\n  return {{ ok: true, len: ta.value.length }};\n}})()",
        q_value(&text)?
    );
    Ok(Value::String(script))
}

/// Port of `attachFileScript` (`open-sse/executors/muse-web/dom.js:137`).
pub fn attach_file_script_value(b64: Value, mime: Value, filename: Value) -> Result<Value, String> {
    let script = format!(
        "(() => {{\n  try {{\n    const input_ENGINE = document.querySelector({});\n    if (!input) return {{ ok: false, err: 'no-file-input' }};\n    const bin_ENGINE = atob({});\n    const bytes_ENGINE = new Uint8Array(bin.length);\n    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);\n    const dt_ENGINE = new DataTransfer();\n    dt.items.add(new File([bytes], {}, {{ type: {} }}));\n    input.files = dt.files;\n    input.dispatchEvent(new Event('change', {{ bubbles: true }}));\n    return {{ ok: true }};\n  }} catch (e) {{ return {{ ok: false, err: String(e) }}; }}\n}})()",
        FILE_INPUT_Q_ENGINE,
        q_value(&b64)?,
        q_value(&filename)?,
        q_value(&mime)?
    );
    Ok(Value::String(script))
}

/// Port of `fetchAsBase64Script` (`open-sse/executors/muse-web/dom.js:154`).
pub fn fetch_as_base64_script_value(url: Value) -> Result<Value, String> {
    let script = format!(
        "(async () => {{\n  try {{\n    const r_ENGINE = await fetch({});\n    const b_ENGINE = await r.blob();\n    const buf_ENGINE = new Uint8Array(await b.arrayBuffer());\n    let s = '';\n    for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));\n    return {{ ok: true, mime: b.type || '', b64: btoa(s) }};\n  }} catch (e) {{ return {{ ok: false, err: String(e) }}; }}\n}})()",
        q_value(&url)?
    );
    Ok(Value::String(script))
}

// ============================ session.js cookie fns ==========================

const SESSION_COOKIES_ENGINE: [&str; 4] = [
    "hatch_sess",
    "hatch_gw",
    "hatch_vml",
    "hatch_native_auth_device",
];

const COOKIE_ATTR_NAMES_ENGINE: [&str; 7] = [
    "path", "domain", "expires", "max-age", "secure", "httponly", "samesite",
];

const SEMICOLON_ENGINE: u16 = 0x3b; // ';'
const EQUALS_ENGINE: u16 = 0x3d; // '='

fn split_units_value(u: &[u16], sep: u16) -> Vec<Vec<u16>> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &c) in u.iter().enumerate() {
        if c == sep {
            out.push(u[start..i].to_vec());
            start = i + 1;
        }
    }
    out.push(u[start..].to_vec());
    out
}

fn index_of_unit_value(u: &[u16], needle: u16) -> Option<usize> {
    u.iter().position(|&c| c == needle)
}

/// Port of `parseCookiePairs` (`open-sse/executors/muse-web/session.js:59`).
pub fn parse_cookie_pairs_value(raw: Value) -> Result<Value, String> {
    // String(raw || "") — falsy → "", truthy → String(raw).
    let s = if js_truthy_value(&raw) {
        js_to_string_value(&raw)
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for part in split_units_value(&s, SEMICOLON_ENGINE) {
        let part = js_trim_value(&part);
        if part.is_empty() {
            continue;
        }
        let Some(eq) = index_of_unit_value(&part, EQUALS_ENGINE) else {
            continue;
        };
        let name = js_trim_value(&part[..eq]);
        let value = js_trim_value(&part[eq + 1..]);
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let name_lower = String::from_utf16_lossy(&name).to_lowercase();
        if COOKIE_ATTR_NAMES_ENGINE.contains(&name_lower.as_str()) {
            continue;
        }
        let mut o = Map::new();
        o.insert("name".to_string(), units_value(&name));
        o.insert("value".to_string(), units_value(&value));
        out.push(Value::Object(o));
    }
    Ok(Value::Array(out))
}

/// `pairs.filter(...)`/`pairs.map(...)` receiver check: non-array receivers
/// fail the way V8 fails the method call.
fn array_method_value<'a>(pairs: &'a Value, method: &str) -> Result<&'a Vec<Value>, String> {
    match pairs {
        Value::Array(items) => Ok(items),
        Value::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{method}')"
        )),
        v if is_undef_value(v) => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{method}')"
        )),
        _ => Err(format!("TypeError: pairs.{method} is not a function")),
    }
}

/// `${x}` template interpolation: `String(x)`, with missing props → "undefined".
fn template_string_value(v: Option<&Value>) -> Vec<u16> {
    match v {
        None => "undefined".encode_utf16().collect(),
        Some(v) => js_to_string_value(v),
    }
}

/// Port of `cookieHeaderOf` (`open-sse/executors/muse-web/session.js:76`).
pub fn cookie_header_of_value(pairs: Value) -> Result<Value, String> {
    let items = array_method_value(&pairs, "filter")?;
    let mut parts: Vec<Vec<u16>> = Vec::new();
    for p in items {
        // filter: keep pairs whose `value` prop is truthy.
        let value = js_prop_read_value(p, "value")?;
        if !value.is_some_and(js_truthy) {
            continue;
        }
        // map: `${p.name}=${p.value}` — String() coercion of both.
        let name = js_prop_read_value(p, "name")?;
        let mut s = template_string_value(name);
        s.push(EQUALS_ENGINE);
        s.extend(template_string_value(value));
        parts.push(s);
    }
    // join("; ")
    let sep: Vec<u16> = "; ".encode_utf16().collect();
    let mut out: Vec<u16> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend(&sep);
        }
        out.extend(p);
    }
    Ok(units_value(&out))
}

/// Port of `missingSessionCookies` (`open-sse/executors/muse-web/session.js:84`).
pub fn missing_session_cookies_value(pairs: Value) -> Result<Value, String> {
    let items = array_method_value(&pairs, "map")?;
    // Set of p.name values; only strings can equal a SESSION_COOKIES_ENGINE entry
    // under SameValueZero.
    let mut names: Vec<Vec<u16>> = Vec::new();
    for p in items {
        let name = js_prop_read_value(p, "name")?;
        if let Some(n) = name
            && let Some(u) = js_values::js::string_units(n)
            && !names.contains(&u)
        {
            names.push(u);
        }
    }
    let mut out = Vec::new();
    for c in SESSION_COOKIES_ENGINE {
        let cu: Vec<u16> = c.encode_utf16().collect();
        if !names.contains(&cu) {
            out.push(Value::String(c.to_string()));
        }
    }
    Ok(Value::Array(out))
}

/// Port of `toMuseCookies` (`open-sse/executors/muse-web/session.js:90`).
pub fn to_muse_cookies_value(header: Value) -> Result<Value, String> {
    let pairs = parse_cookie_pairs_value(header)?;
    let Value::Array(items) = pairs else {
        return Err("TypeError: pairs.map is not a function".into());
    };
    let mut out = Vec::new();
    for p in &items {
        let name = safe_prop_value(p, "name").cloned().unwrap_or(Value::Null);
        let value = safe_prop_value(p, "value").cloned().unwrap_or(Value::Null);
        let mut o = Map::new();
        o.insert("name".to_string(), name);
        o.insert("value".to_string(), value);
        o.insert("domain".to_string(), Value::String(".muse.ai".into()));
        o.insert("path".to_string(), Value::String("/".into()));
        o.insert("secure".to_string(), Value::Bool(true));
        o.insert("httpOnly".to_string(), Value::Bool(false));
        o.insert("sameSite".to_string(), Value::String("Lax".into()));
        o.insert("expires".to_string(), Value::from(-1));
        out.push(Value::Object(o));
    }
    Ok(Value::Array(out))
}
