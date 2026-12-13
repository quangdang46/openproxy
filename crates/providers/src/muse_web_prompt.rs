#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::sync::LazyLock;

// ---- JS value helpers (shared semantics with provider-capabilities) ----------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if let Some(x) = o.get("$num") {
                return !matches!(x.as_str(), Some("NaN") | Some("-0"));
            }
            if let Some(x) = o.get("$bigint") {
                return x
                    .as_str()
                    .map(|s| !s.trim_start_matches('-').trim_start_matches('0').is_empty())
                    .unwrap_or(true);
            }
            if let Some(u) = js_values::js::string_units(v) {
                return !u.is_empty();
            }
            true
        }
    }
}

/// Named property read on a plain data object; `$undefined` counts as absent.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !js_values::js::is_undefined(x)),
        _ => None,
    }
}

fn units_of(v: &Value) -> Option<Vec<u16>> {
    js_values::js::string_units(v)
}

fn units_to_string(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
}

/// OrdinaryToPrimitive with string hint.
fn to_primitive_string(v: &Value) -> Result<String, String> {
    if let Some(o) = v.as_object() {
        for key in ["toString", "valueOf"] {
            match o.get(key) {
                Some(_) => continue,
                None if key == "toString" => return Ok("[object Object]".into()),
                None => {}
            }
        }
    }
    Err("TypeError: Cannot convert object to primitive value".into())
}

/// `String(v)` / ToString with full object semantics.
fn units_of_str(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `sep`-joined UTF-16 units (Array.prototype.join / manual joins).
fn join_units(parts: &[Vec<u16>], sep: u16) -> Vec<u16> {
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(sep);
        }
        out.extend_from_slice(p);
    }
    out
}

/// `String(v)` / ToString returning UTF-16 code units - preserves lone
/// revives them).
fn js_to_string_units(v: &Value) -> Result<Vec<u16>, String> {
    if is_undef(v) {
        return Ok(units_of_str("undefined"));
    }
    match v {
        Value::Null => Ok(units_of_str("null")),
        Value::Bool(b) => Ok(units_of_str(if *b { "true" } else { "false" })),
        Value::Number(n) => Ok(units_of_str(&js_values::js::number_to_string(
            n.as_f64().unwrap_or(f64::NAN),
        ))),
        Value::String(s) => Ok(s.encode_utf16().collect()),
        Value::Array(a) => {
            let mut parts = Vec::with_capacity(a.len());
            for x in a {
                if x.is_null() || is_undef(x) {
                    parts.push(Vec::new());
                } else {
                    parts.push(js_to_string_units(x)?);
                }
            }
            Ok(join_units(&parts, b',' as u16))
        }
        Value::Object(o) => {
            if let Some(u) = units_of(v) {
                return Ok(u);
            }
            if let Some(x) = o.get("$num") {
                return Ok(units_of_str(match x.as_str() {
                    Some("NaN") => "NaN",
                    Some("Infinity") => "Infinity",
                    Some("-Infinity") => "-Infinity",
                    _ => "0",
                }));
            }
            if let Some(x) = o.get("$bigint") {
                return Ok(units_of_str(x.as_str().unwrap_or("")));
            }
            if let Some(d) = o.get("$date") {
                let s = d.as_str().unwrap_or("");
                return Ok(units_of_str(if s == "Invalid" {
                    "Invalid Date"
                } else {
                    s
                }));
            }
            if let Some(bytes) = o.get("$buffer").and_then(|b| b.as_array()) {
                let bs: Vec<u8> = bytes
                    .iter()
                    .filter_map(|b| {
                        let n = js_to_number(b).ok()?;
                        Some(if n.is_finite() {
                            n.trunc().rem_euclid(256.0) as u8
                        } else {
                            0
                        })
                    })
                    .collect();
                return Ok(String::from_utf8_lossy(&bs).encode_utf16().collect());
            }
            if let Some(bytes) = o.get("$bytes").and_then(|b| b.as_array()) {
                let joined = bytes
                    .iter()
                    .map(|b| match js_to_number(b) {
                        Ok(n) if n.is_finite() => (n.trunc().rem_euclid(256.0) as i64).to_string(),
                        _ => "NaN".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                return Ok(units_of_str(&joined));
            }
            if o.contains_key("$map") {
                return Ok(units_of_str("[object Map]"));
            }
            if o.contains_key("$set") {
                return Ok(units_of_str("[object Set]"));
            }
            if let Some(r) = o.get("$regexp") {
                let src = r.get("source").and_then(|s| s.as_str()).unwrap_or("");
                let fl = r.get("flags").and_then(|s| s.as_str()).unwrap_or("");
                return Ok(units_of_str(&format!("/{src}/{fl}")));
            }
            Ok(units_of_str(&to_primitive_string(v)?))
        }
    }
}

/// `String(v)` / ToString - lossy UTF-16 decode for callers that need a Rust
/// String (numeric coercion, property keys). Output paths use
/// `js_to_string_units` to preserve lone surrogates.
fn js_to_string(v: &Value) -> Result<String, String> {
    Ok(units_to_string(&js_to_string_units(v)?))
}

/// ToNumber with JS semantics.
fn js_to_number(v: &Value) -> Result<f64, String> {
    if is_undef(v) {
        return Ok(f64::NAN);
    }
    match v {
        Value::Null => Ok(0.0),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => Ok(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => Ok(js_string_to_number(s)),
        Value::Array(a) => {
            if a.is_empty() {
                return Ok(0.0);
            }
            let mut parts = Vec::with_capacity(a.len());
            for x in a {
                if x.is_null() || is_undef(x) {
                    parts.push(String::new());
                } else {
                    parts.push(js_to_string(x)?);
                }
            }
            Ok(js_string_to_number(&parts.join(",")))
        }
        Value::Object(o) => {
            if let Some(u) = units_of(v) {
                return Ok(js_string_to_number(&units_to_string(&u)));
            }
            if let Some(x) = o.get("$num") {
                return Ok(match x.as_str() {
                    Some("NaN") => f64::NAN,
                    Some("Infinity") => f64::INFINITY,
                    Some("-Infinity") => f64::NEG_INFINITY,
                    Some("-0") => -0.0,
                    _ => f64::NAN,
                });
            }
            if o.contains_key("$bigint") {
                return Err("TypeError: Cannot convert a BigInt value to a number".into());
            }
            if o.contains_key("$date") {
                let s = o.get("$date").and_then(|d| d.as_str()).unwrap_or("");
                return Ok(iso_to_ms(s));
            }
            let s = js_to_string(v)?;
            Ok(js_string_to_number(&s))
        }
    }
}

/// `$date` marker payload → epoch ms.
fn iso_to_ms(s: &str) -> f64 {
    if s == "Invalid" || s.len() < 20 {
        return f64::NAN;
    }
    let b = s.as_bytes();
    let num = |i: usize, n: usize| -> Option<i64> {
        let t = std::str::from_utf8(&b[i..i + n]).ok()?;
        t.parse::<i64>().ok()
    };
    let (Some(y), Some(mo), Some(d)) = (num(0, 4), num(5, 2), num(8, 2)) else {
        return f64::NAN;
    };
    let (Some(h), Some(mi), Some(sec)) = (num(11, 2), num(14, 2), num(17, 2)) else {
        return f64::NAN;
    };
    let mut ms_frac = 0i64;
    if b.get(19) == Some(&b'.') {
        let mut digits = String::new();
        for &byte in b.iter().take(s.len().min(23)).skip(20) {
            if byte.is_ascii_digit() {
                digits.push(byte as char);
            } else {
                break;
            }
        }
        while digits.len() < 3 {
            digits.push('0');
        }
        ms_frac = digits.parse::<i64>().unwrap_or(0);
    }
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + sec;
    (secs as f64) * 1000.0 + ms_frac as f64
}

/// ECMAScript StringNumericLiteral → Number.
fn js_string_to_number(s: &str) -> f64 {
    let is_js_ws = |c: char| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}'
                | ' '
                | '\u{00a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    };
    let t = s.trim_matches(is_js_ws);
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
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return u128::from_str_radix(rest, radix)
                .map(|n| n as f64)
                .unwrap_or(f64::NAN);
        }
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// ToPropertyKey: ToPrimitive(string hint) then ToString.
fn to_property_key(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Object(o) => {
            if is_undef(v) {
                return Ok("undefined".into());
            }
            if let Some(u) = units_of(v) {
                return Ok(units_to_string(&u));
            }
            if let Some(x) = o.get("$num") {
                return Ok(match x.as_str() {
                    Some("NaN") => "NaN".into(),
                    Some("Infinity") => "Infinity".into(),
                    Some("-Infinity") => "-Infinity".into(),
                    _ => "0".into(),
                });
            }
            if let Some(x) = o.get("$bigint") {
                return Ok(x.as_str().unwrap_or("").to_string());
            }
            if let Some(d) = o.get("$date") {
                let s = d.as_str().unwrap_or("");
                return Ok(if s == "Invalid" {
                    "Invalid Date".into()
                } else {
                    s.to_string()
                });
            }
            if let Some(bytes) = o.get("$buffer").and_then(|b| b.as_array()) {
                let bs: Vec<u8> = bytes
                    .iter()
                    .filter_map(|b| b.as_u64().map(|n| (n & 0xff) as u8))
                    .collect();
                return Ok(String::from_utf8_lossy(&bs).into_owned());
            }
            if let Some(bytes) = o.get("$bytes").and_then(|b| b.as_array()) {
                return Ok(bytes
                    .iter()
                    .map(|b| {
                        b.as_u64()
                            .map(|n| ((n & 0xff) as i64).to_string())
                            .unwrap_or_else(|| "NaN".into())
                    })
                    .collect::<Vec<_>>()
                    .join(","));
            }
            if o.contains_key("$map") {
                return Ok("[object Map]".into());
            }
            if o.contains_key("$set") {
                return Ok("[object Set]".into());
            }
            if let Some(r) = o.get("$regexp") {
                let src = r.get("source").and_then(|s| s.as_str()).unwrap_or("");
                let fl = r.get("flags").and_then(|s| s.as_str()).unwrap_or("");
                return Ok(format!("/{src}/{fl}"));
            }
            to_primitive_string(v)
        }
        other => js_to_string(other),
    }
}

// ---- prototype-chain slot model ----------------------------------------------

#[derive(Clone, Debug)]
#[allow(dead_code)] // alias/to_value kept for parity with sibling ports
enum Slot {
    Val(Value),
    Fn {
        alias: Option<&'static str>,
        func_name: &'static str,
    },
    ObjProto,
    Undef,
}

#[allow(dead_code)]
impl Slot {
    fn truthy(&self) -> bool {
        match self {
            Slot::Val(v) => js_truthy(v),
            Slot::Undef => false,
            _ => true,
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Slot::Val(v) => v.clone(),
            Slot::Fn {
                alias, func_name, ..
            } => {
                if let Some(a) = alias {
                    json!({ "$aliasproto": a })
                } else {
                    json!({ "$function": func_name })
                }
            }
            Slot::ObjProto => json!({}),
            Slot::Undef => js_values::js::undefined(),
        }
    }
}

const OBJ_PROTO_FNS: &[&str] = &[
    "toString",
    "toLocaleString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

fn obj_proto_member(key: &str) -> Option<Slot> {
    match key {
        "__proto__" => Some(Slot::ObjProto),
        "constructor" => Some(Slot::Fn {
            alias: Some("constructor"),
            func_name: "Object",
        }),
        _ => OBJ_PROTO_FNS.iter().find(|n| **n == key).map(|n| Slot::Fn {
            alias: Some(n),
            func_name: n,
        }),
    }
}

/// `TABLE[key]` — own prop then Object.prototype members.
fn table_lookup(table: &'static Map<String, Value>, key: &str) -> Slot {
    if let Some(v) = table.get(key) {
        return Slot::Val(v.clone());
    }
    obj_proto_member(key).unwrap_or(Slot::Undef)
}

// ---- muse-web prompt logic ---------------------------------------------------

/// ECMAScript `\s` (WhiteSpace + LineTerminator).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000d}'
            | ' '
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `v === "literal"` where v may be a plain or `$utf16` string.
fn strict_eq_str(v: &Value, lit: &str) -> bool {
    match v {
        Value::String(s) => s == lit,
        _ => units_of(v).is_some_and(|u| units_to_string(&u) == lit),
    }
}

/// `typeof v` for wire values — marker objects unwrap to their JS type.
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
                if o.contains_key("$function") {
                    return "function";
                }
                if let Some(a) = o.get("$aliasproto").and_then(|x| x.as_str()) {
                    return if a == "__proto__" {
                        "object"
                    } else {
                        "function"
                    };
                }
            }
            "object"
        }
    }
}

fn is_string_typed(v: &Value) -> bool {
    units_of(v).is_some()
}

/// `message?.content` / `message?.role` / `part.type` / `part.text` /
/// `part.image_url(.url)` — optional-chained own-property reads. Primitives,
/// strings, arrays and marker objects (Map/Set/Date/Uint8Array…) have no such
/// members, so they all yield `undefined`.
fn member_or_undef(v: &Value, key: &str) -> Value {
    if is_undef(v) || v.is_null() {
        return js_values::js::undefined();
    }
    match v {
        Value::Object(_) => {
            if is_string_typed(v) {
                return js_values::js::undefined();
            }
            prop(v, key)
                .cloned()
                .unwrap_or_else(js_values::js::undefined)
        }
        _ => js_values::js::undefined(),
    }
}

/// `for (const message of messages || [])` — materializes the iterable.
/// Strings/Maps/typed arrays iterate items that can never carry
/// content/role, so they collapse to an empty list (observably identical);
/// Sets iterate real values and must be preserved.
fn iterable_items(messages: &Value) -> Result<Vec<Value>, String> {
    const NOT_ITERABLE: &str = "TypeError: (messages || []) is not iterable";
    if !js_truthy(messages) {
        return Ok(Vec::new());
    }
    match messages {
        Value::Array(a) => Ok(a.clone()),
        Value::String(_) => Ok(Vec::new()),
        Value::Object(o) => {
            if o.contains_key("$set") {
                return Ok(o
                    .get("$set")
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default());
            }
            // $utf16 string, $map entries, $bytes/$buffer numbers — every
            // yielded item is a primitive/entry-array and skips.
            if is_string_typed(messages)
                || o.contains_key("$map")
                || o.contains_key("$bytes")
                || o.contains_key("$buffer")
            {
                return Ok(Vec::new());
            }
            Err(NOT_ITERABLE.into())
        }
        _ => Err(NOT_ITERABLE.into()),
    }
}

/// `contentToText(content, images)` — flattens string/array content to text,
/// collecting image refs into `images` in order.
fn content_to_text(content: &Value, images: &mut Vec<Value>) -> Result<String, String> {
    if content.is_null() || is_undef(content) {
        return Ok(String::new());
    }
    if is_string_typed(content) {
        return Ok(units_to_string(&units_of(content).unwrap()));
    }
    let Value::Array(items) = content else {
        return Ok(String::new());
    };
    let mut parts: Vec<Value> = Vec::new();
    for part in items {
        // `!part || typeof part !== "object"` → skip.
        if !(js_truthy(part) && js_typeof(part) == "object") {
            continue;
        }
        let ptype = member_or_undef(part, "type");
        if strict_eq_str(&ptype, "text")
            || strict_eq_str(&ptype, "input_text")
            || strict_eq_str(&ptype, "output_text")
        {
            let t = member_or_undef(part, "text");
            if js_truthy(&t) {
                parts.push(t);
            }
        } else if strict_eq_str(&ptype, "image_url") || strict_eq_str(&ptype, "input_image") {
            let iu = member_or_undef(part, "image_url");
            let reference = if js_truthy(&iu) && js_typeof(&iu) == "object" {
                member_or_undef(&iu, "url")
            } else {
                iu
            };
            if js_truthy(&reference) {
                images.push(reference);
            }
        }
    }
    // `parts.filter(Boolean).join("\n")`.
    let mut strs = Vec::with_capacity(parts.len());
    for p in parts {
        if js_truthy(&p) {
            strs.push(js_to_string(&p)?);
        }
    }
    Ok(strs.join("\n"))
}

/// JS `String.prototype.trim`.
fn js_trim(s: &str) -> String {
    s.trim_matches(is_js_space).to_string()
}

/// `message?.role || "user"`.
fn coalesce_role(message: &Value) -> Value {
    let role = member_or_undef(message, "role");
    if js_truthy(&role) {
        role
    } else {
        Value::String("user".into())
    }
}

static ROLE_LABELS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    [
        ("system", "System"),
        ("developer", "System"),
        ("user", "User"),
        ("assistant", "Assistant"),
        ("tool", "Tool"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
    .collect()
});

/// ToString of a prototype slot inside the template literal — functions
/// stringify to their V8 native-source form, Object.prototype to
/// "[object Object]".
fn slot_template_string(slot: &Slot) -> Result<String, String> {
    match slot {
        Slot::Val(v) => js_to_string(v),
        Slot::Fn { func_name, .. } => Ok(format!("function {func_name}() {{ [native code] }}")),
        Slot::ObjProto => Ok("[object Object]".into()),
        Slot::Undef => js_to_string(&js_values::js::undefined()),
    }
}

/// `${ROLE_LABELS[role] || role}` — full prototype-chain lookup then `||`.
fn role_label_string(role: &Value) -> Result<String, String> {
    let key = to_property_key(role)?;
    let slot = table_lookup(&ROLE_LABELS, &key);
    if slot.truthy() {
        slot_template_string(&slot)
    } else {
        js_to_string(role)
    }
}

/// `messageTurns(messages)` — role/text pairs with the shared text extraction.
pub fn message_turns(messages: &Value) -> Result<Value, String> {
    let items = iterable_items(messages)?;
    let mut turns = Vec::new();
    for message in &items {
        let content = member_or_undef(message, "content");
        let text = js_trim(&content_to_text(&content, &mut Vec::new())?);
        if !text.is_empty() {
            turns.push(json!([coalesce_role(message), text]));
        }
    }
    Ok(Value::Array(turns))
}

/// `flattenMessages(messages)` — single prompt for the muse.ai text box.
pub fn flatten_messages(messages: &Value) -> Result<Value, String> {
    let items = iterable_items(messages)?;
    let mut images: Vec<Value> = Vec::new();
    let mut turns: Vec<(Value, String)> = Vec::new();
    for message in &items {
        let role = coalesce_role(message);
        let content = member_or_undef(message, "content");
        let text = js_trim(&content_to_text(&content, &mut images)?);
        if !text.is_empty() {
            turns.push((role, text));
        }
    }

    if turns.is_empty() {
        return Ok(json!({ "text": "", "images": images }));
    }
    if turns.len() == 1 && strict_eq_str(&turns[0].0, "user") {
        return Ok(json!({ "text": turns[0].1, "images": images }));
    }

    let mut blocks: Vec<String> = Vec::with_capacity(turns.len() + 1);
    for (role, text) in &turns {
        let label = role_label_string(role)?;
        blocks.push(format!("[{label}]\n{text}"));
    }
    blocks.push(
        "[Instruction]\nContinue the conversation above and reply as the Assistant to the last \
         User message. Output only the reply."
            .to_string(),
    );
    Ok(json!({ "text": blocks.join("\n\n"), "images": images }))
}
