//! Token-usage accounting: buffer merge, per-format filtering, normalization/canonicalization, validity, chunk extraction, merge, estimation/formatting. `logUsage` (console/env) stays JS-side.

use serde_json::{Map, Value, json};

// FORMATS.* values used by this module (open-sse/translator/formats.js).
const F_CLAUDE: &str = "claude";
const F_GEMINI: &str = "gemini";
const F_GEMINI_CLI: &str = "gemini-cli";
const F_ANTIGRAVITY: &str = "antigravity";
const F_OPENAI_RESPONSE: &str = "openai-response";
const F_OPENAI_RESPONSES: &str = "openai-responses";
const F_OPENAI: &str = "openai";

const BUFFER_TOKENS: f64 = 2000.0;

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

/// `v !== undefined` — missing props and `$undefined` both read as undefined.
fn ne_undefined(opt: Option<&Value>) -> bool {
    opt.is_some_and(|v| !is_undef(v))
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `String(v)` / template `${v}` preserving UTF-16 units (lone surrogates).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; only ever feeds
                // concat paths here, where the exact text is unrecoverable.
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if let Some(buf) = marker(v, "$buffer") {
                // Buffer#toString() is UTF-8 decode (with U+FFFD on invalid
                // sequences), unlike Uint8Array's join(",").
                let bytes = buf
                    .as_array()
                    .map(|a| {
                        a.iter()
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
                            })
                            .collect::<Vec<u8>>()
                    })
                    .unwrap_or_default();
                Some(String::from_utf8_lossy(&bytes).encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() {
                let bytes = marker(v, "$bytes")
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
                                out.push_str(
                                    &js_to_string_units(x)
                                        .map(|u| String::from_utf16_lossy(&u))
                                        .unwrap_or_default(),
                                );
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

/// `$date` marker → epoch milliseconds. The codec stores `toISOString()`
/// text (`YYYY-MM-DDTHH:MM:SS.sssZ`) or `'Invalid'`.
fn date_ms(v: &Value) -> Option<f64> {
    let s = marker(v, "$date")?.as_str()?;
    if s == "Invalid" || s.is_empty() {
        return Some(f64::NAN);
    }
    // Fixed-width ISO: 2025-01-02T03:04:05.000Z
    let b = s.as_bytes();
    if b.len() != 24
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
        || b[23] != b'Z'
    {
        return Some(f64::NAN);
    }
    let num = |i: usize, n: usize| s.get(i..i + n)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let ms = num(20, 3)?;
    // days-from-civil (Howard Hinnant)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86_400 + h * 3_600 + mi * 60 + sec) * 1_000 + ms) as f64)
}

fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if marker(v, "$date").is_some() {
                // ToNumber(date) → valueOf → epoch ms (Invalid Date → NaN).
                date_ms(v).unwrap_or(f64::NAN)
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else {
                js_str_to_number(
                    &js_to_string_units(v)
                        .map(|u| String::from_utf16_lossy(&u))
                        .unwrap_or_default(),
                )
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
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// JS `ToNumber(string)`: whole trimmed string must be a valid literal.
fn js_str_to_number(s: &str) -> f64 {
    const JS_WS: &[u16] = &[
        0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
        0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
        0xfeff,
    ];
    let units: Vec<u16> = s.encode_utf16().collect();
    let is_ws = |u: u16| JS_WS.contains(&u);
    let start = units.iter().position(|u| !is_ws(*u)).unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    let t = String::from_utf16_lossy(&units[start..end.max(start)]);
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(h) = t.strip_prefix(prefix) {
            if !h.is_empty() && h.chars().all(|c| c.is_digit(radix)) {
                return u128::from_str_radix(h, radix)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN);
            }
            return f64::NAN;
        }
    }
    if is_js_decimal_literal(&t) {
        t.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// JS decimal literal grammar for ToNumber: optional sign, digits with
/// optional fraction and exponent — the entire string must match.
fn is_js_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

/// JS `ToPropertyKey` for `formatFields[targetFormat]`: primitives
/// stringify, arrays comma-join, other objects become `"[object X]"`.
fn js_prop_key(v: &Value) -> String {
    match js_typeof(v) {
        "string" => js_values::js::string_units(v)
            .map(|u| String::from_utf16_lossy(&u))
            .unwrap_or_default(),
        "number" => js_values::js::as_number(v)
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        "boolean" => match v {
            Value::Bool(b) => b.to_string(),
            _ => String::new(),
        },
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        "object" => {
            if v.is_null() {
                "null".into()
            } else if let Value::Array(a) = v {
                a.iter().map(js_prop_key).collect::<Vec<_>>().join(",")
            } else if marker(v, "$map").is_some() {
                "[object Map]".into()
            } else if marker(v, "$set").is_some() {
                "[object Set]".into()
            } else if marker(v, "$bytes").is_some() {
                // Uint8Array#toString comma-joins byte values.
                let bytes = marker(v, "$bytes")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                bytes
                    .iter()
                    .filter_map(|x| x.as_u64())
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            } else if marker(v, "$buffer").is_some() {
                // Buffer#toString is UTF-8 decode (with U+FFFD on invalid
                // sequences), not the Uint8Array join.
                let bytes = marker(v, "$buffer")
                    .and_then(|b| b.as_array())
                    .map(|a| {
                        a.iter()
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
                            })
                            .collect::<Vec<u8>>()
                    })
                    .unwrap_or_default();
                String::from_utf8_lossy(&bytes).into_owned()
            } else if marker(v, "$date").is_some() {
                "Invalid Date".into()
            } else {
                "[object Object]".into()
            }
        }
        _ => "undefined".into(),
    }
}

/// `v === "literal"` — only real strings compare equal.
fn js_str_eq(v: Option<&Value>, s: &str) -> bool {
    let Some(v) = v else { return false };
    js_typeof(v) == "string"
        && js_values::js::string_units(v) == Some(s.encode_utf16().collect::<Vec<u16>>())
}

/// `a || b` — returns `a` when truthy, else `b` (no coercion).
fn js_or<'a>(v: &'a Value, fallback: &'a Value) -> &'a Value {
    if js_truthy(v) { v } else { fallback }
}

/// JS `Math.max` — NaN poisons, -0/+0 rules preserved.
fn js_math_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a > b {
        a
    } else if b > a {
        b
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() && b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else {
        a
    }
}

/// JS `a + b`: ToPrimitive both sides (objects → string here), string
/// concat wins — including `string + bigint` — bigint+bigint adds, and a
/// bigint mixed with a non-string throws.
fn js_add(a: &Value, b: &Value) -> Result<Value, String> {
    // ToPrimitive: every object type stringifies via toString here.
    let prim = |v: &Value| -> Value {
        if js_typeof(v) == "object" && !v.is_null() {
            js_values::js::utf16_string(&js_to_string_units(v).unwrap_or_default())
        } else {
            v.clone()
        }
    };
    let pa = prim(a);
    let pb = prim(b);
    if js_typeof(&pa) == "string" || js_typeof(&pb) == "string" {
        // String concat: ToString each primitive (numbers → digits, etc.).
        let mut units = js_to_string_units(&pa).unwrap_or_default();
        units.extend(js_to_string_units(&pb).unwrap_or_default());
        return Ok(js_values::js::utf16_string(&units));
    }
    let a_big = js_typeof(&pa) == "bigint";
    let b_big = js_typeof(&pb) == "bigint";
    if a_big || b_big {
        if a_big && b_big {
            let parse = |v: &Value| {
                marker(v, "$bigint")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<i128>().ok())
            };
            return match (parse(&pa), parse(&pb)) {
                (Some(x), Some(y)) => Ok(json!({ "$bigint": (x + y).to_string() })),
                _ => Ok(json!({ "$bigint": "0" })),
            };
        }
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(js_values::js::number(js_to_number(&pa) + js_to_number(&pb)))
}

// ---- JS own-property ordering --------------------------------------------------

/// Canonical array-index key: "0" or [1-9]digits, value < 2^32-1.
fn is_array_index_key(k: &str) -> bool {
    let b = k.as_bytes();
    if b.is_empty() || b.len() > 10 {
        return false;
    }
    if b[0] == b'0' {
        return b.len() == 1;
    }
    if !b[0].is_ascii_digit() {
        return false;
    }
    k.parse::<u64>().map(|n| n < 4_294_967_295).unwrap_or(false)
}

/// Order pairs the way JS own-property order works: integer-index keys
/// ascending first, then string keys in insertion order.
fn order_pairs(pairs: Vec<(String, Value)>) -> Vec<(String, Value)> {
    let mut idx: Vec<(u64, (String, Value))> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in pairs {
        if is_array_index_key(&k) {
            idx.push((k.parse::<u64>().unwrap_or(0), (k, v)));
        } else {
            rest.push((k, v));
        }
    }
    idx.sort_by_key(|(n, _)| *n);
    idx.into_iter().map(|(_, p)| p).chain(rest).collect()
}

/// `Object.entries` / spread sources in JS own-key order.
fn js_own_entries(v: &Value) -> Vec<(String, Value)> {
    match js_typeof(v) {
        "object" => match v {
            Value::Null => Vec::new(),
            Value::Array(a) => a
                .iter()
                .enumerate()
                .map(|(i, x)| (i.to_string(), x.clone()))
                .collect(),
            Value::Object(o) => {
                if marker(v, "$map").is_some()
                    || marker(v, "$set").is_some()
                    || marker(v, "$date").is_some()
                {
                    Vec::new()
                } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                    // Typed arrays expose index own-properties.
                    let bytes = marker(v, "$bytes").or_else(|| marker(v, "$buffer"));
                    bytes
                        .and_then(|b| b.as_array())
                        .map(|a| {
                            a.iter()
                                .enumerate()
                                .map(|(i, x)| {
                                    let n = js_values::js::as_number(x)
                                        .map(|n| {
                                            if !n.is_finite() {
                                                0u8
                                            } else {
                                                n.trunc().rem_euclid(256.0) as u8
                                            }
                                        })
                                        .unwrap_or(0);
                                    (i.to_string(), Value::from(n as u64))
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    order_pairs(o.iter().map(|(k, x)| (k.clone(), x.clone())).collect())
                }
            }
            _ => Vec::new(),
        },
        "string" => js_values::js::string_units(v)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, u)| {
                (
                    i.to_string(),
                    js_values::js::utf16_string(std::slice::from_ref(u)),
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Ordered object builder matching JS own-property semantics.
struct JsObject(Vec<(String, Value)>);

impl JsObject {
    fn new() -> Self {
        Self(Vec::new())
    }
    fn from_entries(entries: Vec<(String, Value)>) -> Self {
        let mut o = Self::new();
        for (k, v) in entries {
            o.set(k, v);
        }
        o
    }
    fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn set(&mut self, key: String, v: Value) {
        if let Some(p) = self.0.iter_mut().find(|(k, _)| *k == key) {
            p.1 = v;
        } else {
            self.0.push((key, v));
        }
    }
    fn into_value(self) -> Value {
        let mut m = Map::new();
        for (k, v) in order_pairs(self.0) {
            m.insert(k, v);
        }
        Value::Object(m)
    }
}

// ---- JSON.stringify length (estimateInputTokens) --------------------------------

/// Length in UTF-16 code units of `JSON.stringify(v)`; Err where JS throws
/// (BigInt anywhere, circular — impossible over the wire).
fn js_json_len(v: &Value) -> Result<usize, String> {
    match js_typeof(v) {
        "undefined" => Ok(4), // serialized as null in arrays / skipped in objects
        "object" => {
            if v.is_null() {
                return Ok(4);
            }
            if let Some(n) = js_values::js::as_number(v) {
                return Ok(if n.is_finite() {
                    js_values::js::number_to_string(n).len()
                } else {
                    4 // NaN/Infinity serialize as null
                });
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(json_string_len_units(&units));
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if marker(v, "$map").is_some()
                || marker(v, "$set").is_some()
                || marker(v, "$date").is_some()
            {
                // {} for Map/Set; Date → toJSON → ISO string or null.
                if marker(v, "$date").is_some() {
                    let raw = marker(v, "$date").and_then(|d| d.as_str()).unwrap_or("");
                    // toJSON → toISOString (fixed 24-char ASCII) or null.
                    // The codec only emits 'Invalid' or toISOString text.
                    return Ok(if raw == "Invalid" || raw.is_empty() {
                        4
                    } else {
                        2 + 24
                    });
                }
                return Ok(2);
            }
            if marker(v, "$buffer").is_some() {
                // Buffer#toJSON → {"type":"Buffer","data":[...]}
                let bytes = marker(v, "$buffer")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                // {"type":"Buffer","data":[b,...]} — fixed key text + array.
                let mut len = 2 + (6 + 1 + 8) + 1 + (6 + 1); // {} "type":"Buffer" , "data":
                len += 2; // [ ]
                for (i, x) in bytes.iter().enumerate() {
                    if i > 0 {
                        len += 1;
                    }
                    let n = js_values::js::as_number(x).unwrap_or(f64::NAN);
                    let byte = if !n.is_finite() {
                        0u8
                    } else {
                        n.trunc().rem_euclid(256.0) as u8
                    };
                    len += byte.to_string().len();
                }
                return Ok(len);
            }
            if marker(v, "$bytes").is_some() {
                // Uint8Array (no toJSON) → {"0":b0,"1":b1,...}
                let a = marker(v, "$bytes")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut len = 2; // {}
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        len += 1; // comma
                    }
                    len += i.to_string().len() + 3; // "i":
                    let n = js_values::js::as_number(x).unwrap_or(f64::NAN);
                    let byte = if !n.is_finite() {
                        0u8
                    } else {
                        n.trunc().rem_euclid(256.0) as u8
                    };
                    len += byte.to_string().len();
                }
                return Ok(len);
            }
            match v {
                Value::Array(items) => {
                    let mut len = 2; // [ ]
                    for (i, x) in items.iter().enumerate() {
                        if i > 0 {
                            len += 1;
                        }
                        // undefined/functions serialize as null in arrays
                        len += if is_undef(x) { 4 } else { js_json_len(x)? };
                    }
                    Ok(len)
                }
                Value::Object(o) => {
                    let mut len = 2; // { }
                    let mut first = true;
                    for (k, x) in o.iter() {
                        if is_undef(x) {
                            continue; // undefined-valued props are dropped
                        }
                        if !first {
                            len += 1;
                        }
                        first = false;
                        len += json_string_len_str(k) + 1 + js_json_len(x)?; // "k":v
                    }
                    Ok(len)
                }
                _ => Ok(4),
            }
        }
        "string" => Ok(json_string_len_units(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "number" => Ok(match js_values::js::as_number(v) {
            Some(n) if n.is_finite() => js_values::js::number_to_string(n).len(),
            _ => 4, // NaN/Infinity serialize as null
        }),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) { 4 } else { 5 }),
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        _ => Ok(4),
    }
}

/// `JSON.stringify` quoted-string length in UTF-16 units (2 quotes + body).
/// Lone surrogates escape to `\uXXXX` (6 units, ES2019 well-formed
/// stringify); valid surrogate pairs emit raw (1 unit each).
fn json_string_len_units(units: &[u16]) -> usize {
    let mut len = 2;
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        len += match u {
            0x22 | 0x5C | 0x08 | 0x09 | 0x0A | 0x0C | 0x0D => 2,
            0xD800..=0xDBFF
                if units
                    .get(i + 1)
                    .is_some_and(|n| (0xDC00..=0xDFFF).contains(n)) =>
            {
                i += 1; // consume the low surrogate too — pair emits 2 raw units
                2
            }
            0xD800..=0xDFFF => 6,
            u if u < 0x20 => 6,
            _ => 1,
        };
        i += 1;
    }
    len
}

fn json_string_len_str(s: &str) -> usize {
    json_string_len_units(&s.encode_utf16().collect::<Vec<u16>>())
}

// ---- exports ---------------------------------------------------------------------

/// Shared tail of `addBufferToUsage` once `usage` is an object.
fn add_buffer_fields(obj: &mut JsObject) -> Result<(), String> {
    // `result.input_tokens !== undefined` → `+= BUFFER_TOKENS`
    for key in ["input_tokens", "prompt_tokens"] {
        if ne_undefined(obj.get(key)) {
            let v = obj.get(key).cloned().unwrap_or(Value::Null);
            obj.set(key.to_string(), js_add(&v, &json!(BUFFER_TOKENS))?);
        }
    }
    if ne_undefined(obj.get("total_tokens")) {
        let v = obj.get("total_tokens").cloned().unwrap_or(Value::Null);
        obj.set("total_tokens".into(), js_add(&v, &json!(BUFFER_TOKENS))?);
    } else if ne_undefined(obj.get("prompt_tokens")) && ne_undefined(obj.get("completion_tokens")) {
        let p = obj.get("prompt_tokens").cloned().unwrap_or(Value::Null);
        let c = obj.get("completion_tokens").cloned().unwrap_or(Value::Null);
        obj.set("total_tokens".into(), js_add(&p, &c)?);
    }
    Ok(())
}

/// Port of `addBufferToUsage` (`open-sse/utils/usageTracking.js:33`).
pub fn add_buffer_to_usage(usage: Value) -> Result<Value, String> {
    if !js_truthy(&usage) || js_typeof(&usage) != "object" {
        return Ok(usage);
    }
    let mut obj = JsObject::from_entries(js_own_entries(&usage));
    add_buffer_fields(&mut obj)?;
    Ok(obj.into_value())
}

const CLAUDE_FIELDS: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "estimated",
];
const GEMINI_FIELDS: &[&str] = &[
    "promptTokenCount",
    "candidatesTokenCount",
    "totalTokenCount",
    "cachedContentTokenCount",
    "thoughtsTokenCount",
    "estimated",
];
const RESPONSES_FIELDS: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "input_tokens_details",
    "output_tokens_details",
    "estimated",
];
const DEFAULT_FIELDS: &[&str] = &[
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "cached_tokens",
    "reasoning_tokens",
    "prompt_tokens_details",
    "completion_tokens_details",
    "estimated",
];

/// Object.prototype members reachable through `formatFields[key]` — all
/// truthy non-arrays, so `for...of` throws `TypeError: fields is not iterable`.
const PROTO_MEMBERS: &[&str] = &[
    "__proto__",
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// Port of `filterUsageForFormat` (`open-sse/utils/usageTracking.js:59`).
pub fn filter_usage_for_format(usage: Value, target_format: Value) -> Result<Value, String> {
    if !js_truthy(&usage) || js_typeof(&usage) != "object" {
        return Ok(usage);
    }
    // `let fields = formatFields[targetFormat]` — own keys only plus the
    // Object.prototype members that throw downstream.
    let key = js_prop_key(&target_format);
    let own_fields = match key.as_str() {
        "claude" => Some(CLAUDE_FIELDS),
        F_GEMINI => Some(GEMINI_FIELDS),
        F_OPENAI_RESPONSES => Some(RESPONSES_FIELDS),
        "default" => Some(DEFAULT_FIELDS),
        _ => None,
    };
    let fields: &[&str] = if js_str_eq(Some(&target_format), F_GEMINI_CLI)
        || js_str_eq(Some(&target_format), F_ANTIGRAVITY)
    {
        GEMINI_FIELDS
    } else if js_str_eq(Some(&target_format), F_OPENAI_RESPONSE) {
        RESPONSES_FIELDS
    } else if PROTO_MEMBERS.contains(&key.as_str()) {
        return Err("TypeError: fields is not iterable".into());
    } else {
        own_fields.unwrap_or(DEFAULT_FIELDS)
    };
    // pickFields: `usage[field] !== undefined` in list order.
    let mut out = JsObject::new();
    for f in fields {
        if let Some(v) = safe_prop(&usage, f)
            && !is_undef(v)
        {
            out.set((*f).to_string(), v.clone());
        }
    }
    Ok(out.into_value())
}

/// `Number(value)` finite check used by normalizeUsage's assignNumber.
fn assign_number(out: &mut JsObject, key: &str, value: Option<&Value>) {
    let Some(v) = value else { return };
    if is_nullish(v) {
        return;
    }
    let n = js_to_number(v);
    if n.is_finite() {
        out.set(key.to_string(), js_values::js::number(n));
    }
}

/// Port of `normalizeUsage` (`open-sse/utils/usageTracking.js:117`).
pub fn normalize_usage(usage: Value) -> Result<Value, String> {
    if !js_truthy(&usage) || js_typeof(&usage) != "object" || usage.is_array() {
        return Ok(Value::Null);
    }
    let mut out = JsObject::new();
    for key in [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "cached_tokens",
        "reasoning_tokens",
    ] {
        assign_number(&mut out, key, safe_prop(&usage, key));
    }
    for key in ["prompt_tokens_details", "completion_tokens_details"] {
        if let Some(d) = safe_prop(&usage, key)
            && js_truthy(d)
            && js_typeof(d) == "object"
        {
            out.set(key.to_string(), d.clone());
        }
    }
    if out.0.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(out.into_value())
    }
}

/// `num(v)` from canonicalizeUsage: finite Number(v) else 0.
fn canon_num(opt: Option<&Value>) -> f64 {
    opt.map(js_to_number)
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

/// `a ?? b` on optional props (nullish → fallback).
fn nullish_or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(v) if !is_nullish(v) => Some(v),
        _ => b,
    }
}

/// Port of `canonicalizeUsage` (`open-sse/utils/usageTracking.js:164`).
pub fn canonicalize_usage(usage: Value) -> Result<Option<Value>, String> {
    if !js_truthy(&usage) || js_typeof(&usage) != "object" || usage.is_array() {
        return Ok(None);
    }
    let completion = canon_num(nullish_or(
        safe_prop(&usage, "completion_tokens"),
        safe_prop(&usage, "output_tokens"),
    ));
    let reasoning = canon_num(safe_prop(&usage, "reasoning_tokens"));
    let details = safe_prop(&usage, "prompt_tokens_details");
    let cache_creation = canon_num(nullish_or(
        safe_prop(&usage, "cache_creation_input_tokens"),
        details.and_then(|d| safe_prop(d, "cache_creation_tokens")),
    ));
    let prompt_raw = nullish_or(
        safe_prop(&usage, "prompt_tokens"),
        safe_prop(&usage, "input_tokens"),
    );

    let mut prompt = canon_num(prompt_raw);
    let cached = if !ne_undefined(safe_prop(&usage, "cached_tokens"))
        && (ne_undefined(safe_prop(&usage, "cache_read_input_tokens"))
            || ne_undefined(safe_prop(&usage, "cache_creation_input_tokens")))
    {
        // Claude path: prompt excludes cache — fold it in.
        let c = canon_num(safe_prop(&usage, "cache_read_input_tokens"));
        prompt = prompt + c + cache_creation;
        c
    } else {
        // OpenAI/Gemini path (or already-canonical input).
        canon_num(nullish_or(
            safe_prop(&usage, "cached_tokens"),
            details.and_then(|d| safe_prop(d, "cached_tokens")),
        ))
    };

    let mut out = JsObject::new();
    out.set("prompt_tokens".into(), js_values::js::number(prompt));
    out.set(
        "completion_tokens".into(),
        js_values::js::number(completion),
    );
    out.set(
        "total_tokens".into(),
        js_values::js::number(prompt + completion),
    );
    out.set("cached_tokens".into(), js_values::js::number(cached));
    out.set(
        "cache_creation_input_tokens".into(),
        js_values::js::number(cache_creation),
    );
    if reasoning > 0.0 {
        out.set("reasoning_tokens".into(), js_values::js::number(reasoning));
    }
    Ok(Some(out.into_value()))
}

/// Port of `hasValidUsage` (`open-sse/utils/usageTracking.js:217`).
pub fn has_valid_usage(usage: Value) -> Result<Value, String> {
    if !js_truthy(&usage) || js_typeof(&usage) != "object" {
        return Ok(Value::Bool(false));
    }
    for field in [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "input_tokens",
        "output_tokens",
        "promptTokenCount",
        "candidatesTokenCount",
    ] {
        if let Some(v) = safe_prop(&usage, field)
            && js_typeof(v) == "number"
            && js_values::js::as_number(v).is_some_and(|n| n > 0.0)
        {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

/// Build the literal `{k: v_or_omitted}` for extractUsage branches: `None`
/// values are omitted (equivalent — normalizeUsage skips undefined anyway).
fn lit(pairs: &[(&str, Option<&Value>)]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        if let Some(v) = v {
            m.insert((*k).to_string(), (*v).clone());
        }
    }
    Value::Object(m)
}

/// `chunk.message?.usage` / `chunk.usage` style nested reads.
fn nested<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for key in path {
        cur = safe_prop(cur, key)?;
    }
    Some(cur)
}

/// Port of `extractUsage` (`open-sse/utils/usageTracking.js:239`).
pub fn extract_usage(chunk: Value) -> Result<Value, String> {
    if !js_truthy(&chunk) || js_typeof(&chunk) != "object" {
        return Ok(Value::Null);
    }
    let ty = safe_prop(&chunk, "type");
    let undef = js_values::js::undefined();

    // Claude message_start: message.usage object
    if js_str_eq(ty, "message_start")
        && let Some(u) = nested(&chunk, &["message", "usage"])
        && js_truthy(u)
        && js_typeof(u) == "object"
    {
        let z = json!(0);
        let body = lit(&[
            (
                "prompt_tokens",
                Some(js_or(safe_prop(u, "input_tokens").unwrap_or(&z), &z)),
            ),
            (
                "completion_tokens",
                Some(js_or(safe_prop(u, "output_tokens").unwrap_or(&z), &z)),
            ),
            (
                "cache_read_input_tokens",
                safe_prop(u, "cache_read_input_tokens"),
            ),
            (
                "cache_creation_input_tokens",
                safe_prop(u, "cache_creation_input_tokens"),
            ),
        ]);
        return normalize_usage(body);
    }

    // Claude message_delta: usage object
    if js_str_eq(ty, "message_delta")
        && let Some(u) = nested(&chunk, &["usage"])
        && js_truthy(u)
        && js_typeof(u) == "object"
    {
        let z = json!(0);
        let body = lit(&[
            (
                "prompt_tokens",
                Some(js_or(safe_prop(u, "input_tokens").unwrap_or(&z), &z)),
            ),
            (
                "completion_tokens",
                Some(js_or(safe_prop(u, "output_tokens").unwrap_or(&z), &z)),
            ),
            (
                "cache_read_input_tokens",
                safe_prop(u, "cache_read_input_tokens"),
            ),
            (
                "cache_creation_input_tokens",
                safe_prop(u, "cache_creation_input_tokens"),
            ),
        ]);
        return normalize_usage(body);
    }

    // OpenAI Responses API: response.completed / response.done
    if (js_str_eq(ty, "response.completed") || js_str_eq(ty, "response.done"))
        && let Some(u) = nested(&chunk, &["response", "usage"])
        && js_truthy(u)
        && js_typeof(u) == "object"
    {
        let z = json!(0);
        let it = nested(u, &["input_tokens_details", "cached_tokens"]);
        let details = if js_truthy(it.unwrap_or(&undef)) {
            let mut m = Map::new();
            m.insert("cached_tokens".into(), it.unwrap().clone());
            Some(Value::Object(m))
        } else {
            None
        };
        let body = lit(&[
            (
                "prompt_tokens",
                Some(js_or(
                    js_or(
                        safe_prop(u, "input_tokens").unwrap_or(&z),
                        safe_prop(u, "prompt_tokens").unwrap_or(&z),
                    ),
                    &z,
                )),
            ),
            (
                "completion_tokens",
                Some(js_or(
                    js_or(
                        safe_prop(u, "output_tokens").unwrap_or(&z),
                        safe_prop(u, "completion_tokens").unwrap_or(&z),
                    ),
                    &z,
                )),
            ),
            ("cached_tokens", it),
            (
                "reasoning_tokens",
                nested(u, &["output_tokens_details", "reasoning_tokens"]),
            ),
            ("prompt_tokens_details", details.as_ref()),
        ]);
        return normalize_usage(body);
    }

    // OpenAI chat format
    if let Some(u) = nested(&chunk, &["usage"])
        && js_truthy(u)
        && js_typeof(u) == "object"
        && ne_undefined(safe_prop(u, "prompt_tokens"))
    {
        let z = json!(0);
        // `cached_tokens: a?.cached_tokens || b` — no trailing `|| 0`,
        // so the last operand passes through raw (even when falsy).
        let cached_raw = {
            let a = nested(u, &["prompt_tokens_details", "cached_tokens"]);
            let b = safe_prop(u, "prompt_cache_hit_tokens");
            if js_truthy(a.unwrap_or(&undef)) { a } else { b }
        };
        let body = lit(&[
            ("prompt_tokens", safe_prop(u, "prompt_tokens")),
            (
                "completion_tokens",
                Some(js_or(safe_prop(u, "completion_tokens").unwrap_or(&z), &z)),
            ),
            ("cached_tokens", cached_raw),
            (
                "reasoning_tokens",
                nested(u, &["completion_tokens_details", "reasoning_tokens"]),
            ),
            (
                "prompt_tokens_details",
                safe_prop(u, "prompt_tokens_details"),
            ),
            (
                "completion_tokens_details",
                safe_prop(u, "completion_tokens_details"),
            ),
        ]);
        return normalize_usage(body);
    }

    // Gemini / Antigravity: usageMetadata (top-level or under response:)
    let meta_fallback;
    let usage_meta = {
        let top = safe_prop(&chunk, "usageMetadata");
        if js_truthy(top.unwrap_or(&undef)) {
            top
        } else {
            meta_fallback = nested(&chunk, &["response", "usageMetadata"]);
            meta_fallback
        }
    };
    if let Some(um) = usage_meta
        && js_truthy(um)
        && js_typeof(um) == "object"
    {
        let z = json!(0);
        let body = lit(&[
            (
                "prompt_tokens",
                Some(js_or(safe_prop(um, "promptTokenCount").unwrap_or(&z), &z)),
            ),
            (
                "completion_tokens",
                Some(js_or(
                    safe_prop(um, "candidatesTokenCount").unwrap_or(&z),
                    &z,
                )),
            ),
            ("total_tokens", safe_prop(um, "totalTokenCount")),
            ("cached_tokens", safe_prop(um, "cachedContentTokenCount")),
            ("reasoning_tokens", safe_prop(um, "thoughtsTokenCount")),
        ]);
        return normalize_usage(body);
    }

    // Ollama NDJSON
    if matches!(safe_prop(&chunk, "done"), Some(Value::Bool(true)))
        && js_typeof(safe_prop(&chunk, "prompt_eval_count").unwrap_or(&Value::Null)) == "number"
    {
        let z = json!(0);
        let pec = js_or(safe_prop(&chunk, "prompt_eval_count").unwrap_or(&z), &z);
        let ec = js_or(safe_prop(&chunk, "eval_count").unwrap_or(&z), &z);
        let total = js_add(pec, ec)?;
        let body = lit(&[
            ("prompt_tokens", Some(pec)),
            ("completion_tokens", Some(ec)),
            ("total_tokens", Some(&total)),
            (
                "cached_tokens",
                Some(js_or(
                    safe_prop(&chunk, "prompt_eval_cached_count").unwrap_or(&z),
                    &z,
                )),
            ),
        ]);
        return normalize_usage(body);
    }

    Ok(Value::Null)
}

/// Port of `mergeUsage` (`open-sse/utils/usageTracking.js:323`).
pub fn merge_usage(prev: Value, next: Value) -> Result<Value, String> {
    if !js_truthy(&prev) {
        return Ok(if js_truthy(&next) { next } else { Value::Null });
    }
    if !js_truthy(&next) {
        return Ok(prev);
    }
    let mut merged = JsObject::from_entries(js_own_entries(&prev));
    for (k, v) in js_own_entries(&next) {
        if js_typeof(&v) == "number"
            && let Some(n) = js_values::js::as_number(&v)
            && n.is_finite()
        {
            let cur = merged.get(&k);
            let left = match cur {
                Some(c) if js_typeof(c) == "number" => {
                    js_values::js::as_number(c).unwrap_or(f64::NAN)
                }
                _ => 0.0,
            };
            merged.set(k, js_values::js::number(js_math_max(left, n)));
            continue;
        }
        if js_truthy(&v) && js_typeof(&v) == "object" {
            merged.set(k, v);
        }
    }
    Ok(merged.into_value())
}

fn estimate_input_tokens_inner(body: &Value) -> Result<f64, String> {
    if !js_truthy(body) || js_typeof(body) != "object" {
        return Ok(0.0);
    }
    match js_json_len(body) {
        Ok(n) => Ok((n as f64 / 4.0).ceil()),
        Err(_) => Ok(0.0), // JSON.stringify threw (BigInt) → catch → 0
    }
}

fn estimate_output_tokens_inner(content_length: &Value) -> Result<f64, String> {
    // `if (!contentLength || contentLength <= 0) return 0`
    if !js_truthy(content_length) {
        return Ok(0.0);
    }
    // `contentLength <= 0` is a relational compare: bigint compares fine
    // against 0, and NaN makes the check false.
    if js_to_number(content_length) <= 0.0 {
        return Ok(0.0);
    }
    // `contentLength / 4` — the division throws on bigint (relational did not).
    if js_typeof(content_length) == "bigint" {
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(js_math_max(
        1.0,
        (js_to_number(content_length) / 4.0).floor(),
    ))
}

/// Port of `estimateInputTokens` (`open-sse/utils/usageTracking.js:343`).
pub fn estimate_input_tokens(body: Value) -> Result<Value, String> {
    Ok(js_values::js::number(estimate_input_tokens_inner(&body)?))
}

/// Port of `estimateOutputTokens` (`open-sse/utils/usageTracking.js:362`).
pub fn estimate_output_tokens(content_length: Value) -> Result<Value, String> {
    Ok(js_values::js::number(estimate_output_tokens_inner(
        &content_length,
    )?))
}

/// Port of `formatUsage` (`open-sse/utils/usageTracking.js:373`).
pub fn format_usage(
    input_tokens: Value,
    output_tokens: Value,
    target_format: Value,
) -> Result<Value, String> {
    // `targetFormat === FORMATS.CLAUDE` is a strict string comparison; every
    // other value takes the OpenAI branch. `inputTokens + outputTokens` is a
    // real JS `+` (string concat / BigInt mix throw) evaluated before the
    // buffer pass inside `addBufferToUsage`.
    let mut obj = JsObject::new();
    if js_str_eq(Some(&target_format), F_CLAUDE) {
        obj.set("input_tokens".into(), input_tokens);
        obj.set("output_tokens".into(), output_tokens);
    } else {
        obj.set("prompt_tokens".into(), input_tokens.clone());
        obj.set("completion_tokens".into(), output_tokens.clone());
        let total = js_add(&input_tokens, &output_tokens)?;
        obj.set("total_tokens".into(), total);
    }
    obj.set("estimated".into(), Value::Bool(true));
    add_buffer_fields(&mut obj)?;
    Ok(obj.into_value())
}

/// Port of `estimateUsage` (`open-sse/utils/usageTracking.js:398`).
pub fn estimate_usage(
    body: Value,
    content_length: Value,
    target_format: Option<String>,
) -> Result<Value, String> {
    let in_tok = estimate_input_tokens_inner(&body)?;
    let out_tok = estimate_output_tokens_inner(&content_length)?;
    let tf = target_format.unwrap_or_else(|| F_OPENAI.to_string());
    format_usage(
        js_values::js::number(in_tok),
        js_values::js::number(out_tok),
        Value::String(tf),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_basic() {
        let v = normalize_usage(json!({
            "prompt_tokens": "100", "completion_tokens": 5, "total_tokens": null,
            "cached_tokens": "7", "junk": 1
        }))
        .unwrap();
        assert_eq!(
            v,
            json!({"prompt_tokens": 100, "completion_tokens": 5, "cached_tokens": 7})
        );
    }

    #[test]
    fn canonicalize_claude_fold() {
        let v = canonicalize_usage(json!({
            "input_tokens": 100, "output_tokens": 10,
            "cache_read_input_tokens": 20, "cache_creation_input_tokens": 5
        }))
        .unwrap()
        .unwrap();
        assert_eq!(
            v,
            json!({
                "prompt_tokens": 125, "completion_tokens": 10,
                "total_tokens": 135, "cached_tokens": 20,
                "cache_creation_input_tokens": 5
            })
        );
    }

    #[test]
    fn merge_max() {
        let v = merge_usage(
            json!({"prompt_tokens": 5, "nested": {"a": 1}}),
            json!({"prompt_tokens": 9, "nested": {"b": 2}, "extra": "s"}),
        )
        .unwrap();
        assert_eq!(v, json!({"prompt_tokens": 9, "nested": {"b": 2}}));
    }
}
