#![forbid(unsafe_code)]

use serde_json::{Map, Value};

use js_values::js;
use js_values::utf16;

// ─── JS value model (same conventions as sibling crates) ─────────────────────

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

fn unwrap_object(v: &Value) -> &Value {
    match marker(v, "$object") {
        Some(inner) if inner.is_object() && !inner.is_array() => inner,
        _ => v,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    js::as_number(v)
}

fn byte_list(v: &Value) -> Option<Vec<u8>> {
    // Byte inputs arrive as `{"$bytes"|"$buffer": [...]}` markers; callers also
    // pass the bare array (kind() detection, slices). Unwrap the marker first.
    let inner = marker(v, "$bytes")
        .or_else(|| marker(v, "$buffer"))
        .unwrap_or(v);
    inner
        .as_array()?
        .iter()
        .map(|n| n.as_u64().and_then(|u| u8::try_from(u).ok()))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Undef,
    Null,
    Bool,
    Num,
    Big,
    Str,
    Bytes,
    Date,
    Map,
    Set,
    Arr,
    Obj,
}

fn kind(v: &Value) -> Kind {
    let v = unwrap_object(v);
    match v {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Bool,
        Value::Number(_) => Kind::Num,
        Value::String(_) => Kind::Str,
        Value::Array(_) => Kind::Arr,
        Value::Object(_) => {
            if js::is_undefined(v) {
                Kind::Undef
            } else if as_f64(v).is_some() {
                Kind::Num
            } else if js::string_units(v).is_some() {
                Kind::Str
            } else if marker(v, "$bigint")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                Kind::Big
            } else if marker(v, "$date").and_then(Value::as_str).is_some() {
                Kind::Date
            } else if marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(byte_list)
                .is_some()
            {
                Kind::Bytes
            } else if marker(v, "$map")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().all(|p| p.as_array().is_some_and(|x| x.len() == 2)))
            {
                Kind::Map
            } else if marker(v, "$set").and_then(Value::as_array).is_some() {
                Kind::Set
            } else {
                Kind::Obj
            }
        }
    }
}

fn undef() -> Value {
    js::undefined()
}

/// JS falsy test.
fn falsy(v: &Value) -> bool {
    let v = unwrap_object(v);
    match kind(v) {
        Kind::Undef | Kind::Null => true,
        Kind::Bool => matches!(v, Value::Bool(false)),
        Kind::Num => as_f64(v).is_none_or(|n| n == 0.0 || n.is_nan()),
        Kind::Big => marker(v, "$bigint")
            .and_then(Value::as_str)
            .is_some_and(|s| s.bytes().all(|b| b == b'0' || b == b'-')),
        Kind::Str => js::string_units(v).is_some_and(|u| u.is_empty()),
        _ => false,
    }
}

// ─── UTF-16 string helpers ───────────────────────────────────────────────────

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn is_js_whitespace(u: u16) -> bool {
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

/// JS `String.prototype.trim` on code units.
fn trim_units(units: &[u16]) -> Vec<u16> {
    let start = units
        .iter()
        .position(|&u| !is_js_whitespace(u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|&u| !is_js_whitespace(u))
        .map_or(start, |i| i + 1);
    units[start..end].to_vec()
}

fn units_eq(a: &[u16], b: &str) -> bool {
    a == b.encode_utf16().collect::<Vec<u16>>().as_slice()
}

// ─── JS ToString / ToNumber (unit-preserving) ────────────────────────────────

fn str_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let (neg, rest0) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let rest = rest0.trim_start();
    let sign = if neg { -1.0 } else { 1.0 };
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    if (rest.starts_with("0x") || rest.starts_with("0X")) && !neg && !t.starts_with('+') {
        let h = &rest[2..];
        if !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u128::from_str_radix(h, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::INFINITY)
                * sign;
        }
        return f64::NAN;
    }
    sign * rest.parse::<f64>().unwrap_or(f64::NAN)
}

fn units_to_string_lossy(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// JS `Array.prototype.join(",")`/`join(sep)` → UTF-16 units. null/undefined
/// elements become empty; other elements ToString recursively.
fn array_join_units(items: &[Value], sep: u16) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::new();
    for (i, x) in items.iter().enumerate() {
        if i > 0 {
            out.push(sep);
        }
        let xu = unwrap_object(x);
        match kind(xu) {
            Kind::Undef | Kind::Null => {}
            _ => out.extend(to_units(x)?),
        }
    }
    Ok(out)
}

/// JS `ToString(v)` → UTF-16 code units (lone surrogates preserved).
fn to_units(v: &Value) -> Result<Vec<u16>, String> {
    let v = unwrap_object(v);
    Ok(match kind(v) {
        Kind::Undef => u16s("undefined"),
        Kind::Null => u16s("null"),
        Kind::Bool => {
            if matches!(v, Value::Bool(true)) {
                u16s("true")
            } else {
                u16s("false")
            }
        }
        Kind::Num => {
            let n = as_f64(v).unwrap_or(f64::NAN);
            u16s(&js::number_to_string(n))
        }
        Kind::Big => marker(v, "$bigint")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .encode_utf16()
            .collect(),
        Kind::Str => js::string_units(v).unwrap_or_default(),
        Kind::Bytes => {
            let parts: Vec<String> = byte_list(v)
                .unwrap_or_default()
                .iter()
                .map(|b| b.to_string())
                .collect();
            u16s(&parts.join(","))
        }
        Kind::Date => u16s("Invalid Date"), // approximation; unreachable in cases
        Kind::Map => u16s("[object Map]"),
        Kind::Set => u16s("[object Set]"),
        Kind::Arr => array_join_units(v.as_array().cloned().unwrap_or_default().as_slice(), 0x2C)?,
        Kind::Obj => u16s("[object Object]"),
    })
}

/// JS `Number(v)`/`ToNumber` → f64.
fn to_number(v: &Value) -> Result<f64, String> {
    let v = unwrap_object(v);
    Ok(match kind(v) {
        Kind::Undef => f64::NAN,
        Kind::Null => 0.0,
        Kind::Bool => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        Kind::Num => as_f64(v).unwrap_or(f64::NAN),
        Kind::Big => return Err("TypeError: Cannot convert a BigInt value to a number".into()),
        Kind::Str => {
            let units = js::string_units(v).unwrap_or_default();
            str_to_number(&units_to_string_lossy(&units))
        }
        Kind::Date => f64::NAN, // approximation
        Kind::Bytes | Kind::Map | Kind::Set | Kind::Arr | Kind::Obj => {
            str_to_number(&units_to_string_lossy(&to_units(v)?))
        }
    })
}

// ─── Property access ─────────────────────────────────────────────────────────

/// `obj[key]` for string keys; throws the JS TypeError on null/undefined.
fn get_named(v: &Value, key: &str) -> Result<Value, String> {
    let v = unwrap_object(v);
    match kind(v) {
        Kind::Undef => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        Kind::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        )),
        Kind::Str => {
            if key == "length" {
                let n = js::string_units(v).map_or(0, |u| u.len());
                return Ok(Value::from(n as u64));
            }
            Ok(undef())
        }
        Kind::Bytes => {
            if key == "length" {
                return Ok(Value::from(byte_list(v).map_or(0, |b| b.len()) as u64));
            }
            Ok(undef())
        }
        Kind::Arr => {
            if key == "length" {
                return Ok(Value::from(v.as_array().map_or(0, |a| a.len()) as u64));
            }
            Ok(undef())
        }
        Kind::Obj => Ok(v
            .as_object()
            .and_then(|o| o.get(key))
            .cloned()
            .unwrap_or_else(undef)),
        _ => Ok(undef()),
    }
}

// ─── JSON.stringify (units-preserving subset) ────────────────────────────────

/// Escape one UTF-16 unit inside a JSON string literal body.
fn push_json_escaped(out: &mut Vec<u16>, u: u16) {
    match u {
        0x22 => out.extend(u16s("\\\"")),
        0x5C => out.extend(u16s("\\\\")),
        0x08 => out.extend(u16s("\\b")),
        0x09 => out.extend(u16s("\\t")),
        0x0A => out.extend(u16s("\\n")),
        0x0C => out.extend(u16s("\\f")),
        0x0D => out.extend(u16s("\\r")),
        0x00..=0x1F => {
            out.extend(u16s("\\u00"));
            out.push(u16::from(b"0123456789abcdef"[(u >> 4) as usize & 0xF]));
            out.push(u16::from(b"0123456789abcdef"[(u & 0xF) as usize]));
        }
        // JSON.stringify escapes lone surrogates (well-formed output).
        0xD800..=0xDFFF => {
            out.extend(u16s("\\u"));
            for shift in [12, 8, 4, 0] {
                out.push(u16::from(
                    b"0123456789abcdef"[((u >> shift) & 0xF) as usize],
                ));
            }
        }
        _ => out.push(u),
    }
}

fn json_string_units(units: &[u16]) -> Vec<u16> {
    let mut out = vec![0x22u16]; // '"'
    for &u in units {
        push_json_escaped(&mut out, u);
    }
    out.push(0x22);
    out
}

/// `JSON.stringify(v)` → UTF-16 units, or `None` for `undefined` results
/// (which object members skip and array members turn into `null`).
fn js_stringify(v: &Value) -> Result<Option<Vec<u16>>, String> {
    let v = unwrap_object(v);
    Ok(match kind(v) {
        Kind::Undef => None,
        Kind::Null => Some(u16s("null")),
        Kind::Bool => {
            if matches!(v, Value::Bool(true)) {
                Some(u16s("true"))
            } else {
                Some(u16s("false"))
            }
        }
        Kind::Num => {
            let n = as_f64(v).unwrap_or(f64::NAN);
            if n.is_finite() {
                Some(u16s(&js::number_to_string(n)))
            } else {
                Some(u16s("null"))
            }
        }
        Kind::Big => return Err("TypeError: Do not know how to serialize a BigInt".into()),
        Kind::Str => Some(json_string_units(&js::string_units(v).unwrap_or_default())),
        Kind::Bytes => {
            // Uint8Array/Buffer serialize as {"0":b0,"1":b1,...}
            let mut out = u16s("{");
            for (i, b) in byte_list(v).unwrap_or_default().iter().enumerate() {
                if i > 0 {
                    out.push(0x2C);
                }
                out.extend(json_string_units(&u16s(&i.to_string())));
                out.push(0x3A);
                out.extend(u16s(&b.to_string()));
            }
            out.push(0x7D);
            Some(out)
        }
        Kind::Date => {
            // Date.prototype.toJSON → ISO string (approximation of the format).
            Some(json_string_units(&u16s("Invalid Date")))
        }
        Kind::Map | Kind::Set => Some(u16s("{}")),
        Kind::Arr => {
            let mut out = vec![0x5Bu16]; // '['
            for (i, item) in v.as_array().cloned().unwrap_or_default().iter().enumerate() {
                if i > 0 {
                    out.push(0x2C);
                }
                match js_stringify(item)? {
                    Some(units) => out.extend(units),
                    None => out.extend(u16s("null")),
                }
            }
            out.push(0x5D);
            Some(out)
        }
        Kind::Obj => {
            let mut out = vec![0x7Bu16]; // '{'
            let mut first = true;
            if let Value::Object(o) = v {
                for (k, val) in o {
                    if let Some(units) = js_stringify(val)? {
                        if !first {
                            out.push(0x2C);
                        }
                        first = false;
                        out.extend(json_string_units(&u16s(k)));
                        out.push(0x3A);
                        out.extend(units);
                    }
                }
            }
            out.push(0x7D);
            Some(out)
        }
    })
}

// ─── Exports ─────────────────────────────────────────────────────────────────

/// Port of `sessionKey` (`open-sse/executors/perplexity-web.js:40`).
pub fn session_key(history: serde_json::Value) -> Result<serde_json::Value, String> {
    let history = unwrap_object(&history);
    let items = match kind(history) {
        Kind::Arr => history.as_array().cloned().unwrap_or_default(),
        Kind::Null => {
            return Err("TypeError: Cannot read properties of null (reading 'map')".into());
        }
        Kind::Undef => {
            return Err("TypeError: Cannot read properties of undefined (reading 'map')".into());
        }
        _ => return Err("TypeError: history.map is not a function".into()),
    };

    // parts = history.map(h => `${h.role}:${h.content}`).join("\n")
    let mut units: Vec<u16> = Vec::new();
    for (i, h) in items.iter().enumerate() {
        if i > 0 {
            units.push(0x0A);
        }
        let role = get_named(h, "role")?;
        let content = get_named(h, "content")?;
        units.extend(to_units(&role)?);
        units.push(0x3A); // ':'
        units.extend(to_units(&content)?);
    }

    // FNV-1a 32-bit over UTF-16 code units. NOTE: `(hash * 0x01000193) >>> 0`
    // is a *float* multiply — the product exceeds 2^53 and rounds before the
    // ToUint32, so it is NOT `Math.imul`/wrapping_mul.
    let mut hash: i32 = 0x811c9dc5_u32 as i32;
    for &u in &units {
        hash ^= i32::from(u);
        let product = f64::from(hash) * 16_777_619.0;
        hash = (product as i64).rem_euclid(1_i64 << 32) as u32 as i32;
    }
    Ok(Value::String(format!("{:08x}", hash as u32)))
}

/// Port of `parseOpenAIMessages` (`open-sse/executors/perplexity-web.js:138`).
pub fn parse_open_ai_messages(messages: serde_json::Value) -> Result<serde_json::Value, String> {
    // `for (const msg of messages)` — arrays iterate elements; strings yield
    // code points (all skipped: no role/content); Map yields [k,v] pairs
    // (arrays → skipped); Set yields its elements; anything else throws
    // "messages is not iterable".
    let items: Vec<Value> = match kind(&messages) {
        Kind::Arr => messages.as_array().cloned().unwrap_or_default(),
        Kind::Str => Vec::new(), // chars have no .role/.content → all skipped
        Kind::Map => marker(&messages, "$map")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|pair| pair.as_array().cloned().unwrap_or_default())
            .map(Value::Array)
            .collect(),
        Kind::Set => marker(&messages, "$set")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => return Err("TypeError: messages is not iterable".into()),
    };

    let mut system_units: Vec<u16> = Vec::new();
    let mut history: Vec<Value> = Vec::new();

    for msg in &items {
        // `msg.role` — null/undefined msg throws; primitives yield undefined.
        let role_raw = get_named(msg, "role")?;
        let role_units = if falsy(&role_raw) {
            u16s("user")
        } else {
            to_units(&role_raw)?
        };
        let role_units = if units_eq(&role_units, "developer") {
            u16s("system")
        } else {
            role_units
        };

        // content
        let content_raw = get_named(msg, "content")?;
        let content_units: Vec<u16> = match kind(&content_raw) {
            Kind::Str => js::string_units(&content_raw).unwrap_or_default(),
            Kind::Arr => {
                let mut parts: Vec<Vec<u16>> = Vec::new();
                for c in content_raw.as_array().cloned().unwrap_or_default() {
                    // `c.type === "text"` — null c throws on `.type`.
                    let ctype = get_named(&c, "type")?;
                    let is_text = kind(&ctype) == Kind::Str
                        && js::string_units(&ctype).is_some_and(|u| units_eq(&u, "text"));
                    if is_text {
                        let text = get_named(&c, "text")?;
                        let s = if falsy(&text) {
                            Vec::new()
                        } else {
                            to_units(&text)?
                        };
                        parts.push(s);
                    }
                }
                let mut joined: Vec<u16> = Vec::new();
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        joined.push(0x20);
                    }
                    joined.extend(p.iter().copied());
                }
                joined
            }
            _ => Vec::new(),
        };

        if trim_units(&content_units).is_empty() {
            continue;
        }
        if units_eq(&role_units, "system") {
            system_units.extend(&content_units);
            system_units.push(0x0A);
        } else if units_eq(&role_units, "user") || units_eq(&role_units, "assistant") {
            let mut entry = Map::new();
            entry.insert("role".to_string(), js::utf16_string(&role_units));
            entry.insert("content".to_string(), js::utf16_string(&content_units));
            history.push(Value::Object(entry));
        }
    }

    // currentMsg = last user message popped off history.
    let mut current_msg: Value = js::utf16_string(&[]);
    if let Some(last) = history.last()
        && last
            .get("role")
            .and_then(js::string_units)
            .is_some_and(|u| units_eq(&u, "user"))
    {
        current_msg = last.get("content").cloned().unwrap_or_else(undef);
        history.pop();
    }

    let mut out = Map::new();
    out.insert("systemMsg".to_string(), js::utf16_string(&system_units));
    out.insert("history".to_string(), Value::Array(history));
    out.insert("currentMsg".to_string(), current_msg);
    Ok(Value::Object(out))
}

/// Port of `formatToolsHint` (`open-sse/executors/perplexity-web.js:184`).
pub fn format_tools_hint(tools: serde_json::Value) -> Result<serde_json::Value, String> {
    let tools = unwrap_object(&tools);
    let items = match kind(tools) {
        Kind::Arr => tools.as_array().cloned().unwrap_or_default(),
        _ => return Ok(Value::String(String::new())),
    };
    if items.is_empty() {
        return Ok(Value::String(String::new()));
    }

    let mut out: Vec<u16> = u16s("Available tools (reference only, cannot invoke):\n");
    for (i, t) in items.iter().enumerate() {
        if i > 0 {
            out.push(0x0A);
        }
        // `const fn = t?.function || t || {}`
        let tf = if matches!(kind(t), Kind::Undef | Kind::Null) {
            undef()
        } else {
            get_named(t, "function")?
        };
        let fnv = if !falsy(&tf) {
            tf
        } else if !falsy(t) {
            t.clone()
        } else {
            Value::Object(Map::new())
        };

        // `fn.name || "unnamed"`
        let name_raw = get_named(&fnv, "name")?;
        let name_units = if falsy(&name_raw) {
            u16s("unnamed")
        } else {
            to_units(&name_raw)?
        };

        // `(fn.description || "").split("\n")[0].slice(0, 200)`
        let desc_raw = get_named(&fnv, "description")?;
        let desc_units: Vec<u16> = if falsy(&desc_raw) {
            Vec::new()
        } else {
            let dkind = kind(&desc_raw);
            if dkind != Kind::Str {
                return Err("TypeError: (fn.description || \"\").split is not a function".into());
            }
            let units = js::string_units(&desc_raw).unwrap_or_default();
            // split("\n")[0]
            let first: Vec<u16> = units.split(|&u| u == 0x0A).next().unwrap_or(&[]).to_vec();
            utf16::slice_units(&first, 0, 200).to_vec()
        };

        out.extend(u16s("- "));
        out.extend(&name_units);
        out.extend(u16s(": "));
        out.extend(&desc_units);
    }
    Ok(js::utf16_string(&out))
}

/// Port of `buildQuery` (`open-sse/executors/perplexity-web.js:195`).
pub fn build_query(
    parsed: serde_json::Value,
    follow_up_uuid: serde_json::Value,
    tools: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `if (followUpUuid) return parsed.currentMsg;`
    if !falsy(&follow_up_uuid) {
        return get_named(&parsed, "currentMsg");
    }

    // `parsed.systemMsg.trim()` — undefined/null throw 'trim'/'systemMsg'
    // TypeErrors; non-strings throw "parsed.systemMsg.trim is not a function".
    let sys_raw = get_named(&parsed, "systemMsg")?;
    let sys_kind = kind(&sys_raw);
    let sys_units: Vec<u16> = match sys_kind {
        Kind::Str => js::string_units(&sys_raw).unwrap_or_default(),
        Kind::Undef => {
            return Err("TypeError: Cannot read properties of undefined (reading 'trim')".into());
        }
        Kind::Null => {
            return Err("TypeError: Cannot read properties of null (reading 'trim')".into());
        }
        _ => return Err("TypeError: parsed.systemMsg.trim is not a function".into()),
    };

    let mut instr: Vec<Value> = Vec::new();
    let trimmed = trim_units(&sys_units);
    if !trimmed.is_empty() {
        instr.push(js::utf16_string(&trimmed));
    }
    let tools_hint = format_tools_hint(tools)?;
    if kind(&tools_hint) == Kind::Str
        && !js::string_units(&tools_hint).is_some_and(|u| u.is_empty())
    {
        instr.push(tools_hint);
    }
    instr.push(Value::String(
        "You have built-in web search. Answer questions directly using search results.".into(),
    ));

    // obj.instructions = instr
    let mut obj = Map::new();
    obj.insert("instructions".to_string(), Value::Array(instr));

    // `parsed.history.length > 0` / `=== 0` — `>` coerces, `===` is strict.
    let hist_raw = get_named(&parsed, "history")?;
    let hist_len_raw = get_named(&hist_raw, "length")?;
    let hist_len = to_number(&hist_len_raw).unwrap_or(f64::NAN);
    let hist_nonempty = hist_len > 0.0;
    let hist_is_zero =
        kind(&hist_len_raw) == Kind::Num && as_f64(&hist_len_raw).is_some_and(|n| n == 0.0);
    if hist_nonempty {
        obj.insert("history".to_string(), hist_raw.clone());
    }

    let cur_raw = get_named(&parsed, "currentMsg")?;
    if !falsy(&cur_raw) {
        obj.insert("query".to_string(), cur_raw);
    } else if hist_is_zero {
        obj.insert("query".to_string(), Value::String(String::new()));
    }

    let json_units = js_stringify(&Value::Object(obj))?
        .ok_or_else(|| "TypeError: JSON.stringify returned undefined".to_string())?;
    // `json.length > 96000 ? json.slice(-96000) : json` — UTF-16 units.
    let out_units = if json_units.len() > 96000 {
        json_units[json_units.len() - 96000..].to_vec()
    } else {
        json_units
    };
    Ok(js::utf16_string(&out_units))
}

/// `PPLX_API_VERSION` (`perplexity-web.js:8`).
pub const PPLX_API_VERSION: &str = "2.18";

/// Port of `buildPplxRequestBody` (`open-sse/executors/perplexity-web.js:140`).
/// Timezone: JS reads `Intl.DateTimeFormat().resolvedOptions().timeZone`;
/// Rust has no tz database dep here, so `TZ` env wins, else `"UTC"`
/// (the JS fallback when `Intl` is unavailable).
pub fn build_pplx_request_body(
    query: serde_json::Value,
    mode: serde_json::Value,
    model_pref: serde_json::Value,
    follow_up_uuid: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let tz = std::env::var("TZ")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "UTC".to_string());
    Ok(serde_json::json!({
        "query_str": query,
        "params": {
            "query_str": query,
            "search_focus": "internet",
            "mode": mode,
            "model_preference": model_pref,
            "sources": ["web"],
            "attachments": [],
            "frontend_uuid": crate::entropy::random_uuid(),
            "frontend_context_uuid": crate::entropy::random_uuid(),
            "version": PPLX_API_VERSION,
            "language": "en-US",
            "timezone": tz,
            "search_recency_filter": null,
            "is_incognito": true,
            "use_schematized_api": true,
            "last_backend_uuid": follow_up_uuid,
        },
    }))
}
