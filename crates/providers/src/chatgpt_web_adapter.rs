#![forbid(unsafe_code)]

use serde_json::{Map, Value};

use crate::chatgpt_web_attachments::{
    extract_chat_gpt_web_attachment_sources, is_chat_gpt_web_attachment_content_part,
};
use crate::webtools_engine::prepare_tool_messages;

// ---- JS value helpers ---------------------------------------------------------

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` over the wire representation.
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if marker(v, "$undefined").is_some() {
                "undefined"
            } else if marker(v, "$num").is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$utf16").is_some() {
                "string"
            } else {
                "object"
            }
        }
    }
}

fn is_record(v: &Value) -> bool {
    js_typeof(v) == "object" && !v.is_null() && !matches!(v, Value::Array(_))
}

/// Property read `v[key]`; null/undefined raise the V8 TypeError.
fn prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match js_typeof(v) {
        "undefined" => {
            return Err(format!(
                "TypeError: Cannot read properties of undefined (reading '{key}')"
            ));
        }
        "object" if v.is_null() => {
            return Err(format!(
                "TypeError: Cannot read properties of null (reading '{key}')"
            ));
        }
        _ => {}
    }
    Ok(v.as_object().and_then(|o| o.get(key)))
}

/// `v?.[key]` — null/undefined yield `undefined`, everything else reads.
fn opt_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match js_typeof(v) {
        "undefined" => None,
        "object" if v.is_null() => None,
        _ => v.as_object().and_then(|o| o.get(key)),
    }
}

fn undefined() -> Value {
    js_values::js::undefined()
}

fn units_of(v: &Value) -> Vec<u16> {
    js_values::js::string_units(v).unwrap_or_default()
}

fn str_value(units: &[u16]) -> Value {
    js_values::js::utf16_string(units)
}

fn units_eq(units: &[u16], s: &str) -> bool {
    let needle: Vec<u16> = s.encode_utf16().collect();
    units == needle.as_slice()
}

fn units_starts_with(units: &[u16], s: &str) -> bool {
    let needle: Vec<u16> = s.encode_utf16().collect();
    units.len() >= needle.len() && &units[..needle.len()] == needle.as_slice()
}

fn unit_pos(units: &[u16], u: u16) -> Option<usize> {
    units.iter().position(|&x| x == u)
}

fn is_js_ws(u: u16) -> bool {
    matches!(
        u,
        0x0009..=0x000D
            | 0x0020
            | 0x00A0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

/// `String.prototype.trim`.
fn trim_units(units: &[u16]) -> Vec<u16> {
    let mut lo = 0;
    let mut hi = units.len();
    while lo < hi && is_js_ws(units[lo]) {
        lo += 1;
    }
    while hi > lo && is_js_ws(units[hi - 1]) {
        hi -= 1;
    }
    units[lo..hi].to_vec()
}

fn lower_units(units: &[u16]) -> Vec<u16> {
    String::from_utf16_lossy(units)
        .to_lowercase()
        .encode_utf16()
        .collect()
}

fn ascii_lower_unit(u: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&u) {
        u + 32
    } else {
        u
    }
}

fn is_ascii_digit(u: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&u)
}

/// JS `String(x)` coercion (best effort over the wire markers).
fn js_to_string(v: &Value) -> Result<String, String> {
    match js_typeof(v) {
        "undefined" => Ok("undefined".into()),
        "string" => Ok(String::from_utf16_lossy(&units_of(v))),
        "number" => Ok(js_values::js::number_to_string(
            js_values::js::as_number(v).unwrap_or(f64::NAN),
        )),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            "true".into()
        } else {
            "false".into()
        }),
        "bigint" => {
            let s = marker(v, "$bigint").and_then(Value::as_str).unwrap_or("");
            Ok(s.to_string())
        }
        "object" => {
            if v.is_null() {
                return Ok("null".into());
            }
            if let Some(d) = marker(v, "$date") {
                return Ok(d.as_str().unwrap_or("").to_string());
            }
            if marker(v, "$map").is_some() {
                return Ok("[object Map]".into());
            }
            if marker(v, "$set").is_some() {
                return Ok("[object Set]".into());
            }
            if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                // Typed arrays/Buffer: String() joins elements with ",".
                let items = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut parts = Vec::new();
                for x in &items {
                    parts.push(js_to_string(x)?);
                }
                return Ok(parts.join(","));
            }
            if let Some(inner) = marker(v, "$object") {
                return js_to_string(inner);
            }
            if let Value::Array(items) = v {
                // Array.prototype.toString -> join(","); null/undefined -> "".
                let mut parts = Vec::new();
                for x in items {
                    if x.is_null() || js_values::js::is_undefined(x) {
                        parts.push(String::new());
                    } else {
                        parts.push(js_to_string(x)?);
                    }
                }
                return Ok(parts.join(","));
            }
            Ok("[object Object]".into())
        }
        _ => Ok(String::new()),
    }
}

// ---- JSON.stringify ------------------------------------------------------------

fn json_quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `JSON.stringify(value)`; `Ok(None)` is JS `undefined`.
fn js_json_stringify(v: &Value) -> Result<Option<String>, String> {
    match js_typeof(v) {
        "undefined" => Ok(None),
        "string" => {
            let mut s = String::new();
            json_quote(&String::from_utf16_lossy(&units_of(v)), &mut s);
            Ok(Some(s))
        }
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            if n.is_nan() || n.is_infinite() {
                Ok(Some("null".into()))
            } else if n == 0.0 {
                Ok(Some("0".into()))
            } else {
                Ok(Some(js_values::js::number_to_string(n)))
            }
        }
        "boolean" => Ok(Some(if matches!(v, Value::Bool(true)) {
            "true".into()
        } else {
            "false".into()
        })),
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        "object" => {
            if v.is_null() {
                return Ok(Some("null".into()));
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                return Ok(Some("{}".into()));
            }
            if let Some(d) = marker(v, "$date") {
                return match d.as_str() {
                    Some("Invalid") => Ok(Some("null".into())),
                    Some(s) => {
                        let mut out = String::new();
                        json_quote(s, &mut out);
                        Ok(Some(out))
                    }
                    None => Ok(Some("null".into())),
                };
            }
            let bytes = marker(v, "$bytes").or_else(|| marker(v, "$buffer"));
            if let Some(b) = bytes {
                let items = b.as_array().cloned().unwrap_or_default();
                let mut out = String::from("{");
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&i.to_string());
                    out.push(':');
                    out.push_str(&js_json_stringify(x)?.unwrap_or_else(|| "null".into()));
                }
                out.push('}');
                return Ok(Some(out));
            }
            if let Some(inner) = marker(v, "$object") {
                return js_json_stringify(inner);
            }
            if let Value::Array(items) = v {
                let mut out = String::from("[");
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&js_json_stringify(x)?.unwrap_or_else(|| "null".into()));
                }
                out.push(']');
                return Ok(Some(out));
            }
            let mut out = String::from("{");
            let mut first = true;
            if let Value::Object(o) = v {
                for (k, x) in o {
                    if let Ok(Some(s)) = js_json_stringify(x) {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        json_quote(k, &mut out);
                        out.push(':');
                        out.push_str(&s);
                    }
                }
            }
            out.push('}');
            Ok(Some(out))
        }
        _ => Ok(None),
    }
}

// ---- small JS builtins ---------------------------------------------------------

/// `new TextEncoder().encode(s).byteLength` — UTF-8 length; lone surrogates
/// encode as U+FFFD (3 bytes).
fn utf8_byte_len(units: &[u16]) -> usize {
    let mut len = 0usize;
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u) && i + 1 < units.len() {
            let v = units[i + 1];
            if (0xDC00..0xE000).contains(&v) {
                let cp = 0x10000 + (((u as u32 - 0xD800) << 10) | (v as u32 - 0xDC00));
                len += if cp < 0x10000 { 3 } else { 4 };
                i += 2;
                continue;
            }
        }
        if u < 0x80 {
            len += 1;
        } else if u < 0x800 {
            len += 2;
        } else {
            len += 3; // BMP char or lone surrogate -> U+FFFD (3 bytes)
        }
        i += 1;
    }
    len
}

/// Minimal WHATWG `new URL` for the origin check. Returns
/// `(protocol_with_colon, hostname_lowercased)` or Err on parse failure.
fn parse_url(url: &str) -> Result<(String, String), String> {
    let units: Vec<u16> = url.encode_utf16().collect();
    // scheme = ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":"
    let colon = unit_pos(&units, b':' as u16).ok_or_else(|| "invalid URL".to_string())?;
    if colon == 0
        || !(b'a' as u16..=b'z' as u16).contains(&units[0])
            && !(b'A' as u16..=b'Z' as u16).contains(&units[0])
    {
        return Err("invalid URL".into());
    }
    for &u in &units[1..colon] {
        let alnum = (b'a' as u16..=b'z' as u16).contains(&u)
            || (b'A' as u16..=b'Z' as u16).contains(&u)
            || is_ascii_digit(u);
        if !(alnum || u == b'+' as u16 || u == b'-' as u16 || u == b'.' as u16) {
            return Err("invalid URL".into());
        }
    }
    let scheme: String = units[..colon]
        .iter()
        .map(|&u| char::from_u32(u as u32).unwrap_or('\u{FFFD}'))
        .collect::<String>()
        .to_lowercase();
    let protocol = format!("{scheme}:");
    let mut rest = &units[colon + 1..];

    let special = matches!(
        scheme.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    // For special schemes WHATWG treats '\' as '/' and skips extra slashes.
    if special {
        while let Some(&u) = rest.first() {
            if u == b'/' as u16 || u == b'\\' as u16 {
                rest = &rest[1..];
            } else {
                break;
            }
        }
    } else if rest.len() >= 2 && rest[0] == b'/' as u16 && rest[1] == b'/' as u16 {
        rest = &rest[2..];
    }

    // authority ends at '/', '?', '#'
    let mut end = rest.len();
    for (i, &u) in rest.iter().enumerate() {
        if u == b'/' as u16
            || u == b'?' as u16
            || u == b'#' as u16
            || (!special && u == b'\\' as u16)
        {
            end = i;
            break;
        }
    }
    let authority = &rest[..end];
    if authority.is_empty() {
        // file: may have empty host; https cannot.
        if scheme == "file" {
            return Ok((protocol, String::new()));
        }
        return Err("invalid URL".into());
    }
    // Forbidden host code points (space, controls, "#%/:<>?@[\]^| and non-ASCII is
    // allowed only via punycode — we keep it simple and reject whitespace).
    let mut auth_str = String::new();
    for &u in authority {
        if u < 0x20 || u == 0x7F || is_js_ws(u) || u == b'"' as u16 {
            return Err("invalid URL".into());
        }
        auth_str.push(char::from_u32(u as u32).unwrap_or('\u{FFFD}'));
    }
    // userinfo: everything up to the LAST '@'
    let hostport = match auth_str.rfind('@') {
        Some(i) => &auth_str[i + 1..],
        None => auth_str.as_str(),
    };
    // host[:port]; IPv6 literal in brackets
    let (host, port) = if let Some(rest_h) = hostport.strip_prefix('[') {
        let close = rest_h.find(']').ok_or_else(|| "invalid URL".to_string())?;
        let host = &rest_h[..close];
        let after = &rest_h[close + 1..];
        let port = if after.is_empty() {
            None
        } else if let Some(p) = after.strip_prefix(':') {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err("invalid URL".into());
            }
            Some(p)
        } else {
            return Err("invalid URL".into());
        };
        (host.to_string(), port)
    } else {
        match hostport.rfind(':') {
            Some(i) => {
                let (h, p) = hostport.split_at(i);
                let p = &p[1..];
                if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("invalid URL".into());
                }
                (h.to_string(), Some(p))
            }
            None => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return Err("invalid URL".into());
    }
    let _ = port; // port validity checked; default-port elision irrelevant here
    Ok((protocol, host.to_lowercase()))
}

/// `isFirstPartyHost(value)` — lowercases, strips ONE leading '.', suffix match.
fn is_first_party_host(value: &[u16]) -> bool {
    let mut host = lower_units(value);
    if host.first() == Some(&(b'.' as u16)) {
        host.remove(0);
    }
    for allowed in ["chatgpt.com", "openai.com"] {
        let a: Vec<u16> = allowed.encode_utf16().collect();
        if host == a {
            return true;
        }
        // host.endsWith(`.${allowed}`)
        let mut suffix = vec![b'.' as u16];
        suffix.extend_from_slice(&a);
        if host.len() > suffix.len() && &host[host.len() - suffix.len()..] == suffix.as_slice() {
            return true;
        }
    }
    false
}

// ---- validateCookie / validateOrigin --------------------------------------------

const INVALID_COOKIE: &str = "ChatGPT Web browser storage state contains an invalid cookie";
const FOREIGN_COOKIE: &str = "ChatGPT Web browser storage state contains a foreign cookie domain";
const INVALID_ORIGIN: &str = "ChatGPT Web browser storage state contains an invalid origin";
const FOREIGN_ORIGIN: &str = "ChatGPT Web browser storage state contains a foreign origin";
const INVALID_LS: &str = "ChatGPT Web browser storage state contains invalid local storage";
const INVALID_STATE: &str = "ChatGPT Web browser storage state is invalid";

fn prop_string<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    Ok(prop(v, key)?.filter(|x| js_typeof(x) == "string"))
}

fn validate_cookie(value: &Value) -> Result<(), String> {
    let ok = is_record(value)
        && prop_string(value, "name")?.is_some_and(|n| !units_of(n).is_empty())
        && prop_string(value, "value")?.is_some()
        && prop_string(value, "domain")?.is_some()
        && prop_string(value, "path")?.is_some_and(|p| units_of(p).first() == Some(&(b'/' as u16)))
        && prop(value, "expires")?
            .is_some_and(|e| js_values::js::as_number(e).is_some_and(|n| n.is_finite()))
        && matches!(prop(value, "httpOnly")?, Some(Value::Bool(_)))
        && matches!(prop(value, "secure")?, Some(Value::Bool(_)))
        && {
            let ss = prop(value, "sameSite")?;
            match ss {
                Some(v) => {
                    let s = js_to_string(v)?;
                    ["Strict", "Lax", "None"].contains(&s.as_str())
                }
                None => false,
            }
        };
    if !ok {
        return Err(INVALID_COOKIE.to_string());
    }
    let domain = prop(value, "domain")?.unwrap();
    if !is_first_party_host(&units_of(domain)) {
        return Err(FOREIGN_COOKIE.to_string());
    }
    Ok(())
}

fn validate_origin(value: &Value) -> Result<(), String> {
    let origin_ok = is_record(value)
        && prop_string(value, "origin")?.is_some()
        && matches!(prop(value, "localStorage")?, Some(Value::Array(_)));
    if !origin_ok {
        return Err(INVALID_ORIGIN.to_string());
    }
    let origin_v = prop(value, "origin")?.unwrap();
    let origin_str = String::from_utf16_lossy(&units_of(origin_v));
    let (protocol, hostname) = match parse_url(&origin_str) {
        Ok(t) => t,
        Err(_) => return Err(INVALID_ORIGIN.to_string()),
    };
    if protocol != "https:"
        || !is_first_party_host(hostname.encode_utf16().collect::<Vec<_>>().as_slice())
    {
        return Err(FOREIGN_ORIGIN.to_string());
    }
    if let Some(items) = prop(value, "localStorage")?.and_then(Value::as_array) {
        for entry in items {
            let entry_ok = is_record(entry)
                && prop_string(entry, "name")?.is_some()
                && prop_string(entry, "value")?.is_some();
            if !entry_ok {
                return Err(INVALID_LS.to_string());
            }
        }
    }
    Ok(())
}

// ---- normalizeChatGptWebStorageState -------------------------------------------

/// Port of `normalizeChatGptWebStorageState`
/// (`open-sse/executors/chatgpt-web/adapter.js:79`).
pub fn normalize_chat_gpt_web_storage_state(value: Value) -> Result<Value, String> {
    let is_record_v = is_record(&value);
    let cookies_ok = is_record_v && matches!(prop(&value, "cookies")?, Some(Value::Array(_)));
    let origins_ok = is_record_v && matches!(prop(&value, "origins")?, Some(Value::Array(_)));
    if !cookies_ok || !origins_ok {
        return Err(INVALID_STATE.to_string());
    }
    // cookies_ok/origins_ok above proved both props are Array values; the
    // re-checks keep the port panic-free if that ever drifts.
    let cookies = match prop(&value, "cookies")? {
        Some(Value::Array(a)) => a.clone(),
        _ => return Err(INVALID_STATE.to_string()),
    };
    let origins = match prop(&value, "origins")? {
        Some(Value::Array(a)) => a.clone(),
        _ => return Err(INVALID_STATE.to_string()),
    };
    for c in &cookies {
        validate_cookie(c)?;
    }
    for o in &origins {
        validate_origin(o)?;
    }
    // structuredClone — a deep clone of the plain JSON value.
    let mut state = value.clone();
    if let Some(items) = state
        .as_object_mut()
        .and_then(|o| o.get_mut("cookies"))
        .and_then(Value::as_array_mut)
    {
        for cookie in items.iter_mut() {
            let is_host =
                prop(cookie, "name")?.is_some_and(|n| units_starts_with(&units_of(n), "__Host-"));
            if !is_host {
                continue;
            }
            // `cookie.domain.replace(/^\./, "")` — strips ONE leading dot.
            if let Some(d) = prop(cookie, "domain")?.cloned() {
                let mut du = units_of(&d);
                if du.first() == Some(&(b'.' as u16)) {
                    du.remove(0);
                }
                if let Some(o) = cookie.as_object_mut() {
                    o.insert("domain".into(), str_value(&du));
                    o.insert("path".into(), str_value(&[b'/' as u16]));
                    o.insert("secure".into(), Value::Bool(true));
                }
            }
        }
    }
    Ok(state)
}

// ---- chatGptWebStorageStateFromCookieHeader -------------------------------------

/// `part.slice(0, sep).trim()` / `part.slice(sep + 1)` on UTF-16 units.
type CookiePair = (Vec<u16>, Vec<u16>);

fn cookie_header_parts(header: &[u16]) -> Result<Vec<CookiePair>, String> {
    // split(/;\s*/) — ';' plus following JS whitespace is consumed.
    let mut raw_parts: Vec<Vec<u16>> = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    let mut i = 0;
    while i < header.len() {
        if header[i] == b';' as u16 {
            let mut j = i + 1;
            while j < header.len() && is_js_ws(header[j]) {
                j += 1;
            }
            raw_parts.push(std::mem::take(&mut cur));
            i = j;
        } else {
            cur.push(header[i]);
            i += 1;
        }
    }
    raw_parts.push(cur);

    let mut cookies = Vec::new();
    for part in raw_parts {
        let sep = unit_pos(&part, b'=' as u16);
        let sep = match sep {
            Some(s) if s > 0 => s,
            _ => return Err("ChatGPT Web Cookie header contains an invalid cookie".to_string()),
        };
        let name = trim_units(&part[..sep]);
        let value = part[sep + 1..].to_vec();
        cookies.push((name, value));
    }
    Ok(cookies)
}

/// `/^__Secure-next-auth\.session-token(?:\.\d+)?$/`
fn is_session_token_name(name: &[u16]) -> bool {
    const PREFIX: &str = "__Secure-next-auth.session-token";
    let p: Vec<u16> = PREFIX.encode_utf16().collect();
    if name.len() < p.len() || &name[..p.len()] != p.as_slice() {
        return false;
    }
    let rest = &name[p.len()..];
    if rest.is_empty() {
        return true;
    }
    // optional \.` + digits
    rest.len() >= 2 && rest[0] == b'.' as u16 && rest[1..].iter().all(|&u| is_ascii_digit(u))
}

fn cookie_object(name: Vec<u16>, value: Vec<u16>, secure_prefix: bool) -> Value {
    let mut o = Map::new();
    o.insert("name".into(), str_value(&name));
    o.insert("value".into(), str_value(&value));
    o.insert(
        "domain".into(),
        str_value(
            &b".chatgpt.com"
                .iter()
                .map(|&b| b as u16)
                .collect::<Vec<_>>(),
        ),
    );
    o.insert("path".into(), str_value(&[b'/' as u16]));
    o.insert("expires".into(), js_values::js::number(-1.0));
    o.insert(
        "httpOnly".into(),
        Value::Bool(
            secure_prefix
                || units_starts_with(&name, "__Secure-")
                || units_starts_with(&name, "__Host-"),
        ),
    );
    o.insert("secure".into(), Value::Bool(true));
    o.insert(
        "sameSite".into(),
        str_value(&b"Lax".iter().map(|&b| b as u16).collect::<Vec<_>>()),
    );
    Value::Object(o)
}

/// Port of `chatGptWebStorageStateFromCookieHeader`
/// (`open-sse/executors/chatgpt-web/adapter.js:97`).
pub fn chat_gpt_web_storage_state_from_cookie_header(raw: Value) -> Result<Value, String> {
    // `raw.trim()` — null/undefined raise the property-access TypeError;
    // other non-strings raise "raw.trim is not a function".
    match js_typeof(&raw) {
        "string" => {}
        "undefined" => {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'trim')".to_string(),
            );
        }
        "object" if raw.is_null() => {
            return Err("TypeError: Cannot read properties of null (reading 'trim')".to_string());
        }
        _ => return Err("TypeError: raw.trim is not a function".to_string()),
    }
    let mut units = trim_units(&units_of(&raw));
    // `.replace(/^Cookie:\s*/i, "")` — case-insensitive ASCII prefix.
    const COOKIE_PREFIX: &[u16] = &[
        b'c' as u16,
        b'o' as u16,
        b'o' as u16,
        b'k' as u16,
        b'i' as u16,
        b'e' as u16,
        b':' as u16,
    ];
    if units.len() >= COOKIE_PREFIX.len()
        && units[..COOKIE_PREFIX.len()]
            .iter()
            .zip(COOKIE_PREFIX.iter())
            .all(|(&a, &b)| ascii_lower_unit(a) == b)
    {
        let mut j = COOKIE_PREFIX.len();
        while j < units.len() && is_js_ws(units[j]) {
            j += 1;
        }
        units = units[j..].to_vec();
    }
    if units.is_empty() {
        return Err("ChatGPT Web Cookie header is empty".to_string());
    }

    // Bare session-token value (no `=` anywhere).
    if unit_pos(&units, b'=' as u16).is_none() {
        let mut cookies = Map::new();
        let arr = vec![cookie_object(
            b"__Secure-next-auth.session-token"
                .iter()
                .map(|&b| b as u16)
                .collect(),
            units.clone(),
            true,
        )];
        cookies.insert("cookies".into(), Value::Array(arr));
        cookies.insert("origins".into(), Value::Array(vec![]));
        return normalize_chat_gpt_web_storage_state(Value::Object(cookies));
    }

    let pairs = cookie_header_parts(&units)?;
    let has_session = pairs.iter().any(|(n, _)| is_session_token_name(n));
    if !has_session {
        // `header.includes(";") || header.includes("=")` — "=" is guaranteed
        // in this branch, so the splice fallback is dead code in the original.
        return Err(
            "ChatGPT Web Cookie header is missing __Secure-next-auth.session-token".to_string(),
        );
    }
    let cookies: Vec<Value> = pairs
        .into_iter()
        .map(|(n, v)| cookie_object(n, v, false))
        .collect();
    let mut root = Map::new();
    root.insert("cookies".into(), Value::Array(cookies));
    root.insert("origins".into(), Value::Array(vec![]));
    normalize_chat_gpt_web_storage_state(Value::Object(root))
}

// ---- contentText / flattenMessages / buildPrompt -------------------------------

fn content_text(value: &Value) -> Result<Vec<u16>, String> {
    match js_typeof(value) {
        "undefined" => return Ok(Vec::new()),
        "object" if value.is_null() => return Ok(Vec::new()),
        "string" => return Ok(units_of(value)),
        "object" if matches!(value, Value::Array(_)) => {}
        _ => return Err("ChatGPT Web clean-room adapter supports text content only".to_string()),
    }
    let mut parts: Vec<u16> = Vec::new();
    for part in value.as_array().unwrap() {
        if is_record(part)
            && matches!(prop(part, "type")?, Some(t) if {
                let tu = units_of(t);
                units_eq(&tu, "text") || units_eq(&tu, "input_text")
            })
            && prop(part, "text")?.is_some_and(|t| js_typeof(t) == "string")
        {
            parts.extend(units_of(prop(part, "text")?.unwrap()));
            continue;
        }
        let is_attachment = is_chat_gpt_web_attachment_content_part(part.clone())?;
        if matches!(is_attachment, Value::Bool(true)) {
            continue;
        }
        return Err("ChatGPT Web clean-room adapter received unsupported content".to_string());
    }
    Ok(parts)
}

/// SameValueZero-ish key compare for the callNameById map (string/number/bool/null).
fn js_key_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => units_of(a) == units_of(b),
        ("number", "number") => {
            js_values::js::as_number(a) == js_values::js::as_number(b)
                && !(js_values::js::as_number(a).unwrap_or(0.0).is_nan()
                    && js_values::js::as_number(b).unwrap_or(0.0).is_nan()
                    && false)
        }
        ("boolean", "boolean") => matches!((a, b), (Value::Bool(x), Value::Bool(y)) if x == y),
        ("object", "object") if a.is_null() && b.is_null() => true,
        ("undefined", "undefined") => true,
        _ => false,
    }
}

fn map_get<'a>(map: &'a [(Value, Value)], key: &Value) -> Option<&'a Value> {
    map.iter().find(|(k, _)| js_key_eq(k, key)).map(|(_, v)| v)
}

fn map_set(map: &mut Vec<(Value, Value)>, key: Value, val: Value) {
    if let Some(entry) = map.iter_mut().find(|(k, _)| js_key_eq(k, &key)) {
        entry.1 = val;
    } else {
        map.push((key, val));
    }
}

/// `flattenMessages(messages)` — returns the ordered line list.
fn flatten_messages(messages: &Value) -> Result<Vec<Vec<u16>>, String> {
    if !matches!(messages, Value::Array(_)) {
        // `for (const value of messages)` on a non-iterable.
        return Err("TypeError: messages is not iterable".to_string());
    }
    let mut call_name_by_id: Vec<(Value, Value)> = Vec::new();
    let mut system_lines: Vec<Vec<u16>> = Vec::new();
    let mut lines: Vec<Vec<u16>> = Vec::new();
    let mut saw_tool_activity = false;

    for value in messages.as_array().unwrap() {
        // `!isRecord(value) || typeof value.role !== "string"` — isRecord is
        // checked FIRST, so null/undefined/non-records get the plain Error,
        // never a property-access TypeError.
        if !is_record(value) {
            return Err("ChatGPT Web clean-room adapter received an invalid message".to_string());
        }
        let role_v = prop(value, "role")?.cloned().unwrap_or_else(undefined);
        if js_typeof(&role_v) != "string" {
            return Err("ChatGPT Web clean-room adapter received an invalid message".to_string());
        }
        // `contentText(value.content).trim()`
        let content_v = prop(value, "content")?.cloned().unwrap_or_else(undefined);
        let text = trim_units(&content_text(&content_v)?);
        let role_units = units_of(&role_v);

        if units_eq(&role_units, "system") || units_eq(&role_units, "developer") {
            if !text.is_empty() {
                system_lines.push(text);
            }
            continue;
        }
        if units_eq(&role_units, "user") {
            if !text.is_empty() {
                let mut line = b"User:\n".iter().map(|&b| b as u16).collect::<Vec<u16>>();
                line.extend(text);
                lines.push(line);
            }
            continue;
        }
        if units_eq(&role_units, "assistant") {
            let mut parts: Vec<Vec<u16>> = Vec::new();
            if !text.is_empty() {
                parts.push(text);
            }
            let tool_calls = prop(value, "tool_calls")?
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for call in &tool_calls {
                // `call?.function?.name`
                let func = opt_prop(call, "function");
                let name_v = func.and_then(|f| opt_prop(f, "name"));
                let name_units: Vec<u16> = match name_v {
                    Some(n) if js_typeof(n) == "string" => units_of(n),
                    _ => Vec::new(),
                };
                let raw_args = func.and_then(|f| opt_prop(f, "arguments")).cloned();
                // `typeof rawArgs === "string" && rawArgs ? rawArgs : JSON.stringify(rawArgs ?? {})`
                let args_str = match raw_args.as_ref().map(js_typeof) {
                    Some("string") => {
                        let u = units_of(raw_args.as_ref().unwrap());
                        if !u.is_empty() {
                            String::from_utf16_lossy(&u)
                        } else {
                            // empty string is falsy -> JSON.stringify("") = '""'
                            js_json_stringify(raw_args.as_ref().unwrap())?
                                .unwrap_or_else(|| "null".into())
                        }
                    }
                    _ => {
                        let arg = match &raw_args {
                            Some(v) if !(v.is_null() || js_values::js::is_undefined(v)) => {
                                v.clone()
                            }
                            _ => Value::Object(Map::new()),
                        };
                        js_json_stringify(&arg)?.unwrap_or_else(|| "null".into())
                    }
                };
                // `call?.id` truthy -> callNameById.set(call.id, name)
                if let Some(id) = opt_prop(call, "id")
                    && js_truthy(id)
                {
                    map_set(&mut call_name_by_id, id.clone(), str_value(&name_units));
                }
                // `<tool>{"name": ${JSON.stringify(name)}, "arguments": ${args}}</tool>`
                let name_json =
                    js_json_stringify(&str_value(&name_units))?.unwrap_or_else(|| "\"\"".into());
                let mut block = Vec::new();
                for u in "<tool>{\"name\": ".encode_utf16() {
                    block.push(u);
                }
                block.extend(name_json.encode_utf16());
                for u in ", \"arguments\": ".encode_utf16() {
                    block.push(u);
                }
                block.extend(args_str.encode_utf16());
                for u in "}</tool>".encode_utf16() {
                    block.push(u);
                }
                parts.push(block);
                saw_tool_activity = true;
            }
            if !parts.is_empty() {
                let mut line = b"Assistant:\n"
                    .iter()
                    .map(|&b| b as u16)
                    .collect::<Vec<u16>>();
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        line.push(b'\n' as u16);
                    }
                    line.extend(p.iter().copied());
                }
                lines.push(line);
            }
            continue;
        }
        if units_eq(&role_units, "tool") {
            // `(value.tool_call_id && callNameById.get(value.tool_call_id)) || value.name || "tool"`
            // JS || chain: first TRUTHY of [map lookup, name, "tool"]; the
            // interpolated `${name}` applies String() coercion.
            let tool_call_id = prop(value, "tool_call_id")?.cloned();
            let mapped = tool_call_id
                .as_ref()
                .filter(|v| js_truthy(v))
                .and_then(|id| map_get(&call_name_by_id, id))
                .filter(|v| js_truthy(v))
                .cloned();
            let name_val = match mapped {
                Some(v) => v,
                None => match prop(value, "name")? {
                    Some(v) if js_truthy(v) => v.clone(),
                    _ => str_value(&b"tool".iter().map(|&b| b as u16).collect::<Vec<_>>()),
                },
            };
            let name_str = js_to_string(&name_val)?;
            let mut line = Vec::new();
            for u in "Tool result (".encode_utf16() {
                line.push(u);
            }
            line.extend(name_str.encode_utf16());
            for u in "): ".encode_utf16() {
                line.push(u);
            }
            if text.is_empty() {
                for u in "(no output)".encode_utf16() {
                    line.push(u);
                }
            } else {
                line.extend(text);
            }
            lines.push(line);
            saw_tool_activity = true;
            continue;
        }
        // `does not support the "${value.role}" role` — role is a string.
        let role_str = String::from_utf16_lossy(&role_units);
        return Err(format!(
            "ChatGPT Web clean-room adapter does not support the \"{role_str}\" role"
        ));
    }

    if saw_tool_activity {
        let mut note = Vec::new();
        for u in "Continue the task using the tool results above. Do NOT repeat tool calls that already succeeded; perform the next step or give the final answer.".encode_utf16() {
            note.push(u);
        }
        lines.push(note);
    }
    // `[...systemLines, ...lines]` — system lines first.
    let mut out = system_lines;
    out.extend(lines);
    Ok(out)
}

/// JS truthiness over the wire representation.
fn js_truthy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "string" => !units_of(v).is_empty(),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "boolean" => matches!(v, Value::Bool(true)),
        "bigint" => {
            let s = marker(v, "$bigint").and_then(Value::as_str).unwrap_or("");
            s != "0"
        }
        "object" => !v.is_null(),
        _ => false,
    }
}

// ---- reasoningEffort / effortIndex / normalizedModel / resolveSelection --------

fn reasoning_effort(body: &Value) -> Option<Vec<u16>> {
    if let Some(v) = prop(body, "reasoning_effort").ok().flatten()
        && js_typeof(v) == "string"
    {
        return Some(lower_units(&units_of(v)));
    }
    let reasoning = prop(body, "reasoning").ok().flatten();
    if let Some(r) = reasoning.filter(|r| is_record(r))
        && let Some(e) = opt_prop(r, "effort")
        && js_typeof(e) == "string"
    {
        return Some(lower_units(&units_of(e)));
    }
    None
}

fn effort_index(effort: Option<&[u16]>) -> Result<i64, String> {
    let e = effort.unwrap_or(&[]);
    if e.is_empty() || units_eq(e, "medium") {
        return Ok(1);
    }
    if ["none", "off", "minimal", "low"]
        .iter()
        .any(|s| units_eq(e, s))
    {
        return Ok(0);
    }
    if units_eq(e, "high") {
        return Ok(2);
    }
    if units_eq(e, "xhigh") || units_eq(e, "max") {
        return Ok(3);
    }
    let s = String::from_utf16_lossy(e);
    Err(format!(
        "ChatGPT Web clean-room adapter does not support reasoning effort {s}"
    ))
}

fn normalized_model(value: &Value) -> Result<Vec<u16>, String> {
    // `value.trim()` — null/undefined raise the property-access TypeError;
    // other non-strings raise "value.trim is not a function".
    match js_typeof(value) {
        "string" => {}
        "undefined" => {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'trim')".to_string(),
            );
        }
        "object" if value.is_null() => {
            return Err("TypeError: Cannot read properties of null (reading 'trim')".to_string());
        }
        _ => return Err("TypeError: value.trim is not a function".to_string()),
    }
    let mut u = trim_units(&units_of(value));
    u = lower_units(&u);
    // .replace(/^chatgpt-web\//, "").replace(/^cgpt-web\//, "")
    for prefix in ["chatgpt-web/", "cgpt-web/"] {
        let p: Vec<u16> = prefix.encode_utf16().collect();
        if u.len() >= p.len() && &u[..p.len()] == p.as_slice() {
            u = u[p.len()..].to_vec();
        }
    }
    // .replace(/\./g, "-")
    for x in u.iter_mut() {
        if *x == b'.' as u16 {
            *x = b'-' as u16;
        }
    }
    Ok(u)
}

/// `resolveSelection(model, body)`.
fn resolve_selection(model: &Value, body: &Value) -> Result<Value, String> {
    let normalized = normalized_model(model)?;
    let picker = |label: &str, idx: i64| {
        let mut o = Map::new();
        o.insert(
            "kind".into(),
            str_value(&b"picker".iter().map(|&b| b as u16).collect::<Vec<_>>()),
        );
        o.insert(
            "modelLabel".into(),
            str_value(&label.encode_utf16().collect::<Vec<_>>()),
        );
        o.insert("effortIndex".into(), js_values::js::number(idx as f64));
        Value::Object(o)
    };
    let free = |think: bool| {
        let mut o = Map::new();
        o.insert(
            "kind".into(),
            str_value(&b"free".iter().map(|&b| b as u16).collect::<Vec<_>>()),
        );
        o.insert("thinkEnabled".into(), Value::Bool(think));
        Value::Object(o)
    };
    if units_eq(&normalized, "gpt-5-6-luna-free") {
        return Ok(free(false));
    }
    if units_eq(&normalized, "gpt-5-6-luna-free-thinking") {
        return Ok(free(true));
    }
    if units_eq(&normalized, "gpt-5-6-pro") {
        return Ok(picker("GPT-5.6 Sol", 4));
    }
    if units_eq(&normalized, "gpt-5-6-instant") || units_eq(&normalized, "gpt-5-6") {
        return Ok(picker("GPT-5.6 Sol", 0));
    }
    if units_eq(&normalized, "gpt-5-6-thinking") || units_eq(&normalized, "gpt-5-6-sol") {
        let idx = effort_index(reasoning_effort(body).as_deref())?;
        return Ok(picker("GPT-5.6 Sol", idx));
    }
    if units_eq(&normalized, "gpt-5-5-pro") {
        return Ok(picker("GPT-5.5", 4));
    }
    if units_eq(&normalized, "gpt-5-5-instant") {
        return Ok(picker("GPT-5.5", 0));
    }
    if units_eq(&normalized, "gpt-5-5") || units_eq(&normalized, "gpt-5-5-thinking") {
        let idx = effort_index(reasoning_effort(body).as_deref())?;
        return Ok(picker("GPT-5.5", idx));
    }
    let model_str = js_to_string(model)?;
    Err(format!(
        "ChatGPT Web clean-room adapter received an unsupported model: {model_str}"
    ))
}

// ---- buildPrompt -----------------------------------------------------------------

struct BuiltPrompt {
    prompt: Vec<u16>,
    has_tools: Value,
    requested_tools: Value,
}

fn build_prompt(body: &Value) -> Result<BuiltPrompt, String> {
    let messages_v = prop(body, "messages")?;
    let messages_ok = matches!(messages_v, Some(Value::Array(_)))
        && messages_v
            .unwrap()
            .as_array()
            .is_some_and(|a| !a.is_empty());
    if !messages_ok {
        return Err("ChatGPT Web clean-room adapter requires messages".to_string());
    }
    let messages = messages_v.unwrap();
    let only = &messages.as_array().unwrap()[0];
    let tools_v = prop(body, "tools")?.cloned().unwrap_or_else(undefined);
    let has_tools_arr =
        matches!(&tools_v, Value::Array(_)) && tools_v.as_array().is_some_and(|a| !a.is_empty());
    let is_plain_turn = messages.as_array().unwrap().len() == 1
        && is_record(only)
        && prop(only, "role")?
            .is_some_and(|r| js_typeof(r) == "string" && units_eq(&units_of(r), "user"))
        && !has_tools_arr;

    let (prompt_units, has_tools, requested_tools);
    if is_plain_turn {
        let content_v = prop(only, "content")?.cloned().unwrap_or_else(undefined);
        prompt_units = content_text(&content_v)?;
        has_tools = Value::Bool(false);
        requested_tools = undefined();
    } else {
        // `prepareToolMessages(body, body.messages)` — entropy nonce cannot
        // cross the wire (see module docs); recorded cases carry no tools.
        let effective = prepare_tool_messages(body.clone(), messages.clone(), None)?;
        has_tools = prop(&effective, "hasTools")?
            .cloned()
            .unwrap_or_else(|| Value::Bool(false));
        requested_tools = prop(&effective, "requestedTools")?
            .cloned()
            .unwrap_or_else(undefined);
        let eff_msgs = prop(&effective, "effectiveMessages")?
            .cloned()
            .unwrap_or_else(undefined);
        let lines = flatten_messages(&eff_msgs)?;
        // `.join("\n\n")`
        let mut joined: Vec<u16> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if i > 0 {
                joined.extend("\n\n".encode_utf16());
            }
            joined.extend(l.iter().copied());
        }
        prompt_units = joined;
    }

    if trim_units(&prompt_units).is_empty() {
        return Err("ChatGPT Web clean-room adapter requires non-empty text".to_string());
    }
    if utf8_byte_len(&prompt_units) > 4 * 1024 * 1024 {
        return Err("ChatGPT Web clean-room adapter prompt is too large".to_string());
    }
    Ok(BuiltPrompt {
        prompt: prompt_units,
        has_tools,
        requested_tools,
    })
}

// ---- public ports ---------------------------------------------------------------

/// Port of `prepareChatGptWebBrowserRequest`
/// (`open-sse/executors/chatgpt-web/adapter.js:325`).
pub fn prepare_chat_gpt_web_browser_request(model: Value, body: Value) -> Result<Value, String> {
    if !is_record(&body) {
        return Err("ChatGPT Web clean-room adapter requires an object body".to_string());
    }
    let built = build_prompt(&body)?;
    let selection = resolve_selection(&model, &body)?;
    let messages_v = prop(&body, "messages")?.cloned().unwrap_or_else(undefined);
    let attachments = extract_chat_gpt_web_attachment_sources(messages_v)?;
    let mut o = Map::new();
    o.insert("prompt".into(), str_value(&built.prompt));
    o.insert("selection".into(), selection);
    o.insert("attachments".into(), attachments);
    o.insert("hasTools".into(), built.has_tools);
    o.insert("requestedTools".into(), built.requested_tools);
    Ok(Value::Object(o))
}

/// Port of `resolveChatGptWebPluginHints`
/// (`open-sse/executors/chatgpt-web/adapter.js:338`).
pub fn resolve_chat_gpt_web_plugin_hints(value: Value) -> Result<Value, String> {
    if value.is_null() || js_values::js::is_undefined(&value) {
        return Ok(Value::Array(vec![]));
    }
    let list: Vec<Value> = if let Value::Array(items) = &value {
        items.clone()
    } else if js_typeof(&value) == "string" {
        // `value.split(/[,\n]/)` — ',' or '\n' separators.
        let mut parts = Vec::new();
        let mut cur: Vec<u16> = Vec::new();
        for &u in &units_of(&value) {
            if u == b',' as u16 || u == b'\n' as u16 {
                parts.push(str_value(&cur));
                cur = Vec::new();
            } else {
                cur.push(u);
            }
        }
        parts.push(str_value(&cur));
        parts
    } else {
        Vec::new()
    };

    let mut seen: Vec<Vec<u16>> = Vec::new();
    let mut hints = Vec::new();
    for raw in &list {
        let hint_units: Vec<u16> = if js_typeof(raw) == "string" {
            trim_units(&units_of(raw))
        } else {
            Vec::new()
        };
        // `/^plugin:[A-Za-z0-9_-]+$/`
        let valid = {
            const P: &str = "plugin:";
            let p: Vec<u16> = P.encode_utf16().collect();
            hint_units.len() > p.len()
                && &hint_units[..p.len()] == p.as_slice()
                && hint_units[p.len()..].iter().all(|&u| {
                    is_ascii_digit(u)
                        || (b'a' as u16..=b'z' as u16).contains(&u)
                        || (b'A' as u16..=b'Z' as u16).contains(&u)
                        || u == b'_' as u16
                        || u == b'-' as u16
                })
        };
        if !valid || seen.contains(&hint_units) {
            continue;
        }
        seen.push(hint_units.clone());
        hints.push(str_value(&hint_units));
    }
    Ok(Value::Array(hints))
}

/// Port of `readStorageState` (`open-sse/executors/chatgpt-web/adapter.js:356`).
pub fn read_storage_state(credentials: Value) -> Result<Value, String> {
    let provider_data = prop(&credentials, "providerSpecificData")?.cloned();
    let storage_state_v = provider_data
        .as_ref()
        .and_then(|p| opt_prop(p, "storageState"))
        .cloned();
    let raw = match storage_state_v {
        Some(v) if !(v.is_null() || js_values::js::is_undefined(&v)) => v,
        _ => prop(&credentials, "apiKey")?
            .cloned()
            .unwrap_or_else(undefined),
    };
    if js_typeof(&raw) == "string" {
        let trimmed = trim_units(&units_of(&raw));
        if trimmed.first() == Some(&(b'{' as u16)) {
            // try { normalize(JSON.parse(trimmed)) } catch { invalid JSON }
            let text = String::from_utf16_lossy(&trimmed);
            let result = match serde_json::from_str::<Value>(&text) {
                Ok(v) => normalize_chat_gpt_web_storage_state(v),
                Err(_) => Err(String::new()),
            };
            return match result {
                Ok(v) => Ok(v),
                Err(_) => Err("ChatGPT Web browser storage state JSON is invalid".to_string()),
            };
        }
        return chat_gpt_web_storage_state_from_cookie_header(str_value(&trimmed));
    }
    normalize_chat_gpt_web_storage_state(raw)
}
