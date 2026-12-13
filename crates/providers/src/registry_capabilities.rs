#![forbid(unsafe_code)]

use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

static DATA: LazyLock<Value> = LazyLock::new(|| {
    js_values::js::from_json(include_str!("../capabilities-data.json"))
        .expect("capabilities-data.json")
});

fn default_caps() -> &'static Map<String, Value> {
    DATA["DEFAULT_CAPABILITIES"].as_object().unwrap()
}
fn service_kind_caps() -> &'static Map<String, Value> {
    DATA["SERVICE_KIND_CAPABILITIES"].as_object().unwrap()
}
fn model_caps() -> &'static Map<String, Value> {
    DATA["MODEL_CAPABILITIES"].as_object().unwrap()
}
fn provider_caps() -> &'static Map<String, Value> {
    DATA["PROVIDER_CAPABILITIES"].as_object().unwrap()
}
fn pattern_caps() -> &'static [Value] {
    DATA["PATTERN_CAPABILITIES"].as_array().unwrap()
}
fn commandcode_text_only() -> &'static [Value] {
    DATA["COMMANDCODE_TEXT_ONLY"].as_array().unwrap()
}

/// Precomputed `id.slice(id.lastIndexOf("/")+1)` bases for the CommandCode
/// text-only denylist (the `includes("/")` check is constant-true for entries
/// that contain one; precompute keeps iteration identical).
static CC_BASES: LazyLock<Vec<String>> = LazyLock::new(|| {
    commandcode_text_only()
        .iter()
        .filter_map(|v| v.as_str())
        .map(|id| {
            id.rsplit_once('/')
                .map(|(_, b)| b.to_string())
                .unwrap_or_else(|| id.to_string())
        })
        .collect()
});

/// Precompiled globs for the fixed PATTERN_CAPABILITIES table.
static PATTERN_RES: LazyLock<Vec<(Regex, Value)>> = LazyLock::new(|| {
    pattern_caps()
        .iter()
        .map(|e| {
            let pat = prop(e, "pattern").and_then(|p| p.as_str()).unwrap_or("");
            let caps = prop(e, "caps").cloned().unwrap_or(Value::Null);
            (compile_glob(pat), caps)
        })
        .collect()
});

// Table getters for the JS adapter's const re-exports.
pub fn table_default_capabilities() -> Value {
    DATA["DEFAULT_CAPABILITIES"].clone()
}
pub fn table_model_capabilities() -> Value {
    DATA["MODEL_CAPABILITIES"].clone()
}
pub fn table_provider_capabilities() -> Value {
    DATA["PROVIDER_CAPABILITIES"].clone()
}
pub fn table_pattern_capabilities() -> Value {
    DATA["PATTERN_CAPABILITIES"].clone()
}

// ---- JS value helpers (shared semantics with provider-pricing) ---------------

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
enum Slot {
    Val(Value),
    Fn {
        alias: Option<&'static str>,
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

// ---- glob matching ------------------------------------------------------------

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

// ---- capability resolution ----------------------------------------------------

/// `model.includes("/") ? model.split("/").pop() : model` — same per-receiver
/// semantics as provider-pricing.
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
                    bytes.iter().any(|b| b.as_u64() == Some(0x2f))
                } else if o.contains_key("$bytes") {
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
        let last = s.rsplit('/').next().unwrap_or("");
        Ok(Value::String(last.to_string()))
    } else {
        Err("TypeError: model.split is not a function".into())
    }
}

/// Own-enumerable entries a `{...spread}` would copy. Functions, prototype
/// objects, and wire sentinels contribute nothing; plain data objects spread
/// their entries in order.
fn spread_entries(slot: &Slot) -> Vec<(String, Value)> {
    match slot {
        Slot::Val(Value::Object(m)) if !m.keys().any(|k| k.starts_with('$')) => {
            m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        }
        _ => Vec::new(),
    }
}

/// `{...DEFAULT_CAPABILITIES, ...slotValue}`.
fn caps_over_default(slot: &Slot) -> Value {
    let mut result = Value::Object(default_caps().clone());
    if let Value::Object(m) = &mut result {
        for (k, v) in spread_entries(slot) {
            m.insert(k, v);
        }
    }
    result
}

/// The CommandCode literal fallback: `{...DEFAULT, reasoning:true,
/// thinkingFormat:"commandcode", thinkingEffortSupported:true,
/// vision:!isCommandCodeTextOnly(model), contextWindow:1000000,
/// maxOutput:384000}` — every key already exists in DEFAULT, so insertion
/// order is unchanged.
fn commandcode_literal(model: &Value) -> Result<Value, String> {
    let mut result = Value::Object(default_caps().clone());
    if let Value::Object(m) = &mut result {
        m.insert("reasoning".into(), json!(true));
        m.insert("thinkingFormat".into(), json!("commandcode"));
        m.insert("thinkingEffortSupported".into(), json!(true));
        m.insert("vision".into(), json!(!is_command_code_text_only(model)?));
        m.insert("contextWindow".into(), json!(1000000));
        m.insert("maxOutput".into(), json!(384000));
    }
    Ok(result)
}

/// `String(model || "").toLowerCase()`.
fn model_string_lower(model: &Value) -> Result<String, String> {
    let picked = if js_truthy(model) {
        model.clone()
    } else {
        json!("")
    };
    Ok(js_to_string(&picked)?.to_lowercase())
}

/// `isCommandCodeTextOnly(model)`.
fn is_command_code_text_only(model: &Value) -> Result<bool, String> {
    let key = model_string_lower(model)?;
    if commandcode_text_only()
        .iter()
        .any(|v| v.as_str() == Some(key.as_str()))
    {
        return Ok(true);
    }
    for base in CC_BASES.iter() {
        if key == *base || key.ends_with(&format!("/{base}")) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_commandcode_provider(provider: &Value) -> bool {
    matches!(provider, Value::String(s) if s == "commandcode" || s == "cmc")
}

/// Stage 1 of `getCapabilitiesForModel`: resolves the table chain. Returns
/// `{"$caps": <value>}` for early/final results or
/// `{"$refine": {"base": <spreadObj>, "provider": p, "model": m}}` when the
/// catalog+vision refine layer must run (the JS adapter invokes the catalog
/// source lazily, then calls `refineCapabilities`).
pub fn resolve_capabilities(provider: Value, model: Value) -> Result<Value, String> {
    if !js_truthy(&model) {
        return Ok(json!({ "$caps": Value::Object(default_caps().clone()) }));
    }
    let base_model = model_base(&model)?;

    // CommandCode wire is /alpha/generate for every model — family patterns
    // must not win here.
    if is_commandcode_provider(&provider) {
        let level1 = table_lookup(provider_caps(), "commandcode");
        for key_v in [model.clone(), base_model.clone()] {
            let mkey = to_property_key(&key_v)?;
            let hit = slot_lookup(&level1, &mkey)?;
            if hit.truthy() {
                return Ok(json!({ "$caps": caps_over_default(&hit) }));
            }
        }
        return Ok(json!({ "$caps": commandcode_literal(&model)? }));
    }

    // 1. Provider-specific override (skipped entirely for falsy provider).
    if js_truthy(&provider) {
        let pkey = to_property_key(&provider)?;
        let level1 = table_lookup(provider_caps(), &pkey);
        for key_v in [model.clone(), base_model.clone()] {
            let mkey = to_property_key(&key_v)?;
            let hit = slot_lookup(&level1, &mkey)?;
            if hit.truthy() {
                return Ok(json!({ "$caps": caps_over_default(&hit) }));
            }
        }
    }

    // 2. Canonical exact lookups feed refine().
    for key_v in [base_model.clone(), model.clone()] {
        let k = to_property_key(&key_v)?;
        let hit = table_lookup(model_caps(), &k);
        if hit.truthy() {
            let base = spread_base(&hit);
            return Ok(refine_marker(base, provider, model));
        }
    }

    // 3. Pattern match (first match wins) feeds refine().
    for (re, caps) in PATTERN_RES.iter() {
        let bm = js_to_string(&base_model)?;
        if re.is_match(&bm) {
            return Ok(refine_marker(caps.clone(), provider, model));
        }
        let mm = js_to_string(&model)?;
        if re.is_match(&mm) {
            return Ok(refine_marker(caps.clone(), provider, model));
        }
    }

    // 4. Floor feeds refine().
    Ok(refine_marker(json!({}), provider, model))
}

fn spread_base(slot: &Slot) -> Value {
    let mut m = Map::new();
    for (k, v) in spread_entries(slot) {
        m.insert(k, v);
    }
    Value::Object(m)
}

fn refine_marker(base: Value, provider: Value, model: Value) -> Value {
    json!({ "$refine": { "base": base, "provider": provider, "model": model } })
}

/// Stage 2 of `getCapabilitiesForModel`: `{...DEFAULT, ...base}` plus the
/// catalog overlay and the vision-name heuristic. `modalities`/`limits` are
/// the catalog source's return values (`$undefined` when no source is
/// installed — the JS adapter only calls the source on this path).
pub fn refine_capabilities(
    base: Value,
    _provider: Value,
    model: Value,
    modalities: Value,
    limits: Value,
) -> Result<Value, String> {
    let mut result = Value::Object(default_caps().clone());
    if let (Value::Object(dst), Value::Object(src)) = (&mut result, &base) {
        for (k, v) in src.iter() {
            dst.insert(k.clone(), v.clone());
        }
    }

    const MODALITY_KEYS: [&str; 4] = ["vision", "pdf", "audioInput", "videoInput"];
    if js_truthy(&modalities) {
        for key in MODALITY_KEYS {
            if data_member(&modalities, key) == Some(&Value::Bool(true))
                && let Value::Object(m) = &mut result
            {
                m.insert(key.to_string(), json!(true));
            }
        }
    }
    if js_truthy(&limits) {
        if let Some(cw) = data_member(&limits, "contextWindow").cloned()
            && js_gt_zero(&cw)?
            && let Value::Object(m) = &mut result
        {
            m.insert("contextWindow".into(), cw);
        }
        if let Some(mo) = data_member(&limits, "maxOutput").cloned()
            && js_gt_zero(&mo)?
            && let Value::Object(m) = &mut result
        {
            m.insert("maxOutput".into(), mo);
        }
    }

    let vision = result
        .get("vision")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !js_truthy(&vision)
        && looks_like_vision(&model)?
        && let Value::Object(m) = &mut result
    {
        m.insert("vision".into(), json!(true));
    }
    Ok(result)
}

/// Plain-object own-property read for catalog results (`modalities[key]`,
/// `limits.field`). Marker objects and non-objects have no such members.
fn data_member<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) if !m.keys().any(|k| k.starts_with('$')) => m.get(key),
        _ => None,
    }
}

/// `x > 0` — the right operand is always the numeric literal 0, so this is
/// ToNumber(ToPrimitive(x)) > 0 except BigInt (mathematical compare).
fn js_gt_zero(v: &Value) -> Result<bool, String> {
    if matches!(v, Value::Object(o) if o.contains_key("$bigint")) {
        return Ok(bigint_is_positive(v));
    }
    Ok(js_to_number(v)? > 0.0)
}

fn bigint_is_positive(v: &Value) -> bool {
    if let Value::Object(o) = v
        && let Some(Value::String(s)) = o.get("$bigint")
    {
        let t = s.trim();
        if t.starts_with('-') {
            return false;
        }
        return !t.trim_start_matches('0').is_empty();
    }
    false
}

// ---- direct exports -----------------------------------------------------------

/// `capabilitiesFromServiceKind(kind)` → `SERVICE_KIND_CAPABILITIES[kind] || null`.
pub fn capabilities_from_service_kind(kind: Value) -> Result<Value, String> {
    let key = to_property_key(&kind)?;
    let hit = table_lookup(service_kind_caps(), &key);
    if hit.truthy() {
        Ok(hit.to_value())
    } else {
        Ok(Value::Null)
    }
}

/// `isGemini4Model(model)` — `/(?:^|\/)gemini-4(?:$|[-.])/i.test(String(model || ""))`.
pub fn is_gemini4_model(model: Value) -> Result<Value, String> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:^|/)gemini-4(?:$|[-.])").unwrap());
    let s = model_string_lower(&model)?;
    // NOTE: model_string_lower lowercases; the regex is case-insensitive anyway,
    // and String(model||"") + /i.test is equivalent to testing the lowered string.
    Ok(Value::Bool(RE.is_match(&s)))
}

/// `looksLikeVisionModel(modelId)` from visionPatterns.js.
pub fn looks_like_vision_model(model_id: Value) -> Result<Value, String> {
    Ok(Value::Bool(looks_like_vision(&model_id)?))
}

fn looks_like_vision(model_id: &Value) -> Result<bool, String> {
    if !js_truthy(model_id) {
        return Ok(false);
    }
    let id = js_to_string(model_id)?.to_lowercase();
    static NOT_VISION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(^|[-_/:.])(image|img)([-_/:.]|$)",
            r"|stable-image|gen[0-9]_image|nanobanana|imagine",
            r"|t2v|i2v|flux|dall|sdxl|diffusion",
            r"|embed|rerank|guard|moderation",
            r"|tts|stt|whisper|voice|speech|audio"
        ))
        .unwrap()
    });
    static VISION_NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(^|[-_/:.])(vision|vl|vlm|multimodal|omni|visual)([-_/:.]|$)",
            r"|[0-9]\.[0-9]+v([-_/:.]|$)",
            r"|(^|[-_/:.])glm-[0-9]+v([-_/:.]|$)",
            r"|(^|[-_/:.])(llava|pixtral|internvl|cogvlm|minicpm-v|moondream|idefics|fuyu)"
        ))
        .unwrap()
    });
    if NOT_VISION.is_match(&id) {
        return Ok(false);
    }
    Ok(VISION_NAME.is_match(&id))
}
