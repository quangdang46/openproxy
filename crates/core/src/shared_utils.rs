#![forbid(unsafe_code)]

//! Shared utils — API-key parse/CRC, bulk-add planning, classnames,
//! status variants, deactivated providers, error codes, allow lists,
//! key-access columns, Qoder model names, provider model rows, proxy
//! pool selection, model-value collection.
//!
//! Real-Rust port of `src/shared/utils/`, migrated off the
//!
//! API boundary: signatures are already close to typed (`String`,
//! `Vec`, `Option`, `Value`); `Value` args keep wire markers
//! (`$utf16`, `$num`, `$undefined`, `$bigint`, `$set`, `$date`) so the
//! recorded corpus replays verbatim.
//!
//! API.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`API_KEY_SECRET` env** is read at call time with the JS
//!   fallback `"endpoint-proxy-api-key-secret"` — identical to the
//!   JS module.
//! - **Error strings are `err.message`-only** (no `TypeError:`
//!   prefix), matching the recorded oracle.
//!
//! ## Transition artifacts
//!
//! during the JS→Rust transition. Slated for deletion — see
//! `Cargo.toml`.

use serde_json::{Map, Value};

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

// ---- shared JS-semantics helpers (same conventions as sibling crates) ---------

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
        "number" => as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `v === "literal"` — strict equality, string type required (UTF-16 units).
fn is_str(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units(v).is_some_and(|u| units_is(&u, s))
}

fn units_is(u: &[u16], s: &str) -> bool {
    u.len() == s.len() && u.iter().copied().eq(s.encode_utf16())
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

const JS_WS_UNITS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_ws(u: u16) -> bool {
    JS_WS_UNITS.contains(&u)
}

/// `String.prototype.trim` on UTF-16 units → surviving slice.
fn trim_units(units: &[u16]) -> &[u16] {
    let start = units
        .iter()
        .position(|u| !is_js_ws(*u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_js_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    &units[start..end.max(start)]
}

/// `str.trim()` for a plain Rust string, JS whitespace semantics.
fn js_trim_str(s: &str) -> &str {
    let is_ws = |c: char| -> bool {
        let u = c as u32;
        matches!(
            u,
            0x20 | 0x09 | 0x0a | 0x0d | 0x0b | 0x0c | 0xa0 | 0x1680 | 0x2000
                ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
        )
    };
    let start = s
        .char_indices()
        .find(|(_, c)| !is_ws(*c))
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    let end = s
        .char_indices()
        .rfind(|(_, c)| !is_ws(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(start);
    &s[start..end.max(start)]
}

/// `str.replace(/\s+/g, " ")` on UTF-16 units.
fn collapse_js_ws(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut in_ws = false;
    for &u in units {
        if is_js_ws(u) {
            if !in_ws {
                out.push(0x20);
                in_ws = true;
            }
        } else {
            out.push(u);
            in_ws = false;
        }
    }
    out
}

/// JS `String(value)` / `${value}` for the wire domain, as UTF-16 units.
fn js_to_string_units(v: &Value) -> Vec<u16> {
    if let Some(u) = string_units(v) {
        return u;
    }
    match js_typeof(v) {
        "undefined" => u16s("undefined"),
        "boolean" => u16s(if matches!(v, Value::Bool(true)) {
            "true"
        } else {
            "false"
        }),
        "number" => {
            let n = as_number(v).unwrap_or(f64::NAN);
            u16s(&number_to_string(n))
        }
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(u16s)
            .unwrap_or_default(),
        "object" => {
            if v.is_null() {
                u16s("null")
            } else if let Some(d) = marker(v, "$date") {
                date_to_string_units(d)
            } else if marker(v, "$map").is_some() {
                u16s("[object Map]")
            } else if marker(v, "$set").is_some() {
                u16s("[object Set]")
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let is_buf = marker(v, "$buffer").is_some();
                let arr = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                if is_buf {
                    // Buffer#toString → utf8 with U+FFFD for bad sequences.
                    let bytes: Vec<u8> = arr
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
                        })
                        .collect();
                    String::from_utf8_lossy(&bytes).encode_utf16().collect()
                } else {
                    // Uint8Array#toString → Array join(",")
                    let mut out = Vec::new();
                    for (i, b) in arr.iter().enumerate() {
                        if i > 0 {
                            out.push(0x2C);
                        }
                        let n = as_number(b).unwrap_or(f64::NAN);
                        out.extend(u16s(&number_to_string(n)));
                    }
                    out
                }
            } else if let Value::Array(items) = v {
                // Array#toString → join(","); null/undefined elements → "".
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(0x2C);
                    }
                    if item.is_null() || is_undef(item) {
                        continue;
                    }
                    out.extend(js_to_string_units(item));
                }
                out
            } else {
                u16s("[object Object]")
            }
        }
        _ => Vec::new(),
    }
}

/// V8 `Date.prototype.toString()` rendered in UTC: the host timezone is not
/// reproducible without ICU data; recorded host-TZ outputs are inherently
/// non-portable (same approximation as antigravity-to-openai-request).
fn date_to_string_units(d: &Value) -> Vec<u16> {
    let iso = d.as_str().unwrap_or("");
    if iso == "Invalid" {
        return u16s("Invalid Date");
    }
    let b = iso.as_bytes();
    let num = |i: usize, n: usize| -> Option<i64> {
        let s = std::str::from_utf8(b.get(i..i + n)?).ok()?;
        if s.bytes().all(|c| c.is_ascii_digit()) {
            s.parse().ok()
        } else {
            None
        }
    };
    let (y, mo, da, h, mi, se) = match (
        num(0, 4),
        num(5, 2),
        num(8, 2),
        num(11, 2),
        num(14, 2),
        num(17, 2),
    ) {
        (Some(y), Some(mo), Some(da), Some(h), Some(mi), Some(se))
            if b.get(4) == Some(&b'-') && b.get(7) == Some(&b'-') && b.get(10) == Some(&b'T') =>
        {
            (y, mo, da, h, mi, se)
        }
        _ => return u16s("Invalid Date"),
    };
    // Days since epoch (civil calendar algorithm).
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let weekday = (days + 4).rem_euclid(7); // 1970-01-01 was Thursday
    const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {} {:02} {:04} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        WD[weekday as usize],
        MO[(mo - 1) as usize],
        da,
        y,
        h,
        mi,
        se
    )
    .encode_utf16()
    .collect()
}

/// `===` strict equality for wire values. Objects/arrays compare by
/// allocation identity — correct for cross-argument comparisons, since each
/// decoded arg is a distinct JS object graph.
fn strict_eq(a: &Value, b: &Value) -> bool {
    use std::ptr;
    let ta = js_typeof(a);
    let tb = js_typeof(b);
    if ta != tb {
        return false;
    }
    match ta {
        "number" => {
            let (x, y) = (as_number(a), as_number(b));
            match (x, y) {
                (Some(x), Some(y)) => x == y && !x.is_nan() && !y.is_nan(),
                _ => false,
            }
        }
        "string" => string_units(a)
            .zip(string_units(b))
            .is_some_and(|(x, y)| x == y),
        "bigint" => marker(a, "$bigint") == marker(b, "$bigint"),
        "undefined" => true,
        "boolean" => matches!((a, b), (Value::Bool(x), Value::Bool(y)) if x == y),
        "object" => {
            if a.is_null() || b.is_null() {
                a.is_null() && b.is_null()
            } else {
                ptr::eq(a, b)
            }
        }
        _ => false,
    }
}

/// `Set.prototype.has` / `Map` key equality: SameValueZero — NaN equals NaN,
/// +0/-0 equal, objects by identity.
fn same_value_zero(a: &Value, b: &Value) -> bool {
    if strict_eq(a, b) {
        return true;
    }
    if js_typeof(a) == "number"
        && js_typeof(b) == "number"
        && let (Some(x), Some(y)) = (as_number(a), as_number(b))
    {
        return x.is_nan() && y.is_nan();
    }
    false
}

fn set_marker(items: Vec<Value>) -> Value {
    let mut o = Map::new();
    o.insert("$set".into(), Value::Array(items));
    Value::Object(o)
}

/// `Cannot read properties of {null|undefined} (reading '{key}')`.
fn null_read_err(v: &Value, key: &str) -> String {
    let t = if v.is_null() { "null" } else { "undefined" };
    format!("Cannot read properties of {t} (reading '{key}')")
}

/// `{recv}.{method} is not a function` for missing methods.
fn method_err(recv: &str, method: &str) -> String {
    format!("{recv}.{method} is not a function")
}

/// `Array.isArray(v)`.
fn is_array(v: &Value) -> bool {
    matches!(v, Value::Array(_))
}

/// Object entries in JS order: canonical array-index keys ascending first,
/// then remaining keys in insertion order.
fn ordered_entries(o: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(u64, &String, &Value)> = Vec::new();
    let mut rest: Vec<(&String, &Value)> = Vec::new();
    for (k, v) in o.iter() {
        let n = if !k.is_empty()
            && k.bytes().all(|b| b.is_ascii_digit())
            && (k == "0" || !k.starts_with('0'))
        {
            k.parse::<u64>().ok().filter(|n| *n < 4_294_967_295)
        } else {
            None
        };
        match n {
            Some(n) => indexed.push((n, k, v)),
            None => rest.push((k, v)),
        }
    }
    indexed.sort_by_key(|(n, _, _)| *n);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// JSON.stringify of an array of JS strings (keyAccess columns).
fn js_json_string_array(items: &[Value]) -> String {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let units = string_units(item).unwrap_or_default();
        out.push_str(&js_json_quote_units(&units));
    }
    out.push(']');
    out
}

/// JSON string literal for UTF-16 units: lone surrogates escape as \uXXXX,
/// well-formed pairs emit their UTF-8 char, controls use JS short escapes.
fn js_json_quote_units(units: &[u16]) -> String {
    let mut out = String::with_capacity(units.len() + 2);
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&units[i + 1])
        {
            let cp = 0x10000 + (((u as u32 - 0xD800) << 10) | (units[i + 1] as u32 - 0xDC00));
            if let Some(c) = char::from_u32(cp) {
                out.push(c);
            }
            i += 2;
            continue;
        }
        match u {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0A => out.push_str("\\n"),
            0x0C => out.push_str("\\f"),
            0x0D => out.push_str("\\r"),
            0x00..=0x1F | 0xD800..=0xDFFF => out.push_str(&format!("\\u{u:04x}")),
            _ => {
                if let Some(c) = char::from_u32(u as u32) {
                    out.push(c);
                }
            }
        }
        i += 1;
    }
    out.push('"');
    out
}

/// JSON.parse of a JS string's units; None on parse failure (caller maps to []).
fn js_json_parse_str(units: &[u16]) -> Option<Value> {
    let s = String::from_utf16_lossy(units);
    serde_json::from_str::<Value>(s.trim()).ok()
}

// ---- apiKey.js ---------------------------------------------------------------

/// `crypto.createHmac("sha256", API_KEY_SECRET).update(machineId + keyId)
///  .digest("hex").slice(0,8)`.
fn generate_crc(machine_id: &str, key_id: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let secret = std::env::var("API_KEY_SECRET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "endpoint-proxy-api-key-secret".to_string());
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts any key length"); // INFALLIBLE: HMAC key any length
    mac.update(machine_id.as_bytes());
    mac.update(key_id.as_bytes());
    let digest = mac.finalize().into_bytes();
    digest[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// Port of `parseApiKey` (`src/shared/utils/apiKey.js:49`).
pub fn parse_api_key(api_key: String) -> Result<Option<serde_json::Value>, String> {
    if api_key.is_empty() || !api_key.starts_with("sk-") {
        return Ok(None);
    }
    let parts: Vec<&str> = api_key.split('-').collect();
    if parts.len() == 4 {
        let (machine_id, key_id, crc) = (parts[1], parts[2], parts[3]);
        if crc != generate_crc(machine_id, key_id) {
            return Ok(None);
        }
        let mut o = Map::new();
        o.insert("machineId".into(), Value::String(machine_id.to_string()));
        o.insert("keyId".into(), Value::String(key_id.to_string()));
        o.insert("isNewFormat".into(), Value::Bool(true));
        return Ok(Some(Value::Object(o)));
    }
    if parts.len() == 2 {
        let mut o = Map::new();
        o.insert("machineId".into(), Value::Null);
        o.insert("keyId".into(), Value::String(parts[1].to_string()));
        o.insert("isNewFormat".into(), Value::Bool(false));
        return Ok(Some(Value::Object(o)));
    }
    Ok(None)
}

/// Port of `verifyApiKeyCrc` (`src/shared/utils/apiKey.js:78`).
pub fn verify_api_key_crc(api_key: String) -> Result<bool, String> {
    // parseApiKey already validates the CRC for the new format; old format
    // has no CRC and is valid once parsed.
    Ok(parse_api_key(api_key)?.is_some())
}

/// Port of `isNewFormatKey` (`src/shared/utils/apiKey.js:94`).
pub fn is_new_format_key(api_key: String) -> Result<bool, String> {
    Ok(parse_api_key(api_key)?
        .and_then(|v| safe_prop(&v, "isNewFormat").cloned())
        .is_some_and(|v| v == Value::Bool(true)))
}

// ---- bulkAdd.js ---------------------------------------------------------------

/// `parseLine` (private) → (baseName, apiKey, providerSpecificData?).
fn parse_bulk_line(line: &str, is_cloudflare_ai: bool) -> (String, String, Option<Value>) {
    // /^LLM\|/i on the trimmed line — ASCII case-insensitive prefix, matched
    // on UTF-16 code units (byte slicing would panic inside multi-byte chars).
    if !is_cloudflare_ai && has_llm_pipe_prefix(line) {
        return ("LLM".to_string(), line.to_string(), None);
    }
    let parts: Vec<&str> = line.split('|').collect();
    if is_cloudflare_ai && parts.len() >= 3 {
        let base = js_trim_str(parts[0]);
        let api_key = js_trim_str(&parts[1..parts.len() - 1].join("|")).to_string();
        let account_id = js_trim_str(parts[parts.len() - 1]);
        let mut psd = Map::new();
        psd.insert("accountId".into(), Value::String(account_id.to_string()));
        return (
            if base.is_empty() {
                "Key".into()
            } else {
                base.to_string()
            },
            api_key,
            Some(Value::Object(psd)),
        );
    }
    if parts.len() >= 2 {
        let base = js_trim_str(parts[0]);
        let api_key = js_trim_str(&parts[1..].join("|")).to_string();
        return (
            if base.is_empty() {
                "Key".into()
            } else {
                base.to_string()
            },
            api_key,
            None,
        );
    }
    ("Key".to_string(), js_trim_str(parts[0]).to_string(), None)
}

/// `/^LLM\|/i` — first four UTF-16 units are `L`,`L`,`M`,`|` (L/M any case).
fn has_llm_pipe_prefix(line: &str) -> bool {
    let mut it = line.encode_utf16();
    let (Some(a), Some(b), Some(c), Some(d)) = (it.next(), it.next(), it.next(), it.next()) else {
        return false;
    };
    let lower = |u: u16, c: char| u == c as u16 || u == c.to_ascii_uppercase() as u16;
    lower(a, 'l') && lower(b, 'l') && lower(c, 'm') && d == '|' as u16
}

/// Port of `planBulkAdd` (`src/shared/utils/bulkAdd.js:65`).
pub fn plan_bulk_add(
    lines: Vec<String>,
    existing_names: Option<serde_json::Value>,
    opts: serde_json::Value,
) -> Result<Vec<serde_json::Value>, String> {
    // `planBulkAdd(lines, existingNames, opts = {})` then
    // `const { isCloudflareAi = false } = opts;` — `undefined` hits the `{}`
    // default, `null` throws "Cannot read properties of null (reading
    // 'isCloudflareAi')"; primitives box to objects with no such prop → false.
    // `opts` arrives as a `Value` (not `Option`) so JS `null` stays `Null`.
    let is_cf = if opts.is_null() {
        return Err("Cannot read properties of null (reading 'isCloudflareAi')".into());
    } else {
        safe_prop(&opts, "isCloudflareAi")
            .cloned()
            .unwrap_or_else(|| Value::Bool(false))
    };
    let is_cf_flag = js_truthy(&is_cf);

    // `new Set(safeExisting.map(n => typeof n === "string" ? n.toLowerCase() : ""))`
    let mut used: Vec<String> = Vec::new();
    if let Some(en) = &existing_names
        && let Value::Array(items) = en
    {
        for n in items {
            if js_typeof(n) == "string" {
                let units = string_units(n).unwrap_or_default();
                used.push(String::from_utf16_lossy(&units).to_lowercase());
            } else {
                used.push(String::new());
            }
        }
    }

    let mut out = Vec::new();
    'lines: for raw in &lines {
        // `const line = typeof raw === "string" ? raw.trim() : ""` — signature
        // is Vec<String> so raw is always a string.
        let trimmed = js_trim_str(raw);
        if trimmed.is_empty() {
            continue;
        }
        let (base, api_key, psd) = parse_bulk_line(trimmed, is_cf_flag);
        if api_key.is_empty() {
            continue;
        }
        // Gap-fill smallest free "<base> <n>".
        let mut idx = 1u64;
        let name = loop {
            let candidate = format!("{base} {idx}");
            let key = candidate.to_lowercase();
            if !used.contains(&key) {
                break candidate;
            }
            idx += 1;
        };
        used.push(name.to_lowercase());
        let mut entry = Map::new();
        entry.insert("name".into(), Value::String(name));
        entry.insert("apiKey".into(), Value::String(api_key));
        entry.insert("skipped".into(), Value::Bool(false));
        if let Some(p) = psd {
            entry.insert("providerSpecificData".into(), p);
        }
        out.push(Value::Object(entry));
        if idx == u64::MAX {
            break 'lines; // unreachable; keeps the loop total
        }
    }
    Ok(out)
}

// ---- cn.js --------------------------------------------------------------------

/// Port of `cn` (`src/shared/utils/cn.js:4`).
pub fn cn(classes: Option<Vec<serde_json::Value>>) -> Result<serde_json::Value, String> {
    // classes.filter(Boolean).join(" ").replace(/\s+/g," ").trim()
    let mut joined: Vec<u16> = Vec::new();
    let mut first = true;
    for c in classes.unwrap_or_default() {
        if !js_truthy(&c) {
            continue;
        }
        if !first {
            joined.push(0x20);
        }
        first = false;
        joined.extend(js_to_string_units(&c));
    }
    let collapsed = collapse_js_ws(&joined);
    Ok(utf16_string(trim_units(&collapsed)))
}

// ---- connectionStatus.js --------------------------------------------------------

/// Port of `getStatusVariant` (`src/shared/utils/connectionStatus.js:1`).
pub fn get_status_variant(
    is_active: serde_json::Value,
    effective_status: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if is_active == Value::Bool(false) {
        return Ok(Value::String("default".into()));
    }
    if is_str(&effective_status, "active") || is_str(&effective_status, "success") {
        return Ok(Value::String("success".into()));
    }
    if is_str(&effective_status, "error")
        || is_str(&effective_status, "expired")
        || is_str(&effective_status, "unavailable")
    {
        return Ok(Value::String("error".into()));
    }
    Ok(Value::String("default".into()))
}

/// Port of `getDeactivatedProviderIds` (`src/shared/utils/connectionStatus.js:14`).
pub fn get_deactivated_provider_ids(
    connections: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `for (const c of connections || [])` — falsy → empty iteration.
    if !js_truthy(&connections) {
        return Ok(set_marker(Vec::new()));
    }
    let items: Vec<Value> = match &connections {
        Value::Array(a) => a.clone(),
        Value::String(_) => {
            // for..of string yields code points; each is a string with no
            // .provider → contributes nothing. Equivalent to empty.
            Vec::new()
        }
        Value::Object(_) => {
            if let Some(s) = marker(&connections, "$set").and_then(|s| s.as_array()) {
                s.clone()
            } else {
                // $map iterates [k,v] pair arrays (no .provider); plain
                // objects are not iterable.
                if marker(&connections, "$map").is_some() {
                    Vec::new()
                } else {
                    return Err("(connections || []) is not iterable".into());
                }
            }
        }
        _ => return Err("(connections || []) is not iterable".into()),
    };

    // byProvider: key → {total, active}; JS object key order puts canonical
    // array indices first (ascending), then insertion order.
    let mut keys: Vec<Vec<u16>> = Vec::new();
    let mut totals: Vec<usize> = Vec::new();
    let mut actives: Vec<usize> = Vec::new();
    for c in &items {
        // `c?.provider` — null/undefined → skip; primitives → undefined.
        let provider = match c {
            Value::Object(o) => o.get("provider"),
            _ => None,
        };
        let Some(provider) = provider else { continue };
        if !js_truthy(provider) {
            continue;
        }
        // Property key = ToString(provider).
        let key = js_to_string_units(provider);
        let idx = match keys.iter().position(|k| *k == key) {
            Some(i) => i,
            None => {
                keys.push(key);
                totals.push(0);
                actives.push(0);
                keys.len() - 1
            }
        };
        totals[idx] += 1;
        // `c.isActive !== false` — only literal false deactivates.
        let is_false =
            matches!(c, Value::Object(o) if o.get("isActive") == Some(&Value::Bool(false)));
        if !is_false {
            actives[idx] += 1;
        }
    }

    let mut indexed: Vec<(u64, usize)> = Vec::new();
    let mut rest: Vec<usize> = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        let s = String::from_utf16_lossy(key);
        let n = if !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_digit())
            && (s == "0" || !s.starts_with('0'))
        {
            s.parse::<u64>().ok().filter(|n| *n < 4_294_967_295)
        } else {
            None
        };
        match n {
            Some(n) => indexed.push((n, i)),
            None => rest.push(i),
        }
    }
    indexed.sort_by_key(|(n, _)| *n);
    let mut out = Vec::new();
    for (_, i) in indexed.into_iter().chain(rest.into_iter().map(|i| (0, i))) {
        if totals[i] > 0 && actives[i] == 0 {
            out.push(utf16_string(&keys[i]));
        }
    }
    Ok(set_marker(out))
}

// ---- index.js ------------------------------------------------------------------

/// Port of `getErrorCode` (`src/shared/utils/index.js:20`).
pub fn get_error_code(last_error: String) -> Result<Option<String>, String> {
    if last_error.is_empty() {
        return Ok(None);
    }
    // /\b([45]\d{2})\b/ — JS \b and \w are ASCII ([A-Za-z0-9_]).
    let u: Vec<u16> = last_error.encode_utf16().collect();
    let is_word = |c: u16| matches!(c, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x5F);
    let is_digit = |c: u16| matches!(c, 0x30..=0x39);
    for i in 0..u.len().saturating_sub(2) {
        if !(u[i] == u16::from(b'4') || u[i] == u16::from(b'5')) {
            continue;
        }
        if !(is_digit(u[i + 1]) && is_digit(u[i + 2])) {
            continue;
        }
        // \b before position i (i is a word char): i==0 or prev non-word.
        if i > 0 && is_word(u[i - 1]) {
            continue;
        }
        // \b after position i+3: end or next non-word.
        if i + 3 < u.len() && is_word(u[i + 3]) {
            continue;
        }
        let s: String = u[i..i + 3]
            .iter()
            .map(|&c| char::from_u32(c as u32).unwrap_or('?'))
            .collect();
        return Ok(Some(s));
    }
    Ok(Some("ERR".into()))
}

// ---- keyAccess.js ---------------------------------------------------------------

/// `normalizeAllowList` core → trimmed, case-insensitively deduped JS strings.
fn normalize_allow_entries(list: &Value) -> Vec<Value> {
    let Value::Array(items) = list else {
        return Vec::new();
    };
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for item in items {
        if js_typeof(item) != "string" {
            continue;
        }
        let units = string_units(item).unwrap_or_default();
        let trimmed = trim_units(&units);
        if trimmed.is_empty() {
            continue;
        }
        let key = String::from_utf16_lossy(trimmed).to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(utf16_string(trimmed));
    }
    out
}

/// Port of `normalizeAllowList` (`src/shared/utils/keyAccess.js:13`).
pub fn normalize_allow_list(list: serde_json::Value) -> Result<serde_json::Value, String> {
    Ok(Value::Array(normalize_allow_entries(&list)))
}

/// Port of `keyAccessFromColumns` (`src/shared/utils/keyAccess.js:36`).
pub fn key_access_from_columns(
    restricted_col: serde_json::Value,
    allow_col: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `restrictedCol === 1 || restrictedCol === true`
    let restricted = (js_typeof(&restricted_col) == "number"
        && as_number(&restricted_col) == Some(1.0))
        || restricted_col == Value::Bool(true);
    if !restricted {
        let mut o = Map::new();
        o.insert("restricted".into(), Value::Bool(false));
        o.insert("allow".into(), Value::Array(vec![]));
        return Ok(Value::Object(o));
    }
    // `typeof allowCol === "string" && allowCol` → JSON.parse try/catch.
    let mut parsed = Value::Array(vec![]);
    if js_typeof(&allow_col) == "string"
        && let Some(units) = string_units(&allow_col)
        && !units.is_empty()
    {
        parsed = js_json_parse_str(&units).unwrap_or(Value::Array(vec![]));
    }
    let mut o = Map::new();
    o.insert("restricted".into(), Value::Bool(true));
    o.insert(
        "allow".into(),
        Value::Array(normalize_allow_entries(&parsed)),
    );
    Ok(Value::Object(o))
}

/// Port of `keyAccessToColumns` (`src/shared/utils/keyAccess.js:47`).
pub fn key_access_to_columns(access: serde_json::Value) -> Result<serde_json::Value, String> {
    // `access || KEY_ACCESS_UNRESTRICTED`
    let value = if js_truthy(&access) {
        access
    } else {
        let mut o = Map::new();
        o.insert("restricted".into(), Value::Bool(false));
        o.insert("allow".into(), Value::Array(vec![]));
        Value::Object(o)
    };
    let restricted = safe_prop(&value, "restricted").is_some_and(js_truthy);
    let allow_json = if restricted {
        let allow = safe_prop(&value, "allow").cloned().unwrap_or(Value::Null);
        js_json_string_array(&normalize_allow_entries(&allow))
    } else {
        "[]".to_string()
    };
    let mut o = Map::new();
    o.insert(
        "accessRestricted".into(),
        Value::from(if restricted { 1 } else { 0 }),
    );
    o.insert("accessAllow".into(), Value::String(allow_json));
    Ok(Value::Object(o))
}

const KEY_ACCESS_MAX_ENTRIES: usize = 200;
const KEY_ACCESS_MAX_ENTRY_LENGTH: usize = 256;

/// Port of `validateKeyAccessInput` (`src/shared/utils/keyAccess.js:60`).
pub fn validate_key_access_input(input: serde_json::Value) -> Result<serde_json::Value, String> {
    let err = |msg: String| {
        let mut o = Map::new();
        o.insert("ok".into(), Value::Bool(false));
        o.insert("error".into(), Value::String(msg));
        Value::Object(o)
    };
    // `!input || typeof input !== "object" || Array.isArray(input)`
    if !js_truthy(&input) || js_typeof(&input) != "object" || is_array(&input) {
        return Ok(err("access must be an object { restricted, allow }".into()));
    }
    let Value::Object(map) = &input else {
        return Ok(err("access must be an object { restricted, allow }".into()));
    };
    let extra: Vec<&str> = ordered_entries(map)
        .into_iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| *k != "restricted" && *k != "allow")
        .collect();
    if !extra.is_empty() {
        return Ok(err(format!(
            "access: unexpected field(s) {}",
            extra.join(", ")
        )));
    }
    let restricted = safe_prop(&input, "restricted");
    if !matches!(restricted, Some(Value::Bool(_))) {
        return Ok(err("access.restricted must be a boolean".into()));
    }
    // `input.allow === undefined ? [] : input.allow`
    let allow = match safe_prop(&input, "allow") {
        None => Value::Array(vec![]),
        Some(v) if is_undef(v) => Value::Array(vec![]),
        Some(v) => v.clone(),
    };
    let allow_items: &[Value] = match &allow {
        Value::Array(a) => a,
        _ => {
            return Ok(err("access.allow must be an array of strings".into()));
        }
    };
    if allow_items.iter().any(|e| js_typeof(e) != "string") {
        return Ok(err("access.allow must be an array of strings".into()));
    }
    if allow_items.len() > KEY_ACCESS_MAX_ENTRIES {
        return Ok(err(format!(
            "access.allow has more than {} entries",
            KEY_ACCESS_MAX_ENTRIES
        )));
    }
    // `e.trim().length > 256` — JS .length counts UTF-16 units.
    if allow_items.iter().any(|e| {
        string_units(e)
            .map(|u| trim_units(&u).len() > KEY_ACCESS_MAX_ENTRY_LENGTH)
            .unwrap_or(false)
    }) {
        return Ok(err(format!(
            "access.allow entries must be at most {} characters",
            KEY_ACCESS_MAX_ENTRY_LENGTH
        )));
    }
    let mut val = Map::new();
    val.insert(
        "restricted".into(),
        restricted.cloned().unwrap_or(Value::Bool(false)),
    );
    val.insert(
        "allow".into(),
        Value::Array(normalize_allow_entries(&allow)),
    );
    let mut o = Map::new();
    o.insert("ok".into(), Value::Bool(true));
    o.insert("value".into(), Value::Object(val));
    Ok(Value::Object(o))
}

// ---- providerCustomModels.js -----------------------------------------------------

/// `model?.kind || model?.type || "llm"` — truthy chain over raw values.
fn model_type(model: &Value) -> Value {
    for key in ["kind", "type"] {
        if let Some(v) = safe_prop(model, key)
            && js_truthy(v)
        {
            return v.clone();
        }
    }
    Value::String("llm".into())
}

/// `model.prop` that throws on null/undefined receivers like JS property
/// access does (used where the source has no `?.`).
fn prop_or_throw(v: &Value, key: &str) -> Result<Value, String> {
    if v.is_null() || is_undef(v) {
        return Err(null_read_err(v, key));
    }
    Ok(safe_prop(v, key).cloned().unwrap_or_else(js_undefined))
}

/// `{ ...model, name }` — object spread preserving key order, JS semantics
/// for every wire type.
fn spread_with_name(model: &Value, name: &Value) -> Value {
    let mut o = Map::new();
    match js_typeof(model) {
        "object" => {
            if let Value::Object(m) = model {
                // Plain objects and marker objects both spread their own
                // enumerable keys — but $-markers represent class instances
                // (Date/Map/…) with no own enumerable props → {}.
                let is_marker = [
                    "$undefined",
                    "$utf16",
                    "$num",
                    "$bigint",
                    "$date",
                    "$bytes",
                    "$buffer",
                    "$map",
                    "$set",
                ]
                .iter()
                .any(|k| marker(model, k).is_some());
                if !is_marker {
                    for (k, v) in m.iter() {
                        o.insert(k.clone(), v.clone());
                    }
                }
            } else if let Value::Array(items) = model {
                for (i, v) in items.iter().enumerate() {
                    o.insert(i.to_string(), v.clone());
                }
            }
            // null → {} (unreachable: callers throw before spread)
        }
        "string" => {
            // {..."ab"} → {"0":"a","1":"b"} — iterates code points.
            if let Some(units) = string_units(model) {
                let s = String::from_utf16_lossy(&units);
                for (i, c) in s.chars().enumerate() {
                    o.insert(i.to_string(), Value::String(c.to_string()));
                }
            }
        }
        _ => {}
    }
    o.insert("name".into(), name.clone());
    Value::Object(o)
}

#[derive(Default)]
struct JsMap {
    entries: Vec<(Value, Value)>,
}

impl JsMap {
    fn set(&mut self, k: Value, v: Value) {
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|(ek, _)| same_value_zero(ek, &k))
        {
            e.1 = v;
        } else {
            self.entries.push((k, v));
        }
    }
    fn get(&self, k: &Value) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(ek, _)| same_value_zero(ek, k))
            .map(|(_, v)| v)
    }
}

/// Port of `applyQoderModelNames` (`src/shared/utils/providerCustomModels.js:5`).
pub fn apply_qoder_model_names(
    models: serde_json::Value,
    custom_models: serde_json::Value,
    provider_alias: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !(is_str(&provider_alias, "qd") || is_str(&provider_alias, "qdcn")) {
        return Ok(models);
    }
    // `customModels.filter(...)` — array required.
    let custom_items: &[Value] = match &custom_models {
        Value::Array(a) => a,
        Value::Null => return Err(null_read_err(&custom_models, "filter")),
        v if is_undef(v) => return Err(null_read_err(v, "filter")),
        _ => return Err(method_err("customModels", "filter")),
    };
    let mut names = JsMap::default();
    for m in custom_items {
        // `model.providerAlias === providerAlias` — throws on null model.
        let pa = prop_or_throw(m, "providerAlias")?;
        if !strict_eq(&pa, &provider_alias) {
            continue;
        }
        if model_type(m) != Value::String("llm".into()) {
            continue;
        }
        let name = safe_prop(m, "name").cloned();
        let id = safe_prop(m, "id").cloned();
        // `model.name && model.name !== model.id`
        let name_ok = name.as_ref().is_some_and(js_truthy);
        let name_neq_id = match (&name, &id) {
            (Some(n), Some(i)) => !strict_eq(n, i),
            (Some(n), None) => js_truthy(n), // n !== undefined always when truthy
            _ => false,
        };
        if !(name_ok && name_neq_id) {
            continue;
        }
        names.set(
            id.unwrap_or_else(js_undefined),
            name.unwrap_or_else(js_undefined),
        );
    }
    // `models.map(...)` — array required.
    let model_items: &[Value] = match &models {
        Value::Array(a) => a,
        Value::Null => return Err(null_read_err(&models, "map")),
        v if is_undef(v) => return Err(null_read_err(v, "map")),
        _ => return Err(method_err("models", "map")),
    };
    let mut out = Vec::with_capacity(model_items.len());
    for m in model_items {
        // `names.has(model.id)` — throws on null/undefined model.
        if m.is_null() || is_undef(m) {
            return Err(null_read_err(m, "id"));
        }
        let id = safe_prop(m, "id").cloned().unwrap_or_else(js_undefined);
        if let Some(name) = names.get(&id) {
            out.push(spread_with_name(m, name));
        } else {
            out.push(m.clone());
        }
    }
    Ok(Value::Array(out))
}

/// Port of `getProviderCustomModelRows` (`src/shared/utils/providerCustomModels.js:13`).
pub fn get_provider_custom_model_rows(
    arg0: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `({...defaults} = {})` — undefined → defaults; null →
    // "Cannot read properties of null (reading 'customModels')".
    if arg0.is_null() {
        return Err("Cannot read properties of null (reading 'customModels')".into());
    }
    let src = if is_undef(&arg0) {
        Value::Object(Map::new())
    } else {
        arg0
    };
    // Destructure with per-key defaults (undefined → default).
    let get = |key: &str, default: Value| -> Value {
        match safe_prop(&src, key) {
            Some(v) if !is_undef(v) => v.clone(),
            _ => default,
        }
    };
    let custom_models = get("customModels", Value::Array(vec![]));
    let model_aliases = get("modelAliases", Value::Object(Map::new()));
    let provider_alias = get("providerAlias", js_undefined());
    let built_in_models = get("builtInModels", Value::Array(vec![]));
    let kind_type = get("type", Value::String("llm".into()));
    let include_legacy = get("includeLegacyAliases", Value::Bool(true));

    // builtInIds = new Set(builtInModels.map(m => m.id))
    let built_in_items: &[Value] = match &built_in_models {
        Value::Array(a) => a,
        Value::Null => return Err(null_read_err(&built_in_models, "map")),
        v if is_undef(v) => return Err(null_read_err(v, "map")),
        _ => return Err(method_err("builtInModels", "map")),
    };
    let mut built_in_ids: Vec<Value> = Vec::new();
    for m in built_in_items {
        if m.is_null() || is_undef(m) {
            return Err(null_read_err(m, "id"));
        }
        built_in_ids.push(safe_prop(m, "id").cloned().unwrap_or_else(js_undefined));
    }
    let built_in_has = |v: &Value| built_in_ids.iter().any(|x| same_value_zero(x, v));

    // `for (const model of customModels)` — iterable domain.
    let custom_items: Vec<Value> = match &custom_models {
        Value::Array(a) => a.clone(),
        Value::String(_) => {
            // for..of string yields code points.
            let units = string_units(&custom_models).unwrap_or_default();
            String::from_utf16_lossy(&units)
                .chars()
                .map(|c| Value::String(c.to_string()))
                .collect()
        }
        Value::Object(_) => {
            if let Some(s) = marker(&custom_models, "$set").and_then(|s| s.as_array()) {
                s.clone()
            } else if let Some(m) = marker(&custom_models, "$map").and_then(|m| m.as_array()) {
                // $map iterates [k,v] entry arrays.
                m.iter()
                    .map(|e| match e {
                        Value::Array(pair) => Value::Array(pair.clone()),
                        other => other.clone(),
                    })
                    .collect()
            } else {
                return Err("customModels is not iterable".into());
            }
        }
        _ => return Err("customModels is not iterable".into()),
    };

    let mut seen_full: Vec<Vec<u16>> = Vec::new();
    let mut rows: Vec<Value> = Vec::new();

    for model in &custom_items {
        // `!model?.id || model.providerAlias !== providerAlias` — optional
        // chaining: null/undefined model → undefined id → skip.
        let id_prop = match model {
            Value::Object(_) => safe_prop(model, "id"),
            _ => None,
        };
        let id_v = id_prop.cloned().unwrap_or_else(js_undefined);
        if !js_truthy(&id_v) {
            continue;
        }
        let pa = match model {
            Value::Object(_) => safe_prop(model, "providerAlias"),
            _ => None,
        };
        let pa_v = pa.cloned().unwrap_or_else(js_undefined);
        if !strict_eq(&pa_v, &provider_alias) {
            continue;
        }
        let row_type = model_type(model);
        // `if (type && rowType !== type) continue;`
        if js_truthy(&kind_type) && !strict_eq(&row_type, &kind_type) {
            continue;
        }
        if built_in_has(&id_v) {
            continue;
        }
        // fullModel = `${providerAlias}/${model.id}` (UTF-16 units).
        let mut full = js_to_string_units(&provider_alias);
        full.push(0x2F);
        full.extend(js_to_string_units(&id_v));
        if seen_full.contains(&full) {
            continue;
        }
        seen_full.push(full.clone());
        // `name: model.name || model.id`
        let name_prop = match model {
            Value::Object(_) => safe_prop(model, "name"),
            _ => None,
        };
        let name_v = match name_prop {
            Some(n) if js_truthy(n) => n.clone(),
            _ => id_v.clone(),
        };
        let mut row = Map::new();
        row.insert("id".into(), id_v);
        row.insert("name".into(), name_v);
        row.insert("fullModel".into(), utf16_string(&full));
        row.insert("source".into(), Value::String("custom".into()));
        row.insert("type".into(), row_type);
        rows.push(Value::Object(row));
    }

    if !js_truthy(&include_legacy) {
        return Ok(Value::Array(rows));
    }

    // `Object.entries(modelAliases || {})`
    let aliases_src = if js_truthy(&model_aliases) {
        model_aliases
    } else {
        Value::Object(Map::new())
    };
    let alias_entries: Vec<(String, Value)> = match &aliases_src {
        Value::Object(o) => ordered_entries(o)
            .into_iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        Value::String(_) => {
            // Object.entries("ab") → [["0","a"],["1","b"]] per code unit.
            string_units(&aliases_src)
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(i, u)| (i.to_string(), utf16_string(&[*u])))
                .collect()
        }
        _ => Vec::new(),
    };

    let mut prefix = js_to_string_units(&provider_alias);
    prefix.push(0x2F);
    for (alias_key, full_model) in alias_entries {
        if js_typeof(&full_model) != "string" {
            continue;
        }
        let fm_units = string_units(&full_model).unwrap_or_default();
        if fm_units.len() < prefix.len() || fm_units[..prefix.len()] != prefix[..] {
            continue;
        }
        let id_units = &fm_units[prefix.len()..];
        if id_units.is_empty() {
            continue;
        }
        let id_str = utf16_string(id_units);
        if built_in_has(&id_str) {
            continue;
        }
        if seen_full.contains(&fm_units) {
            continue;
        }
        seen_full.push(fm_units);
        let mut row = Map::new();
        row.insert("id".into(), id_str);
        row.insert("alias".into(), Value::String(alias_key));
        row.insert("fullModel".into(), full_model);
        row.insert("source".into(), Value::String("legacyAlias".into()));
        // `type: type || "llm"`
        row.insert(
            "type".into(),
            if js_truthy(&kind_type) {
                kind_type.clone()
            } else {
                Value::String("llm".into())
            },
        );
        rows.push(Value::Object(row));
    }

    Ok(Value::Array(rows))
}

// ---- proxyPoolSelection.js ---------------------------------------------------------

/// `pools.filter`/`pools.map` receiver check with V8 error wording.
fn pools_method_array<'a>(pools: &'a Value, method: &str) -> Result<&'a [Value], String> {
    match pools {
        Value::Array(a) => Ok(a),
        Value::Null => Err(null_read_err(pools, method)),
        v if is_undef(v) => Err(null_read_err(v, method)),
        _ => Err(method_err("pools", method)),
    }
}

/// `pool.id` — throws on null/undefined pool elements.
fn pool_id(pool: &Value) -> Result<&Value, String> {
    match pool {
        Value::Object(_) => Ok(safe_prop(pool, "id").unwrap_or(&Value::Null)),
        Value::Null => Err(null_read_err(pool, "id")),
        v if is_undef(v) => Err(null_read_err(v, "id")),
        _ => Ok(&Value::Null),
    }
}

/// `new Set(iterable)` items as owned values. null/undefined → empty set.
fn set_items(iterable: &Value) -> Result<Vec<Value>, String> {
    if iterable.is_null() || is_undef(iterable) {
        return Ok(Vec::new());
    }
    match iterable {
        Value::Array(a) => Ok(a.clone()),
        Value::String(_) => {
            // new Set("ab") iterates code points.
            let units = string_units(iterable).unwrap_or_default();
            Ok(String::from_utf16_lossy(&units)
                .chars()
                .map(|c| Value::String(c.to_string()))
                .collect())
        }
        Value::Object(_) => {
            if let Some(s) = marker(iterable, "$set").and_then(|s| s.as_array()) {
                Ok(s.clone())
            } else if let Some(m) = marker(iterable, "$map").and_then(|m| m.as_array()) {
                // new Set(map) iterates [k,v] entry arrays.
                Ok(m.iter()
                    .map(|e| match e {
                        Value::Array(pair) => Value::Array(pair.clone()),
                        other => other.clone(),
                    })
                    .collect())
            } else {
                Err("object is not iterable (cannot read property Symbol(Symbol.iterator))".into())
            }
        }
        _ => {
            let t = js_typeof(iterable);
            let val = String::from_utf16_lossy(&js_to_string_units(iterable));
            Err(format!(
                "{t} {val} is not iterable (cannot read property Symbol(Symbol.iterator))"
            ))
        }
    }
}

/// Port of `filterProxyPools` (`src/shared/utils/proxyPoolSelection.js:1`).
pub fn filter_proxy_pools(
    pools: serde_json::Value,
    status: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if is_str(&status, "enabled") || is_str(&status, "disabled") {
        let want_active = is_str(&status, "enabled");
        let items = pools_method_array(&pools, "filter")?;
        let mut out = Vec::new();
        for pool in items {
            let active =
                matches!(pool, Value::Object(o) if o.get("isActive") == Some(&Value::Bool(true)));
            if active == want_active {
                out.push(pool.clone());
            }
        }
        return Ok(Value::Array(out));
    }
    Ok(pools)
}

/// `getVisibleProxyPoolSelection` core over borrowed pool items: pool ids
/// (in pools order) whose id is in the selected set.
fn visible_ids<'a>(pool_items: &'a [Value], selected: &[Value]) -> Result<Vec<&'a Value>, String> {
    let mut out = Vec::new();
    for pool in pool_items {
        let id = pool_id(pool)?;
        if selected.iter().any(|s| same_value_zero(s, id)) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Port of `getVisibleProxyPoolSelection` (`src/shared/utils/proxyPoolSelection.js:8`).
pub fn get_visible_proxy_pool_selection(
    pools: serde_json::Value,
    selected_ids: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `const selected = new Set(selectedIds)` runs BEFORE pools.filter.
    let sel_items = set_items(&selected_ids)?;
    // Dedupe preserving insertion order (Set semantics).
    let mut selected: Vec<Value> = Vec::new();
    for item in sel_items {
        if !selected.iter().any(|s| same_value_zero(s, &item)) {
            selected.push(item);
        }
    }
    let items = pools_method_array(&pools, "filter")?;
    let ids = visible_ids(items, &selected)?;
    Ok(Value::Array(ids.into_iter().cloned().collect()))
}

/// Port of `updateProxyPoolSelection` (`src/shared/utils/proxyPoolSelection.js:13`).
pub fn update_proxy_pool_selection(
    pools: serde_json::Value,
    selected_ids: serde_json::Value,
    arg2: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // Param destructure `{ id, anchorId, checked, shiftKey }` — no default:
    // null/undefined throw before the body runs.
    if arg2.is_null() {
        return Err("Cannot destructure property 'id' of 'object null' as it is null.".into());
    }
    if is_undef(&arg2) {
        return Err("Cannot destructure property 'id' of 'undefined' as it is undefined.".into());
    }
    let id = safe_prop(&arg2, "id").cloned().unwrap_or_else(js_undefined);
    let anchor_id = safe_prop(&arg2, "anchorId")
        .cloned()
        .unwrap_or_else(js_undefined);
    let checked = safe_prop(&arg2, "checked")
        .cloned()
        .unwrap_or_else(js_undefined);
    let shift_key = safe_prop(&arg2, "shiftKey")
        .cloned()
        .unwrap_or_else(js_undefined);

    // `const ids = pools.map(pool => pool.id)` — runs before getVisible.
    let pool_items = pools_method_array(&pools, "map")?;
    let mut ids: Vec<&Value> = Vec::with_capacity(pool_items.len());
    for pool in pool_items {
        ids.push(pool_id(pool)?);
    }

    // `const selected = new Set(getVisibleProxyPoolSelection(pools, selectedIds))`
    // — inner new Set(selectedIds) error precedes inner pools.filter (pools is
    // already a validated array here, so only the Set construction can throw).
    let sel_items = set_items(&selected_ids)?;
    let mut selected_pool_ids: Vec<Value> = Vec::new();
    for item in sel_items {
        if !selected_pool_ids.iter().any(|s| same_value_zero(s, &item)) {
            selected_pool_ids.push(item);
        }
    }
    // Working set of &Value borrowing `pools` — preserves JS reference
    // identity for object-valued ids within this arg.
    let mut selected: Vec<&Value> = Vec::new();
    for pool in pool_items {
        let pid = pool_id(pool)?;
        if selected_pool_ids.iter().any(|s| same_value_zero(s, pid))
            && !selected.iter().any(|x| same_value_zero(x, pid))
        {
            selected.push(pid);
        }
    }

    // `const index = ids.indexOf(id)` — strict ===.
    let Some(index) = ids.iter().position(|x| strict_eq(x, &id)) else {
        return Ok(Value::Array(
            selected.iter().map(|v| (*v).clone()).collect(),
        ));
    };
    // `const anchor = shiftKey ? ids.indexOf(anchorId) : -1`
    let anchor: i64 = if js_truthy(&shift_key) {
        ids.iter()
            .position(|x| strict_eq(x, &anchor_id))
            .map(|i| i as i64)
            .unwrap_or(-1)
    } else {
        -1
    };
    let range: Vec<usize> = if anchor == -1 {
        vec![index]
    } else {
        let lo = anchor.min(index as i64) as usize;
        let hi = anchor.max(index as i64) as usize;
        (lo..=hi).collect()
    };
    for t in range {
        let target = ids[t];
        if js_truthy(&checked) {
            if !selected.iter().any(|x| same_value_zero(x, target)) {
                selected.push(target);
            }
        } else {
            selected.retain(|x| !same_value_zero(x, target));
        }
    }
    // `return ids.filter(target => selected.has(target))`
    let out: Vec<Value> = ids
        .iter()
        .filter(|t| selected.iter().any(|s| same_value_zero(s, t)))
        .map(|v| (*v).clone())
        .collect();
    Ok(Value::Array(out))
}

// ---- selectableModels.js ---------------------------------------------------------

/// Port of `collectModelValues` (`src/shared/utils/selectableModels.js:369`).
pub fn collect_model_values(groups: serde_json::Value) -> Result<serde_json::Value, String> {
    // `Object.values(groups || {})`
    let src = if js_truthy(&groups) {
        groups
    } else {
        Value::Object(Map::new())
    };
    let group_values: Vec<&Value> = match &src {
        Value::Object(o) => ordered_entries(o).into_iter().map(|(_, v)| v).collect(),
        Value::Array(a) => a.iter().collect(),
        // Strings yield char values with no .models → contribute nothing;
        // other primitives yield no values.
        _ => Vec::new(),
    };
    let mut values: Vec<Value> = Vec::new();
    // `seen` — SameValueZero; cloned values mean objects never match by
    // identity, which matches JS for tree-shaped args (distinct JSON nodes
    // are distinct objects).
    let mut seen: Vec<Value> = Vec::new();
    for group in group_values {
        // `group?.models` — only plain objects carry the prop.
        let models_prop = match group {
            Value::Object(o) => o.get("models"),
            _ => None,
        };
        let items: &[Value] = match models_prop {
            Some(Value::Array(a)) => a.as_slice(),
            _ => &[],
        };
        for model in items {
            // `typeof model === "string" ? model : model?.value`
            let value = if js_typeof(model) == "string" {
                model.clone()
            } else {
                match model {
                    Value::Object(o) => o.get("value").cloned().unwrap_or(Value::Null),
                    _ => Value::Null, // primitives/null → undefined → falsy
                }
            };
            if !js_truthy(&value) {
                continue;
            }
            if seen.iter().any(|s| same_value_zero(s, &value)) {
                continue;
            }
            seen.push(value.clone());
            values.push(value);
        }
    }
    Ok(Value::Array(values))
}
