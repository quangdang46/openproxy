//! Provider pricing tables (in `pricing-data.json` at crate root) plus cost math: free-model check, pattern match, pricing lookup, cost formatting/calculation.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

static DATA: LazyLock<Value> = LazyLock::new(|| {
    js_values::js::from_json(include_str!("../pricing-data.json")).expect("pricing-data.json")
});

fn free_namespaces() -> &'static [Value] {
    DATA["FREE_MODEL_NAMESPACES"].as_array().unwrap()
}
fn zero_pricing() -> &'static Value {
    &DATA["ZERO_PRICING"]
}
fn model_pricing() -> &'static Map<String, Value> {
    DATA["MODEL_PRICING"].as_object().unwrap()
}
fn provider_pricing() -> &'static Map<String, Value> {
    DATA["PROVIDER_PRICING"].as_object().unwrap()
}
fn pattern_pricing() -> &'static [Value] {
    DATA["PATTERN_PRICING"].as_array().unwrap()
}

/// Precompiled glob regexes for the fixed PATTERN_PRICING table.
static PATTERN_RES: LazyLock<Vec<(Regex, Value)>> = LazyLock::new(|| {
    pattern_pricing()
        .iter()
        .map(|e| {
            let pat = prop(e, "pattern").and_then(|p| p.as_str()).unwrap_or("");
            let pricing = prop(e, "pricing").cloned().unwrap_or(Value::Null);
            (compile_glob(pat), pricing)
        })
        .collect()
});

// Table getters for the JS adapter's const re-exports.
pub fn table_free_namespaces() -> Value {
    DATA["FREE_MODEL_NAMESPACES"].clone()
}
pub fn table_zero_pricing() -> Value {
    DATA["ZERO_PRICING"].clone()
}
pub fn table_model_pricing() -> Value {
    DATA["MODEL_PRICING"].clone()
}
pub fn table_provider_pricing() -> Value {
    DATA["PROVIDER_PRICING"].clone()
}
pub fn table_pattern_pricing() -> Value {
    DATA["PATTERN_PRICING"].clone()
}

// ---- JS value helpers --------------------------------------------------------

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

/// OrdinaryToPrimitive with string hint, per mode-selection's proven port:
/// own `toString`/`valueOf` members (any data value) are non-callable and
/// skipped; no own `toString` → inherited `Object.prototype.toString` gives
/// `"[object Object]"`; otherwise `valueOf` returns the object → TypeError.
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
fn js_to_string(v: &Value) -> Result<String, String> {
    if is_undef(v) {
        return Ok("undefined".into());
    }
    match v {
        Value::Null => Ok("null".into()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(js_values::js::number_to_string(
            n.as_f64().unwrap_or(f64::NAN),
        )),
        Value::String(s) => Ok(s.clone()),
        Value::Array(a) => {
            // join(","): null and undefined elements become "".
            let mut parts = Vec::with_capacity(a.len());
            for x in a {
                if x.is_null() || is_undef(x) {
                    parts.push(String::new());
                } else {
                    parts.push(js_to_string(x)?);
                }
            }
            Ok(parts.join(","))
        }
        Value::Object(o) => {
            if let Some(u) = units_of(v) {
                return Ok(units_to_string(&u));
            }
            if let Some(x) = o.get("$num") {
                return Ok(match x.as_str() {
                    Some("NaN") => "NaN".into(),
                    Some("Infinity") => "Infinity".into(),
                    Some("-Infinity") => "-Infinity".into(),
                    _ => "0".into(), // "-0" and anything else numeric → "0"
                });
            }
            if let Some(x) = o.get("$bigint") {
                return Ok(x.as_str().unwrap_or("").to_string());
            }
            if let Some(d) = o.get("$date") {
                let s = d.as_str().unwrap_or("");
                // Date.prototype.toString is tz-bound → documented divergence.
                return Ok(if s == "Invalid" {
                    "Invalid Date".into()
                } else {
                    s.to_string()
                });
            }
            if let Some(bytes) = o.get("$buffer").and_then(|b| b.as_array()) {
                // Buffer.prototype.toString() → UTF-8 decode.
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
                return Ok(String::from_utf8_lossy(&bs).into_owned());
            }
            if let Some(bytes) = o.get("$bytes").and_then(|b| b.as_array()) {
                // %TypedArray%.prototype.toString → join(",") of ToNumber'd bytes.
                return Ok(bytes
                    .iter()
                    .map(|b| match js_to_number(b) {
                        Ok(n) if n.is_finite() => (n.trunc().rem_euclid(256.0) as i64).to_string(),
                        _ => "NaN".into(),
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
    }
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
                // Date valueOf → ms since epoch (ISO-8601 marker payload).
                let s = o.get("$date").and_then(|d| d.as_str()).unwrap_or("");
                return Ok(iso_to_ms(s));
            }
            // Remaining objects: ToPrimitive(number hint) resolves through
            // the same members as ToString here (Buffer utf8, Uint8Array
            // join, Map/Set/RegExp tags, plain "[object Object]") — parse it.
            let s = js_to_string(v)?;
            Ok(js_string_to_number(&s))
        }
    }
}

/// `$date` marker payload → epoch ms. Payload is `Date.prototype.toISOString()`
/// (`YYYY-MM-DDTHH:MM:SS.sssZ`) or `"Invalid"`.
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
    // Fractional seconds: ".sss" — take up to 3 digits, pad right.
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
    // Days from civil (Howard Hinnant's algorithm).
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
    // JS WhiteSpace + LineTerminator trim set.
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
enum Slot {
    Val(Value),
    Fn {
        /// `$aliasproto` name when the function is an Object.prototype member.
        alias: Option<&'static str>,
        /// Recorded `$function` name otherwise.
        func_name: &'static str,
        arity: f64,
        has_own_prototype: bool,
    },
    ObjProto,
    FuncProto,
    Undef,
}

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
            Slot::FuncProto => json!({ "$function": "" }),
            Slot::Undef => js_values::js::undefined(),
        }
    }
}

const OBJ_PROTO_FNS: &[(&str, f64)] = &[
    ("toString", 0.0),
    ("toLocaleString", 0.0),
    ("valueOf", 0.0),
    ("hasOwnProperty", 1.0),
    ("isPrototypeOf", 1.0),
    ("propertyIsEnumerable", 1.0),
    ("__defineGetter__", 2.0),
    ("__defineSetter__", 2.0),
    ("__lookupGetter__", 1.0),
    ("__lookupSetter__", 1.0),
];

fn obj_proto_member(key: &str) -> Option<Slot> {
    match key {
        "__proto__" => Some(Slot::ObjProto),
        "constructor" => Some(Slot::Fn {
            alias: Some("constructor"),
            func_name: "Object",
            arity: 1.0,
            has_own_prototype: true,
        }),
        _ => OBJ_PROTO_FNS
            .iter()
            .find(|(n, _)| *n == key)
            .map(|(n, arity)| Slot::Fn {
                alias: Some(n),
                func_name: n,
                arity: *arity,
                has_own_prototype: false,
            }),
    }
}

fn func_member(name: &'static str, arity: f64) -> Slot {
    Slot::Fn {
        alias: None,
        func_name: name,
        arity,
        has_own_prototype: false,
    }
}

fn function_ctor() -> Slot {
    Slot::Fn {
        alias: None,
        func_name: "Function",
        arity: 1.0,
        has_own_prototype: true,
    }
}

const STRICT_ACCESSOR_ERR: &str = "TypeError: 'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them";

/// Member lookup on `Function.prototype`.
fn func_proto_lookup(key: &str) -> Result<Slot, String> {
    match key {
        "length" => return Ok(Slot::Val(js_values::js::number(0.0))),
        "name" => return Ok(Slot::Val(Value::String(String::new()))),
        "arguments" | "caller" => return Err(STRICT_ACCESSOR_ERR.to_string()),
        "call" => return Ok(func_member("call", 1.0)),
        "apply" => return Ok(func_member("apply", 2.0)),
        "bind" => return Ok(func_member("bind", 1.0)),
        "toString" => return Ok(func_member("toString", 0.0)),
        "constructor" => return Ok(function_ctor()),
        "__proto__" => return Ok(Slot::ObjProto),
        _ => {}
    }
    obj_proto_member(key).map_or(Ok(Slot::Undef), Ok)
}

/// Member lookup on a function object: own props, then Function.prototype.
fn fn_lookup(
    func_name: &str,
    arity: f64,
    has_own_prototype: bool,
    key: &str,
) -> Result<Slot, String> {
    match key {
        "length" => return Ok(Slot::Val(js_values::js::number(arity))),
        "name" => return Ok(Slot::Val(Value::String(func_name.to_string()))),
        "arguments" | "caller" => return Err(STRICT_ACCESSOR_ERR.to_string()),
        "prototype" => {
            if has_own_prototype {
                return Ok(if func_name == "Function" {
                    Slot::FuncProto
                } else {
                    Slot::ObjProto
                });
            }
        }
        // A function's [[Prototype]] is Function.prototype.
        "__proto__" => return Ok(Slot::FuncProto),
        _ => {}
    }
    func_proto_lookup(key)
}

/// `receiver[key]` where receiver is a Slot from a table lookup.
fn slot_lookup(recv: &Slot, key: &str) -> Result<Slot, String> {
    match recv {
        Slot::Val(v) => match v {
            Value::Object(m) => {
                if let Some(x) = m.get(key).filter(|x| !js_values::js::is_undefined(x)) {
                    return Ok(Slot::Val(x.clone()));
                }
                Ok(obj_proto_member(key).unwrap_or(Slot::Undef))
            }
            _ => Ok(Slot::Undef),
        },
        Slot::Fn {
            func_name,
            arity,
            has_own_prototype,
            ..
        } => fn_lookup(func_name, *arity, *has_own_prototype, key),
        Slot::ObjProto => {
            if key == "__proto__" {
                return Ok(Slot::Val(Value::Null));
            }
            Ok(obj_proto_member(key).unwrap_or(Slot::Undef))
        }
        Slot::FuncProto => func_proto_lookup(key),
        Slot::Undef => Ok(Slot::Undef),
    }
}

/// `TABLE[key]` — own prop then Object.prototype members.
fn table_lookup(table: &'static Map<String, Value>, key: &str) -> Slot {
    if let Some(v) = table.get(key) {
        return Slot::Val(v.clone());
    }
    obj_proto_member(key).unwrap_or(Slot::Undef)
}

// ---- exports -----------------------------------------------------------------

/// `isFreeModel(model)`.
pub fn is_free_model(model: Value) -> Result<Value, String> {
    if !js_truthy(&model) {
        return Ok(Value::Bool(false));
    }
    let s = js_to_string(&model)?.to_lowercase();
    let hit = free_namespaces()
        .iter()
        .filter_map(|ns| ns.as_str())
        .any(|ns| s.starts_with(ns));
    Ok(Value::Bool(hit))
}

/// `matchPattern(pattern, model)` — glob `*` → JS `.*`, anchored, /i.
pub fn match_pattern(pattern: Value, model: Value) -> Result<Value, String> {
    // `pattern.split("*")` — strings (plain or $utf16) only.
    let pat_str = match units_of(&pattern) {
        Some(u) => units_to_string(&u),
        None => match &pattern {
            Value::Null => {
                return Err("TypeError: Cannot read properties of null (reading 'split')".into());
            }
            _ if is_undef(&pattern) => {
                return Err(
                    "TypeError: Cannot read properties of undefined (reading 'split')".into(),
                );
            }
            _ => return Err("TypeError: pattern.split is not a function".into()),
        },
    };
    let re = compile_glob(&pat_str);
    // `regex.test(model)` → ToString(model).
    let s = js_to_string(&model)?;
    Ok(Value::Bool(re.is_match(&s)))
}

/// `"^" + glob.split("*").map(escape).join(".*") + "$"` with /i — JS `.`
/// excludes \n \r \u2028 \u2029.
fn compile_glob(pat: &str) -> Regex {
    let joiner = r"[^\n\r\u{2028}\u{2029}]*";
    let body = pat
        .split('*')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(joiner);
    Regex::new(&format!("(?i)^(?:{body})$")).expect("matchPattern regex")
}

/// `getPricingForModel(provider, model)`.
pub fn get_pricing_for_model(provider: Value, model: Value) -> Result<Value, String> {
    if !js_truthy(&model) {
        return Ok(Value::Null);
    }
    // 1. PROVIDER_PRICING[provider]?.[model]
    if js_truthy(&provider) {
        let pkey = to_property_key(&provider)?;
        let level1 = table_lookup(provider_pricing(), &pkey);
        if !matches!(level1, Slot::Undef) {
            let mkey = to_property_key(&model)?;
            let hit = slot_lookup(&level1, &mkey)?;
            if hit.truthy() {
                return Ok(hit.to_value());
            }
        }
    }
    // 2. Free namespaces bill $0.
    let free = is_free_model(model.clone())?;
    if matches!(free, Value::Bool(true)) {
        return Ok(zero_pricing().clone());
    }
    // 3. Canonical pricing on the vendor-stripped base id.
    let base_model = model_base(&model)?;
    let bkey = to_property_key(&base_model)?;
    let hit = table_lookup(model_pricing(), &bkey);
    if hit.truthy() {
        return Ok(hit.to_value());
    }
    let mkey = to_property_key(&model)?;
    let hit = table_lookup(model_pricing(), &mkey);
    if hit.truthy() {
        return Ok(hit.to_value());
    }
    // 4. Pattern pricing (precompiled; table patterns are plain strings).
    for (re, pricing) in PATTERN_RES.iter() {
        let hit = |v: &Value| -> Result<bool, String> { Ok(re.is_match(&js_to_string(v)?)) };
        if hit(&base_model)? || hit(&model)? {
            return Ok(pricing.clone());
        }
    }
    Ok(Value::Null)
}

/// `model.includes("/") ? model.split("/").pop() : model` — per-receiver method
/// availability: String has both, Array has `includes` only, Buffer has a
/// byte-search `includes` but no `split`, other objects throw.
fn model_base(model: &Value) -> Result<Value, String> {
    let is_stringish = matches!(model, Value::String(_)) || units_of(model).is_some();
    let includes_hit = if is_stringish {
        let u = units_of(model).unwrap();
        js_values::utf16::index_of(&u, &js_values::utf16::units("/"), 0).is_some()
    } else {
        match model {
            Value::Array(a) => a.iter().any(|x| {
                *x == json!("/")
                    || matches!(x, Value::String(s) if s == "/")
                    || (units_of(x).is_some_and(|u| u == vec!['/' as u16]))
            }),
            Value::Object(o) => {
                if let Some(bytes) = o.get("$buffer").and_then(|b| b.as_array()) {
                    // Buffer.prototype.includes("") searches raw bytes for '/'.
                    bytes.iter().any(|b| b.as_u64() == Some(0x2f))
                } else if o.contains_key("$bytes") {
                    // %TypedArray%.includes ToNumbers the needle → NaN → false.
                    false
                } else {
                    return Err("TypeError: model.includes is not a function".into());
                }
            }
            _ => return Err("TypeError: model.includes is not a function".into()),
        }
    };
    if !includes_hit {
        return Ok(model.clone());
    }
    if is_stringish {
        let u = units_of(model).unwrap();
        let s = units_to_string(&u);
        // split("/").pop() — last segment after the final '/'.
        let last = s.rsplit('/').next().unwrap_or("");
        Ok(Value::String(last.to_string()))
    } else {
        Err("TypeError: model.split is not a function".into())
    }
}

/// `getDefaultPricing()` → PROVIDER_PRICING.
pub fn get_default_pricing() -> Result<Value, String> {
    Ok(Value::Object(provider_pricing().clone()))
}

/// `formatCost(cost)`.
pub fn format_cost(cost: Value) -> Result<Value, String> {
    if cost.is_null() || is_undef(&cost) {
        return Ok(Value::String("$0.00".into()));
    }
    let n = js_to_number(&cost)?;
    if n.is_nan() {
        return Ok(Value::String("$0.00".into()));
    }
    // `cost.toFixed(2)` exists only on numbers.
    let num = match &cost {
        Value::Number(_) => n,
        Value::Object(o) if o.contains_key("$num") => n,
        _ => return Err("TypeError: cost.toFixed is not a function".into()),
    };
    Ok(Value::String(format!("${}", js_to_fixed(num, 2))))
}

/// ECMAScript `Number.prototype.toFixed(f)` — exact decimal expansion,
/// half away from zero on magnitude; negative sign preserved even when the
/// rounded result is zero (`(-0.001).toFixed(2)` → `"-0.00"`).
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
        // ax*scale is an exact integer < 1e23 → fits u128; e ≤ 17 here.
        (m as u128) * scale * (1u128 << e as usize)
    } else {
        let num = (m as u128) * scale;
        let k = (-e) as u32;
        if k >= 128 {
            // num < 2^61 ≪ 2^(k-1) → rounds to zero.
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

/// `calculateCostFromTokens(tokens, pricing)`.
pub fn calculate_cost_from_tokens(tokens: Value, pricing: Value) -> Result<Value, String> {
    if !js_truthy(&tokens) || !js_truthy(&pricing) {
        return Ok(js_values::js::number(0.0));
    }
    let input_tokens = or_chain(&tokens, &["prompt_tokens", "input_tokens"])?;
    let cached_tokens = or_chain(&tokens, &["cached_tokens", "cache_read_input_tokens"])?;
    let cache_creation = or_default(&tokens, "cache_creation_input_tokens")?;
    let output_tokens = or_chain(&tokens, &["completion_tokens", "output_tokens"])?;
    let reasoning_tokens = or_default(&tokens, "reasoning_tokens")?;

    let pricing_input = prop(&pricing, "input")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let pricing_output = prop(&pricing, "output")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let pricing_cached = prop(&pricing, "cached")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let pricing_reasoning = prop(&pricing, "reasoning")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let pricing_cache_creation = prop(&pricing, "cache_creation")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);

    // nonCachedInput = Math.max(0, input - cached - creation)
    let inner = js_sub(&input_tokens, &cached_tokens)?;
    let diff = js_sub_num(inner, &cache_creation)?;
    let non_cached = js_math_max_zero(diff)?;

    let mut cost = 0.0f64;
    let rate_in = js_div(js_to_numeric(&pricing_input)?, Num::F(1_000_000.0))?;
    cost += non_cached * rate_in;

    if js_gt_zero(&cached_tokens)? {
        let src = if js_truthy(&pricing_cached) {
            pricing_cached
        } else {
            pricing_input.clone()
        };
        let rate = js_div(js_to_numeric(&src)?, Num::F(1_000_000.0))?;
        cost += js_mul(js_to_numeric(&cached_tokens)?, rate)?;
    }
    {
        let rate_out = js_div(js_to_numeric(&pricing_output)?, Num::F(1_000_000.0))?;
        cost += js_mul(js_to_numeric(&output_tokens)?, rate_out)?;
    }
    if js_gt_zero(&reasoning_tokens)? {
        let src = if js_truthy(&pricing_reasoning) {
            pricing_reasoning
        } else {
            pricing_output.clone()
        };
        let rate = js_div(js_to_numeric(&src)?, Num::F(1_000_000.0))?;
        cost += js_mul(js_to_numeric(&reasoning_tokens)?, rate)?;
    }
    if js_gt_zero(&cache_creation)? {
        let src = if js_truthy(&pricing_cache_creation) {
            pricing_cache_creation
        } else {
            pricing_input.clone()
        };
        let rate = js_div(js_to_numeric(&src)?, Num::F(1_000_000.0))?;
        cost += js_mul(js_to_numeric(&cache_creation)?, rate)?;
    }
    Ok(js_values::js::number(cost))
}

/// `a || b || 0` over named props.
fn or_chain(v: &Value, keys: &[&str]) -> Result<Value, String> {
    for k in keys {
        if let Some(p) = prop(v, k)
            && js_truthy(p)
        {
            return Ok(p.clone());
        }
    }
    Ok(js_values::js::number(0.0))
}

/// `obj.key || 0` — single prop with falsy→0.
fn or_default(v: &Value, key: &str) -> Result<Value, String> {
    match prop(v, key) {
        Some(p) if js_truthy(p) => Ok(p.clone()),
        _ => Ok(js_values::js::number(0.0)),
    }
}

// ---- numeric coercion ---------------------------------------------------------

#[derive(Clone, Copy)]
enum Num {
    F(f64),
    /// BigInt — digits irrelevant: any BigInt reaching Math.max/Number mixing
    /// throws before its value matters.
    I,
}

fn is_bigint(v: &Value) -> bool {
    matches!(v, Value::Object(o) if o.contains_key("$bigint"))
}

/// ToNumeric: ToNumber except BigInt → BigInt.
fn js_to_numeric(v: &Value) -> Result<Num, String> {
    if is_bigint(v) {
        return Ok(Num::I);
    }
    Ok(Num::F(js_to_number(v)?))
}

/// `a - b` — BigInt mixes throw.
fn js_sub(a: &Value, b: &Value) -> Result<Num, String> {
    js_sub_num(js_to_numeric(a)?, b)
}

fn js_sub_num(a: Num, b: &Value) -> Result<Num, String> {
    match (a, js_to_numeric(b)?) {
        (Num::F(x), Num::F(y)) => Ok(Num::F(x - y)),
        (Num::I, Num::I) => Ok(Num::I),
        _ => Err("TypeError: Cannot mix BigInt and other types, use explicit conversions".into()),
    }
}

/// `Math.max(0, x)` — ToNumber(x); BigInt throws the convert TypeError.
fn js_math_max_zero(x: Num) -> Result<f64, String> {
    match x {
        Num::I => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        Num::F(f) => {
            if f.is_nan() {
                Ok(f64::NAN)
            } else if f > 0.0 {
                Ok(f)
            } else {
                Ok(0.0)
            }
        }
    }
}

/// `tokens * rate` — rate is always a Number; BigInt token mixes throw.
fn js_mul(a: Num, b: f64) -> Result<f64, String> {
    match a {
        Num::F(x) => Ok(x * b),
        Num::I => {
            Err("TypeError: Cannot mix BigInt and other types, use explicit conversions".into())
        }
    }
}

/// `a / b` — b is the numeric literal 1000000; BigInt numerator mixes throw.
fn js_div(a: Num, b: Num) -> Result<f64, String> {
    match (a, b) {
        (Num::F(x), Num::F(y)) => Ok(x / y),
        _ => Err("TypeError: Cannot mix BigInt and other types, use explicit conversions".into()),
    }
}

/// `x > 0` — relational compare; BigInt compares mathematically, NaN → false.
fn js_gt_zero(v: &Value) -> Result<bool, String> {
    match js_to_numeric(v)? {
        Num::I => Ok(bigint_is_positive(v)),
        Num::F(f) => Ok(f > 0.0),
    }
}

fn bigint_is_positive(v: &Value) -> bool {
    if let Value::Object(o) = v
        && let Some(Value::String(s)) = o.get("$bigint")
    {
        let t = s.trim();
        if t.starts_with('-') {
            return false; // negative BigInt is never > 0
        }
        return !t.trim_start_matches('0').is_empty();
    }
    false
}
