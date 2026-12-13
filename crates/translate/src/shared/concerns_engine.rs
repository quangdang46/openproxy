#![forbid(unsafe_code)]

//! Shared translator-concerns engine (finish reasons, data URIs, reasoning/thinking, tool-call ids, usage, Kiro validation, strip/apply passes) — the former `translator-concerns` `port`, kept under a domain name; sibling modules in this crate call it directly (`crate::shared::concerns_engine`).

mod pinned {
    //!
    //! then call `pinned::now_ms()` where the original reads the clock and `pinned::random()` where
    //! it draws a random number. While `record`, `diff`, `fuzz` and `gate` run, the clock is fixed at
    //! cases). Without those variables (in production) the real clock and a clock seed are used.
    //!
    //! The generator, as the drivers run it, on wrapping `u32` arithmetic:
    //!
    //! ```text
    //! state = state + 0x6D2B79F5
    //! t = (state ^ (state >> 15)) * (state | 1)
    //! t = t ^ (t + (t ^ (t >> 7)) * (t | 61))
    //! next_u32 = t ^ (t >> 14)
    //! ```
    //!
    //! JS `Math.random()` and Python `random.random()` are `next_u32() / 2^32`. Python's
    //! `getrandbits(k)` is `next_u32() >> (32 - k)` up to 32 bits and fills wider values 32 bits at a
    //! time from the low end; `randint`, `choice`, `shuffle` and the other `random` functions are
    //! CPython's own on top of those two, drawing indexes with `randbelow`. `random.seed()` does
    //! nothing while pinned. `Date.now()`, `new Date()` and `Date()` read `now_ms()`; `time.time()`,
    //! `datetime.now()`, `datetime.utcnow()` and `date.today()` read `now_secs()`.

    #![allow(dead_code)]

    use std::cell::Cell;
    use std::time::{SystemTime, UNIX_EPOCH};

    thread_local! {
        static STATE: Cell<(Option<u64>, u32, bool)> = const { Cell::new((None, 0, false)) };
    }

    fn var<T: std::str::FromStr>(name: &str) -> Option<T> {
        std::env::var(name).ok()?.parse().ok()
    }

    fn real_ms() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    }

    /// Milliseconds since the Unix epoch, like JS `Date.now()`.
    pub fn now_ms() -> f64 {
        var::<i64>("RUST_ANYTHING_NOW_MS").map_or_else(|| real_ms().floor(), |ms| ms as f64)
    }

    /// Seconds since the Unix epoch, like Python `time.time()`.
    pub fn now_secs() -> f64 {
        var::<i64>("RUST_ANYTHING_NOW_MS")
            .map_or_else(|| real_ms() / 1000.0, |ms| ms as f64 / 1000.0)
    }

    /// The next 32 random bits.
    pub fn next_u32() -> u32 {
        let seed = var::<u32>("RUST_ANYTHING_SEED");
        let case = var::<u64>("RUST_ANYTHING_CASE");
        STATE.with(|cell| {
            let (last_case, mut state, started) = cell.get();
            if !started || (seed.is_some() && case != last_case) {
                state = seed.unwrap_or_else(|| real_ms().to_bits() as u32);
            }
            state = state.wrapping_add(0x6D2B_79F5);
            let mut t = (state ^ (state >> 15)).wrapping_mul(state | 1);
            t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
            cell.set((case, state, true));
            t ^ (t >> 14)
        })
    }

    /// A float in `[0, 1)`, like JS `Math.random()` and Python `random.random()`.
    pub fn random() -> f64 {
        f64::from(next_u32()) / 4_294_967_296.0
    }

    /// Python's `random.getrandbits(k)`, for `k` up to 64.
    pub fn getrandbits(k: u32) -> u64 {
        assert!(k <= 64, "getrandbits takes at most 64 bits here");
        match k {
            0 => 0,
            1..=32 => u64::from(next_u32() >> (32 - k)),
            _ => {
                let low = u64::from(next_u32());
                low | (u64::from(next_u32() >> (64 - k)) << 32)
            }
        }
    }

    /// CPython's `Random._randbelow(n)`: an integer in `[0, n)`, as `randint`, `randrange`,
    /// `choice` and `shuffle` draw them.
    pub fn randbelow(n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        let k = 64 - n.leading_zeros();
        loop {
            let r = getrandbits(k);
            if r < n {
                return r;
            }
        }
    }
}

use regex::Regex;
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::sync::LazyLock;

thread_local! {
    /// Typed-API entropy channel: when set, `now_millis()` reads this epoch-ms
    /// value instead of the clock (`pinned::now_ms()` / `Date.now()`). Used by
    /// `api` for the `msg_`/`toolu_`/`call_…_<ts>` id fallbacks so callers can
    /// supply deterministic timestamps. Scoped and thread-local — nested
    /// calls restore the previous value.
    static NOW_MS_OVERRIDE: Cell<Option<f64>> = const { Cell::new(None) };
}

/// Run `f` with `now_millis()` reading `now_ms` (epoch milliseconds) when
/// `Some`, `pinned::now_ms()` when `None`. Any previous override is restored
/// when `f` returns, so nested calls compose.
pub(crate) fn with_now_ms<T>(now_ms: Option<f64>, f: impl FnOnce() -> T) -> T {
    struct Guard(Option<f64>);
    impl Drop for Guard {
        fn drop(&mut self) {
            NOW_MS_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let prev = NOW_MS_OVERRIDE.with(|c| c.replace(now_ms));
    let _guard = Guard(prev);
    f()
}

static RE_DATA_URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^data:([^;]+);base64,(.+)$").unwrap());
static RE_MODEL_PAREN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*)\([^()]+\)\s*$").unwrap());
static RE_SUFFIX_VALUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*)\(([^()]+)\)\s*$").unwrap());
static RE_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+$").unwrap());
static RE_NON_TOOL_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-zA-Z0-9_-]").unwrap());
static RE_FULL_TOOL_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]+$").unwrap());

const KIRO_TOOL_NAME_MAX: usize = 64;
const KIRO_TOOL_DESCRIPTION_MAX: usize = 10237;
const KIRO_TOOL_ID_MAX: usize = 64;

// ---------------------------------------------------------------------------
// JS value semantics over the wire representation.
// ---------------------------------------------------------------------------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            // $num/$utf16 markers stand for numbers/strings.
            if let Some(f) = js_values::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = js_values::js::string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

/// `v == null` (loose): null or the undefined marker.
fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// Member access `v?.key` / `v.key`: primitives and null/undefined yield absent.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// Member access for `??` chains: null AND undefined are absent.
fn prop_nn<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !x.is_null() && !is_undef(x)),
        _ => None,
    }
}

/// The JS string a value carries (`typeof v === "string"`), plain or `$utf16`.
fn js_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
    }
}

/// JS `String(v)` / template-literal coercion.
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = js_values::js::as_number(v) {
                    return js_values::js::number_to_string(x);
                }
                if let Some(u) = js_values::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
                if o.contains_key("$map") {
                    return "[object Map]".to_string();
                }
                if o.contains_key("$set") {
                    return "[object Set]".to_string();
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// JS `Number(v)` / numeric coercion for comparisons and `Number(...)`.
fn js_to_number(v: &Value) -> f64 {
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
        Value::String(s) => js_number_from_string(s),
        Value::Array(a) => {
            if a.is_empty() {
                return 0.0;
            }
            let joined = a
                .iter()
                .map(|x| {
                    if x.is_null() || is_undef(x) {
                        String::new()
                    } else {
                        js_to_string(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            js_number_from_string(&joined)
        }
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = js_values::js::as_number(v) {
                    return x;
                }
                if let Some(u) = js_values::js::string_units(v) {
                    return js_number_from_string(&String::from_utf16_lossy(&u));
                }
                if let Some(b) = o.get("$bigint").and_then(Value::as_str) {
                    return b.parse::<f64>().unwrap_or(f64::NAN);
                }
            }
            f64::NAN
        }
    }
}

/// `String.prototype.trim` whitespace set (JS adds U+FEFF to Unicode White_Space).
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS `Number(string)`.
fn js_number_from_string(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    // Radix literals take no sign: "-0x10" is NaN in JS.
    let unsigned = t
        .strip_prefix('-')
        .or_else(|| t.strip_prefix('+'))
        .unwrap_or(t);
    let is_radix = unsigned.starts_with("0x")
        || unsigned.starts_with("0X")
        || unsigned.starts_with("0b")
        || unsigned.starts_with("0B")
        || unsigned.starts_with("0o")
        || unsigned.starts_with("0O");
    if is_radix && unsigned.len() != t.len() {
        return f64::NAN;
    }
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(bin, 2)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        u64::from_str_radix(oct, 8)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    } else {
        // Rust's parser accepts "inf"/"NaN" spellings JS rejects; guard the alphabet.
        if body
            .chars()
            .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
        {
            return f64::NAN;
        }
        body.parse::<f64>().unwrap_or(f64::NAN)
    };
    if neg { -parsed } else { parsed }
}

/// Strict `===` between wire values. `$num`/`$utf16`/`$undefined` markers stand
/// for the primitives they encode; objects compare structurally (the wire has
/// no identity — the closest available approximation).
fn js_strict_eq(a: &Value, b: &Value) -> bool {
    if is_undef(a) || is_undef(b) {
        return is_undef(a) && is_undef(b);
    }
    match (js_values::js::as_number(a), js_values::js::as_number(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    match (js_str(a), js_str(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    a == b
}

/// SameValueZero for Set/Map membership (NaN equals NaN, -0 equals +0).
fn same_value_zero(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (js_values::js::as_number(a), js_values::js::as_number(b)) {
        return x == y || (x.is_nan() && y.is_nan());
    }
    js_strict_eq(a, b)
}

fn vec_contains(hay: &[Value], needle: &Value) -> bool {
    hay.iter().any(|x| same_value_zero(x, needle))
}

/// `$map` marker -> entries (JS Map argument over the JSON path).
fn map_entries(v: &Value) -> Option<Vec<(Value, Value)>> {
    let arr = v.as_object()?.get("$map")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for pair in arr {
        let p = pair.as_array()?;
        if p.len() != 2 {
            return None;
        }
        out.push((p[0].clone(), p[1].clone()));
    }
    Some(out)
}

/// A JS Map held as insertion-ordered entries.
#[derive(Clone)]
enum NameMap {
    Map(Vec<(Value, Value)>),
    /// Present but not Map-like: `.get` throws a TypeError when reached.
    Invalid,
}

impl NameMap {
    fn get(&self, key: &Value) -> Result<Option<&Value>, String> {
        match self {
            NameMap::Map(entries) => Ok(entries
                .iter()
                .find(|(k, _)| same_value_zero(k, key))
                .map(|(_, v)| v)),
            NameMap::Invalid => Err("TypeError: nameMap.get is not a function".to_string()),
        }
    }
    fn set(&mut self, key: Value, val: Value) {
        if let NameMap::Map(entries) = self {
            if let Some(slot) = entries.iter_mut().find(|(k, _)| same_value_zero(k, &key)) {
                slot.1 = val;
            } else {
                entries.push((key, val));
            }
        }
    }
    fn has(&self, key: &Value) -> bool {
        matches!(self, NameMap::Map(entries) if entries.iter().any(|(k, _)| same_value_zero(k, key)))
    }
}

fn parse_name_map(v: Option<&Value>) -> NameMap {
    match v {
        None => NameMap::Map(Vec::new()),
        Some(x) if is_undef(x) => NameMap::Map(Vec::new()),
        Some(x) => match map_entries(x) {
            Some(e) => NameMap::Map(e),
            None => NameMap::Invalid,
        },
    }
}

fn name_map_output(m: &NameMap) -> Value {
    match m {
        NameMap::Map(entries) => json!({
            "$map": entries.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()
        }),
        NameMap::Invalid => js_values::js::undefined(),
    }
}

/// `JSON.parse(JSON.stringify(v))` clone semantics: undefined props drop, undefined
/// array slots become null, non-finite numbers become null, markers unwrap.
fn json_clone(v: &Value) -> Result<Value, String> {
    fn go(v: &Value, out: &mut Value) -> Result<(), String> {
        match v {
            Value::Null | Value::Bool(_) | Value::Number(_) => {
                *out = match v {
                    Value::Number(n) => {
                        let f = n.as_f64().unwrap_or(f64::NAN);
                        if f.is_finite() {
                            js_values::js::number(f)
                        } else {
                            Value::Null
                        }
                    }
                    other => other.clone(),
                };
            }
            Value::String(s) => *out = Value::String(s.clone()),
            Value::Array(a) => {
                let mut items = Vec::with_capacity(a.len());
                for x in a {
                    let mut item = Value::Null;
                    go(x, &mut item)?;
                    items.push(item);
                }
                *out = Value::Array(items);
            }
            Value::Object(o) => {
                if o.len() == 1 {
                    if is_undef(v) {
                        *out = js_values::js::undefined();
                        return Ok(());
                    }
                    if let Some(x) = js_values::js::as_number(v) {
                        *out = if x.is_finite() {
                            js_values::js::number(x)
                        } else {
                            Value::Null
                        };
                        return Ok(());
                    }
                    if let Some(u) = js_values::js::string_units(v) {
                        *out = Value::String(String::from_utf16_lossy(&u));
                        return Ok(());
                    }
                    if o.contains_key("$map") || o.contains_key("$set") {
                        *out = json!({});
                        return Ok(());
                    }
                    if o.contains_key("$bigint") {
                        return Err("TypeError: Do not know how to serialize a BigInt".to_string());
                    }
                    if let Some(d) = o.get("$date") {
                        *out = match d.as_str() {
                            Some("Invalid") | None => Value::Null,
                            Some(s) => Value::String(s.to_string()),
                        };
                        return Ok(());
                    }
                    if let Some(b) = o.get("$buffer")
                        && let Some(data) = b.as_array()
                    {
                        *out = json!({"type": "Buffer", "data": data});
                        return Ok(());
                    }
                    if let Some(b) = o.get("$bytes")
                        && let Some(data) = b.as_array()
                    {
                        let mut m = Map::new();
                        for (i, x) in data.iter().enumerate() {
                            m.insert(i.to_string(), x.clone());
                        }
                        *out = Value::Object(m);
                        return Ok(());
                    }
                }
                let mut m = Map::new();
                for (k, val) in o {
                    if is_undef(val) {
                        continue; // JSON.stringify drops undefined object props
                    }
                    let mut item = Value::Null;
                    go(val, &mut item)?;
                    m.insert(k.clone(), item);
                }
                *out = Value::Object(m);
            }
        }
        Ok(())
    }
    let mut out = Value::Null;
    go(v, &mut out)?;
    Ok(out)
}

/// `JSON.stringify(v)` text with JS semantics (undefined props drop, non-finite
/// numbers -> null, JS number formatting). Errors on BigInt markers.
fn js_stringify_text(v: &Value) -> Result<String, String> {
    fn go(v: &Value, out: &mut String) -> Result<(), String> {
        match v {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_finite() {
                    out.push_str(&js_values::js::number_to_string(f));
                } else {
                    out.push_str("null");
                }
            }
            Value::String(s) => {
                out.push_str(&serde_json::to_string(s).unwrap_or_default());
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if is_undef(x) {
                        out.push_str("null");
                    } else {
                        go(x, out)?;
                    }
                }
                out.push(']');
            }
            Value::Object(o) => {
                if o.len() == 1 {
                    if let Some(x) = js_values::js::as_number(v) {
                        if x.is_finite() {
                            out.push_str(&js_values::js::number_to_string(x));
                        } else {
                            out.push_str("null");
                        }
                        return Ok(());
                    }
                    if let Some(u) = js_values::js::string_units(v) {
                        out.push_str(
                            &serde_json::to_string(&String::from_utf16_lossy(&u))
                                .unwrap_or_default(),
                        );
                        return Ok(());
                    }
                    if o.contains_key("$bigint") {
                        return Err("TypeError: Do not know how to serialize a BigInt".to_string());
                    }
                    if o.contains_key("$map") || o.contains_key("$set") {
                        out.push_str("{}");
                        return Ok(());
                    }
                    if let Some(d) = o.get("$date") {
                        match d.as_str() {
                            Some("Invalid") | None => out.push_str("null"),
                            Some(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
                        }
                        return Ok(());
                    }
                    if let Some(b) = o.get("$buffer")
                        && let Some(data) = b.as_array()
                    {
                        out.push_str("{\"type\":\"Buffer\",\"data\":");
                        let mut inner = String::new();
                        go(&Value::Array(data.clone()), &mut inner)?;
                        out.push_str(&inner);
                        out.push('}');
                        return Ok(());
                    }
                    if let Some(b) = o.get("$bytes")
                        && let Some(data) = b.as_array()
                    {
                        out.push('{');
                        for (i, (k, x)) in data
                            .iter()
                            .enumerate()
                            .map(|(i, x)| (i.to_string(), x))
                            .enumerate()
                        {
                            let _ = k;
                            if i > 0 {
                                out.push(',');
                            }
                            out.push_str(
                                &serde_json::to_string(&i.to_string()).unwrap_or_default(),
                            );
                            out.push(':');
                            go(x, out)?;
                        }
                        out.push('}');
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
                    go(val, out)?;
                }
                out.push('}');
            }
        }
        Ok(())
    }
    let mut out = String::new();
    go(v, &mut out)?;
    Ok(out)
}

/// `text()` from kiroConversation.js: string passthrough, nullish -> "",
/// otherwise JSON.stringify with String() fallback.
fn kiro_text(value: &Value) -> Result<String, String> {
    if let Some(s) = js_str(value) {
        return Ok(s);
    }
    if is_nullish(value) {
        return Ok(String::new());
    }
    match js_stringify_text(value) {
        Ok(s) => Ok(s),
        Err(_) => Ok(js_to_string(value)),
    }
}

/// `[...str]` code-point iteration then `.slice(0, limit)` — limit counts code points.
fn trim_code_points(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

/// `base.slice(0, n)` — UTF-16 code units, may split a surrogate pair (lossy here).
fn utf16_slice(s: &str, n: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let end = n.min(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// `str.replace(/[^a-zA-Z0-9_-]/g, "")`.
fn sanitize_tool_id(id: &str) -> String {
    RE_NON_TOOL_NAME.replace_all(id, "").into_owned()
}

/// Set a property on an object value; primitives throw (strict-mode assignment),
/// arrays cannot carry expandos over the wire.
fn set_prop(obj: &mut Value, key: &str, val: Value) -> Result<(), String> {
    match obj {
        Value::Object(m) => {
            m.insert(key.to_string(), val);
            Ok(())
        }
        Value::Array(_) => Err(format!(
            "TypeError: cannot set expando '{}' on array over the bridge",
            key
        )),
        Value::Null => Err("TypeError: Cannot set properties of null".to_string()),
        _ if is_undef(obj) => Err("TypeError: Cannot set properties of undefined".to_string()),
        Value::Number(_) | Value::Bool(_) | Value::String(_) => Err(format!(
            "TypeError: Cannot create property '{}' on {}",
            key,
            match obj {
                Value::Number(_) => "number",
                Value::Bool(_) => "boolean",
                _ => "string",
            }
        )),
    }
}

/// `delete obj.key` — deleting a missing property is a no-op even on primitives.
fn del_prop(obj: &mut Value, key: &str) {
    if let Value::Object(m) = obj {
        m.shift_remove(key);
    }
}

/// Object destructuring parameter: null/undefined throw a TypeError. `null_desc`
/// is the V8 source rendering — 'object null' without a default, the
/// '(intermediate value)…' form with `= {}`.
fn destructure<'a>(v: &'a Value, prop_name: &str, null_desc: &str) -> Result<&'a Value, String> {
    if v.is_null() {
        return Err(format!(
            "TypeError: Cannot destructure property '{}' of '{}' as it is null.",
            prop_name, null_desc
        ));
    }
    if is_undef(v) {
        return Err(format!(
            "TypeError: Cannot destructure property '{}' of 'undefined' as it is undefined.",
            prop_name
        ));
    }
    Ok(v)
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    prop(v, key)
}

// ---------------------------------------------------------------------------
// finishReason.js / image.js / json.js / reasoning.js
// ---------------------------------------------------------------------------
//
// `buildChunk` is intentionally NOT ported: the returned chunk embeds the
// caller's `delta` object by reference, and callers mutate that object after
// emitting (claude-to-openai.js appends tool-call argument JSON). Object
// identity cannot cross the N-API bridge, so it stays in JS (not-wired).

/// Port of `toOpenAIFinish` (`open-sse/translator/concerns/finishReason.js:6`).
pub fn to_open_ai_finish(
    reason: serde_json::Value,
    format: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let fmt = js_str(&format);
    let reason_str = js_str(&reason);
    let out = match fmt.as_deref() {
        Some("claude") => match reason_str.as_deref() {
            Some("end_turn") | Some("stop_sequence") => "stop",
            Some("max_tokens") => "length",
            Some("tool_use") => "tool_calls",
            Some("refusal") => "content_filter",
            _ => "stop",
        },
        Some("commandcode") => match reason_str.as_deref() {
            Some("stop") => "stop",
            Some("length") => "length",
            Some("tool-calls") | Some("tool_use") => "tool_calls",
            Some("content-filter") => "content_filter",
            Some("error") => "stop",
            _ => {
                return Ok(if js_truthy(&reason) {
                    reason
                } else {
                    json!("stop")
                });
            }
        },
        Some("gemini") => {
            let up = js_to_string(&reason).to_uppercase();
            match up.as_str() {
                "STOP" => "stop",
                "MAX_TOKENS" => "length",
                "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" => "content_filter",
                _ => "stop",
            }
        }
        Some("kiro") | Some("ollama") => match reason_str.as_deref() {
            Some("tool_calls") | Some("tool_use") => "tool_calls",
            Some("length") | Some("max_tokens") => "length",
            _ => "stop",
        },
        _ => {
            return Ok(if js_truthy(&reason) {
                reason
            } else {
                json!("stop")
            });
        }
    };
    Ok(json!(out))
}

/// Port of `fromOpenAIFinish` (`open-sse/translator/concerns/finishReason.js:55`).
pub fn from_open_ai_finish(
    reason: serde_json::Value,
    format: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if js_str(&format).as_deref() == Some("claude") {
        let out = match js_str(&reason).as_deref() {
            Some("stop") => "end_turn",
            Some("length") => "max_tokens",
            Some("tool_calls") => "tool_use",
            Some("content_filter") => "refusal",
            _ => "end_turn",
        };
        return Ok(json!(out));
    }
    Ok(reason)
}

/// Port of `encodeDataUri` (`open-sse/translator/concerns/image.js:2`).
pub fn encode_data_uri(
    mime_type: serde_json::Value,
    base64: serde_json::Value,
) -> Result<serde_json::Value, String> {
    Ok(json!(format!(
        "data:{};base64,{}",
        js_to_string(&mime_type),
        js_to_string(&base64)
    )))
}

/// Port of `parseDataUri` (`open-sse/translator/concerns/image.js:9`).
pub fn parse_data_uri(url: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(s) = js_str(&url) else {
        return Ok(Value::Null);
    };
    match RE_DATA_URI.captures(&s) {
        Some(c) => Ok(json!({ "mimeType": c[1].to_string(), "base64": c[2].to_string() })),
        None => Ok(Value::Null),
    }
}

/// Port of `safeParseJSON` (`open-sse/translator/concerns/json.js:2`).
pub fn safe_parse_json(
    str: serde_json::Value,
    fallback: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let Some(text) = js_str(&str) else {
        return Ok(str);
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => Ok(v),
        Err(_) => {
            // JSON.parse accepts f64-overflow number literals ("1e999" -> Infinity).
            let t = js_trim(&text);
            if is_json_number_literal(t)
                && let Ok(n) = t.parse::<f64>()
            {
                return Ok(js_values::js::number(n));
            }
            Ok(fallback)
        }
    }
}

/// JSON number literal check (the only input JSON.parse accepts that serde rejects).
fn is_json_number_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && b[i] == b'-' {
        i += 1;
    }
    if i >= b.len() {
        return false;
    }
    if b[i] == b'0' {
        i += 1;
    } else if b[i].is_ascii_digit() {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return false;
        }
    }
    i == b.len()
}

/// Port of `reasoningDelta` (`open-sse/translator/concerns/reasoning.js:4`).
pub fn reasoning_delta(
    text: serde_json::Value,
    with_role: Option<bool>,
) -> Result<serde_json::Value, String> {
    if with_role.unwrap_or(false) {
        Ok(json!({ "role": "assistant", "reasoning_content": text }))
    } else {
        Ok(json!({ "reasoning_content": text }))
    }
}

/// Port of `liftReasoningAliases` (`open-sse/translator/concerns/reasoning.js:17`).
pub fn lift_reasoning_aliases(delta: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&delta) || !matches!(delta, Value::Object(_)) {
        return Ok(delta);
    }
    if let Some(rc) = prop(&delta, "reasoning_content")
        && js_str(rc).is_some_and(|s| !s.is_empty())
    {
        return Ok(delta);
    }
    let text = extract_reasoning_text_inner(&delta);
    if text.is_empty() {
        return Ok(delta);
    }
    let mut out = delta;
    if let Value::Object(m) = &mut out {
        m.insert("reasoning_content".to_string(), Value::String(text));
    }
    Ok(out)
}

fn extract_reasoning_text_inner(delta: &Value) -> String {
    if let Some(rc) = prop(delta, "reasoning_content")
        && let Some(s) = js_str(rc)
        && !s.is_empty()
    {
        return s;
    }
    if let Some(r) = prop(delta, "reasoning")
        && let Some(s) = js_str(r)
        && !s.is_empty()
    {
        return s;
    }
    if let Some(details) = prop(delta, "reasoning_details")
        && let Value::Array(items) = details
    {
        return items
            .iter()
            .map(|d| {
                if let Some(s) = js_str(d) {
                    s
                } else {
                    let t = prop(d, "text").and_then(|x| {
                        if js_truthy(x) {
                            Some(js_to_string(x))
                        } else {
                            None
                        }
                    });
                    if let Some(s) = t {
                        return s;
                    }
                    prop(d, "content")
                        .filter(|x| js_truthy(x))
                        .map(js_to_string)
                        .unwrap_or_default()
                }
            })
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

/// Port of `extractReasoningText` (`open-sse/translator/concerns/reasoning.js:29`).
pub fn extract_reasoning_text(delta: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&delta) || !matches!(delta, Value::Object(_)) {
        return Ok(json!(""));
    }
    Ok(json!(extract_reasoning_text_inner(&delta)))
}

// ---------------------------------------------------------------------------
// thinking.js / thinkingUnified.js (pure reads only)
// ---------------------------------------------------------------------------

fn level_to_budget(level: &str) -> Option<f64> {
    Some(match level {
        "none" => 0.0,
        "minimal" => 512.0,
        "low" => 1024.0,
        "medium" => 8192.0,
        "high" => 24576.0,
        "xhigh" => 32768.0,
        "max" => 128000.0,
        _ => return None,
    })
}

/// Port of `effortToBudget` (`open-sse/translator/concerns/thinking.js:21`).
pub fn effort_to_budget(effort: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&effort) {
        return Ok(js_values::js::undefined());
    }
    let key = js_to_string(&effort).to_lowercase();
    Ok(match level_to_budget(&key) {
        Some(b) => js_values::js::number(b),
        None => js_values::js::undefined(),
    })
}

/// Port of `effortToThinkingLevel` (`open-sse/translator/concerns/thinking.js:28`).
pub fn effort_to_thinking_level(effort: serde_json::Value) -> Result<serde_json::Value, String> {
    let e = js_trim(&js_to_string(&effort).to_lowercase()).to_string();
    let out = if e == "none" || e == "off" {
        "minimal"
    } else if e == "xhigh" || e == "max" {
        "high"
    } else {
        e.as_str()
    };
    Ok(json!(out))
}

/// Port of `budgetToLevel` (`open-sse/translator/concerns/thinking.js:39`).
pub fn budget_to_level(budget: serde_json::Value) -> Result<serde_json::Value, String> {
    let b = js_to_number(&budget);
    if !js_truthy_num(b) || b <= 0.0 {
        return Ok(Value::Null);
    }
    let level = if b <= 768.0 {
        "minimal"
    } else if b <= 4096.0 {
        "low"
    } else if b <= 16384.0 {
        "medium"
    } else if b <= 28672.0 {
        "high"
    } else if b <= 80384.0 {
        "xhigh"
    } else {
        "max"
    };
    Ok(json!(level))
}

fn js_truthy_num(f: f64) -> bool {
    f != 0.0 && !f.is_nan()
}

/// Names inherited from `Object.prototype` — `LEVEL_TO_BUDGET[name]` is defined
/// for them even though they are not own keys.
fn is_object_proto_member(name: &str) -> bool {
    matches!(
        name,
        "constructor"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
    )
}

/// Port of `budgetToEffort` (`open-sse/translator/concerns/thinking.js:51`).
pub fn budget_to_effort(budget: serde_json::Value) -> Result<serde_json::Value, String> {
    // `!budget || budget <= 0` uses raw truthiness then numeric coercion.
    if !js_truthy(&budget) || js_to_number(&budget) <= 0.0 {
        return Ok(Value::Null);
    }
    let b = js_to_number(&budget);
    let out = if b <= 2048.0 {
        "low"
    } else if b <= 16384.0 {
        "medium"
    } else {
        "high"
    };
    Ok(json!(out))
}

/// Port of `stripThinkingSuffix` (`open-sse/translator/concerns/thinkingUnified.js:26`).
pub fn strip_thinking_suffix(model: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(s) = js_str(&model) else {
        return Ok(model);
    };
    match RE_MODEL_PAREN.captures(&s) {
        Some(c) => Ok(json!(js_trim(&c[1]).to_string())),
        None => Ok(model),
    }
}

/// Port of `parseSuffix` (`open-sse/translator/concerns/thinkingUnified.js:34`).
pub fn parse_suffix(model: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(s) = js_str(&model) else {
        return Ok(json!({ "cleanModel": model, "override": Value::Null }));
    };
    let Some(c) = RE_SUFFIX_VALUE.captures(&s) else {
        return Ok(json!({ "cleanModel": model, "override": Value::Null }));
    };
    let clean_model = js_trim(&c[1]).to_string();
    let raw = js_trim(&c[2]).to_lowercase();
    let override_v = if raw == "none" || raw == "off" {
        json!({ "mode": "none" })
    } else if raw == "auto" {
        json!({ "mode": "auto" })
    } else if raw == "ultra" {
        json!({ "mode": "level", "level": raw })
    } else if RE_DIGITS.is_match(&raw) {
        json!({ "mode": "budget", "budget": js_values::js::number(raw.parse::<f64>().unwrap_or(f64::NAN)) })
    } else if level_to_budget(&raw).is_some() || is_object_proto_member(&raw) {
        // `LEVEL_TO_BUDGET[raw] !== undefined` — inherited Object.prototype
        // members ("__proto__", "constructor", ...) also satisfy the check.
        json!({ "mode": "level", "level": raw })
    } else {
        Value::Null
    };
    Ok(json!({ "cleanModel": clean_model, "override": override_v }))
}

fn openai_thinking_display(body: &Value) -> Option<&'static str> {
    if let Some(r) = prop(body, "reasoning")
        && matches!(r, Value::Object(_))
    {
        if let Some(summary) = prop(r, "summary").and_then(js_str)
            && !summary.is_empty()
            && summary != "none"
        {
            return Some("summarized");
        }
        return None;
    }
    if let Some(e) = prop(body, "reasoning_effort")
        && js_str(e).is_some()
    {
        return Some("summarized");
    }
    None
}

/// Port of `extractThinking` (`open-sse/translator/concerns/thinkingUnified.js:50`).
pub fn extract_thinking(body: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&body) || !matches!(body, Value::Object(_)) {
        return Ok(Value::Null);
    }
    Ok(extract_thinking_inner(&body).unwrap_or(Value::Null))
}

fn extract_thinking_inner(body: &Value) -> Option<Value> {
    // Claude output_config.effort
    if let Some(oc) = prop(body, "output_config").and_then(|o| prop(o, "effort"))
        && let Some(s) = js_str(oc)
        && !s.is_empty()
    {
        let e = s.to_lowercase();
        return Some(if e == "none" || e == "off" {
            json!({ "mode": "none" })
        } else if e == "auto" {
            json!({ "mode": "auto" })
        } else {
            json!({ "mode": "level", "level": e })
        });
    }
    // OpenAI chat / Responses shape: reasoning_effort ?? reasoning.effort
    let effort = prop_nn(body, "reasoning_effort").cloned().or_else(|| {
        let r = prop(body, "reasoning")?;
        if matches!(r, Value::Object(_)) {
            prop_nn(r, "effort").cloned()
        } else {
            None
        }
    });
    // `typeof body.reasoning === "object"` includes null -> ?.effort -> undefined.
    if effort.is_none()
        && let Some(r) = prop(body, "reasoning")
        && (r.is_null() || matches!(r, Value::Object(_)))
    {
        // covered above via prop_nn; nothing else to do
    }
    if let Some(eff) = effort
        && let Some(s) = js_str(&eff)
        && !s.is_empty()
    {
        let e = s.to_lowercase();
        return Some(if e == "none" || e == "off" {
            json!({ "mode": "none" })
        } else if e == "auto" {
            json!({ "mode": "auto" })
        } else {
            json!({ "mode": "level", "level": e })
        });
    }
    // Claude shape
    if let Some(t) = prop(body, "thinking")
        && matches!(t, Value::Object(_))
    {
        let ty = prop(t, "type").and_then(js_str);
        match ty.as_deref() {
            Some("disabled") => return Some(json!({ "mode": "none" })),
            Some("adaptive") | Some("enabled") => {
                let budget = prop(t, "budget_tokens")
                    .map(js_to_number)
                    .unwrap_or(f64::NAN);
                return Some(if budget.is_finite() && budget > 0.0 {
                    json!({ "mode": "budget", "budget": budget })
                } else {
                    json!({ "mode": "auto" })
                });
            }
            _ => {}
        }
    }
    // Gemini shape: thinkingConfig || generationConfig.thinkingConfig ||
    // request.generationConfig.thinkingConfig — `||` picks the first TRUTHY
    // candidate; falsy entries fall through.
    let tc = [
        prop(body, "thinkingConfig"),
        prop(body, "generationConfig").and_then(|g| prop(g, "thinkingConfig")),
        prop(body, "request")
            .and_then(|r| prop(r, "generationConfig"))
            .and_then(|g| prop(g, "thinkingConfig")),
    ]
    .into_iter()
    .flatten()
    .find(|v| js_truthy(v))
    .cloned();
    if let Some(tc) = tc
        && matches!(tc, Value::Object(_))
    {
        if let Some(tl) = prop(&tc, "thinkingLevel").and_then(js_str) {
            return Some(json!({ "mode": "level", "level": tl.to_lowercase() }));
        }
        let tb = prop(&tc, "thinkingBudget")
            .map(js_to_number)
            .unwrap_or(f64::NAN);
        if tb.is_finite() {
            return Some(if tb == 0.0 {
                json!({ "mode": "none" })
            } else if tb < 0.0 {
                json!({ "mode": "auto" })
            } else {
                json!({ "mode": "budget", "budget": tb })
            });
        }
    }
    // Qwen shape
    if let Some(et) = prop(body, "enable_thinking") {
        if js_strict_eq(et, &json!(false)) {
            return Some(json!({ "mode": "none" }));
        }
        if js_strict_eq(et, &json!(true)) {
            let tb = prop(body, "thinking_budget")
                .map(js_to_number)
                .unwrap_or(f64::NAN);
            return Some(if tb.is_finite() && tb > 0.0 {
                json!({ "mode": "budget", "budget": tb })
            } else {
                json!({ "mode": "auto" })
            });
        }
    }
    None
}

/// Port of `captureThinking` (`open-sse/translator/concerns/thinkingUnified.js:109`).
pub fn capture_thinking(body: serde_json::Value) -> Result<serde_json::Value, String> {
    let cfg = extract_thinking_inner(&body);
    let Some(cfg) = cfg else {
        return Ok(Value::Null);
    };
    let mode_none = prop(&cfg, "mode")
        .and_then(js_str)
        .is_some_and(|m| m == "none");
    if !js_truthy(&cfg) || mode_none {
        return Ok(cfg);
    }
    match openai_thinking_display(&body) {
        Some(d) => {
            let mut out = cfg;
            if let Value::Object(m) = &mut out {
                m.insert("display".to_string(), json!(d));
            }
            Ok(out)
        }
        None => Ok(cfg),
    }
}

// ---------------------------------------------------------------------------
// toolCall.js (pure reads/generators only)
// ---------------------------------------------------------------------------

/// Port of `generateToolCallId` (`open-sse/translator/concerns/toolCall.js:14`).
pub fn generate_tool_call_id(
    msg_index: Option<f64>,
    tc_index: Option<f64>,
    tool_name: Option<String>,
) -> Result<serde_json::Value, String> {
    let name = match tool_name.as_deref() {
        Some(t) if !t.is_empty() => format!("_{}", RE_NON_TOOL_NAME.replace_all(t, "")),
        _ => String::new(),
    };
    Ok(json!(format!(
        "call_msg{}_tc{}{}",
        js_values::js::number_to_string(msg_index.unwrap_or(0.0)),
        js_values::js::number_to_string(tc_index.unwrap_or(0.0)),
        name
    )))
}

/// Port of `getToolCallIds` (`open-sse/translator/concerns/toolCall.js:77`).
pub fn get_tool_call_ids(msg: serde_json::Value) -> Result<serde_json::Value, String> {
    // `msg.role` — null/undefined throw before the comparison.
    if msg.is_null() || is_undef(&msg) {
        return Err(format!(
            "TypeError: Cannot read properties of {} (reading 'role')",
            if msg.is_null() { "null" } else { "undefined" }
        ));
    }
    let is_assistant = matches!(msg, Value::Object(_))
        && prop(&msg, "role").and_then(js_str).as_deref() == Some("assistant");
    if !is_assistant {
        return Ok(json!([]));
    }
    let mut ids = Vec::new();
    if let Some(tcs) = prop(&msg, "tool_calls")
        && let Value::Array(items) = tcs
    {
        for tc in items {
            if let Some(id) = prop(tc, "id")
                && js_truthy(id)
            {
                ids.push(id.clone());
            }
        }
    }
    if let Some(content) = prop(&msg, "content")
        && let Value::Array(items) = content
    {
        for block in items {
            let is_tool_use = prop(block, "type")
                .and_then(js_str)
                .is_some_and(|t| t == "tool_use");
            if is_tool_use
                && let Some(id) = prop(block, "id")
                && js_truthy(id)
            {
                ids.push(id.clone());
            }
        }
    }
    Ok(Value::Array(ids))
}

/// Port of `hasToolResults` (`open-sse/translator/concerns/toolCall.js:102`).
pub fn has_tool_results(
    msg: serde_json::Value,
    tool_call_ids: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&msg) {
        return Ok(json!(false));
    }
    // `!toolCallIds.length` — null/undefined throw on .length access.
    if is_nullish(&tool_call_ids) {
        let name = if is_undef(&tool_call_ids) {
            "undefined"
        } else {
            "null"
        };
        return Err(format!(
            "TypeError: Cannot read properties of {name} (reading 'length')"
        ));
    }
    enum Ids {
        Arr(Vec<Value>),
        Str(String),
        // Object with truthy `.length`: `.includes` is only invoked inside the
        // role branches below, so the TypeError must be deferred to call time.
        Other,
    }
    let ids = match &tool_call_ids {
        Value::Array(a) => Ids::Arr(a.clone()),
        Value::String(_) => Ids::Str(js_str(&tool_call_ids).unwrap_or_default()),
        Value::Object(_) => match prop(&tool_call_ids, "length") {
            Some(l) if js_truthy(l) => Ids::Other,
            _ => return Ok(json!(false)),
        },
        // number/bool/etc: `.length` is undefined → falsy → false.
        _ => return Ok(json!(false)),
    };
    // `!toolCallIds.length` — empty array/string is falsy.
    let empty = match &ids {
        Ids::Arr(a) => a.is_empty(),
        Ids::Str(s) => s.is_empty(),
        Ids::Other => false,
    };
    if empty {
        return Ok(json!(false));
    }
    // `toolCallIds.includes(x)`: Array → SameValueZero; String → ToString +
    // substring; anything else reaching here lacks `.includes` → TypeError.
    let includes = |needle: &Value| -> Result<bool, String> {
        Ok(match &ids {
            Ids::Arr(a) => vec_contains(a, needle),
            Ids::Str(s) => s.contains(&js_to_string(needle)),
            Ids::Other => {
                return Err("TypeError: toolCallIds.includes is not a function".to_string());
            }
        })
    };
    let role = prop(&msg, "role").and_then(js_str);
    // OpenAI format: role === "tool" && tool_call_id (truthy) → includes result.
    if role.as_deref() == Some("tool")
        && let Some(tcid) = prop(&msg, "tool_call_id")
        && js_truthy(tcid)
    {
        return includes(tcid).map(|b| json!(b));
    }
    // Claude format: role === "user" && Array.isArray(content) → tool_result blocks.
    if role.as_deref() == Some("user")
        && let Some(Value::Array(blocks)) = prop(&msg, "content")
    {
        for b in blocks {
            // `block.type` on null/undefined throws in JS.
            if is_nullish(b) {
                let name = if is_undef(b) { "undefined" } else { "null" };
                return Err(format!(
                    "TypeError: Cannot read properties of {name} (reading 'type')"
                ));
            }
            let is_tr = prop(b, "type")
                .and_then(js_str)
                .is_some_and(|t| t == "tool_result");
            if is_tr {
                // `block.tool_use_id` may be absent → JS passes `undefined`.
                let tuid = prop(b, "tool_use_id")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if includes(&tuid)? {
                    return Ok(json!(true));
                }
            }
        }
    }
    Ok(json!(false))
}

/// `{ ...tool, type: "custom" }` spread semantics for `defaultClaudeToolType`.
fn js_spread(v: &Value) -> Result<Value, String> {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m {
                out.insert(k.clone(), x.clone());
            }
            Ok(Value::Object(out))
        }
        Value::Array(a) => {
            let mut out = Map::new();
            for (i, x) in a.iter().enumerate() {
                out.insert(i.to_string(), x.clone());
            }
            Ok(Value::Object(out))
        }
        Value::String(s) => {
            let mut out = Map::new();
            for (i, u) in s.encode_utf16().enumerate() {
                out.insert(i.to_string(), Value::String(String::from_utf16_lossy(&[u])));
            }
            Ok(Value::Object(out))
        }
        _ => Ok(json!({})),
    }
}

/// Port of `defaultClaudeToolType` (`open-sse/translator/concerns/toolCall.js:165`).
pub fn default_claude_tool_type(tools: serde_json::Value) -> Result<serde_json::Value, String> {
    let Value::Array(items) = &tools else {
        return Ok(tools);
    };
    let mut out = Vec::with_capacity(items.len());
    for tool in items {
        let has_type = prop(tool, "type").is_some_and(js_truthy);
        if has_type {
            out.push(tool.clone());
        } else {
            let mut spread = js_spread(tool)?;
            set_prop(&mut spread, "type", json!("custom"))?;
            out.push(spread);
        }
    }
    Ok(Value::Array(out))
}

/// ToPropertyKey for `PROVIDERS[provider]` lookup.
fn to_property_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Port of `shouldDefaultClaudeToolType` (`open-sse/translator/concerns/toolCall.js:175`).
pub fn should_default_claude_tool_type(
    provider: serde_json::Value,
    final_format: serde_json::Value,
    tools: serde_json::Value,
    providers: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if js_str(&final_format).as_deref() != Some("claude") {
        return Ok(json!(false));
    }
    if !matches!(tools, Value::Array(_)) {
        return Ok(json!(false));
    }
    let key = to_property_key(&provider);
    let entry = prop(&providers, &key);
    let quirk = entry
        .and_then(|e| prop(e, "quirks"))
        .and_then(|q| prop(q, "requireClaudeToolType"));
    Ok(json!(quirk.is_some_and(|q| js_strict_eq(q, &json!(true)))))
}

// ---------------------------------------------------------------------------
// usage.js
// ---------------------------------------------------------------------------

/// Port of `buildUsage` (`open-sse/translator/concerns/usage.js:3`).
pub fn build_usage(arg0: serde_json::Value) -> Result<serde_json::Value, String> {
    let src = destructure(&arg0, "promptTokens", "object null")?;
    let get_num = |name: &str, default: f64| -> f64 {
        match obj_get(src, name) {
            None => default,
            Some(v) if is_undef(v) => default,
            Some(v) => js_to_number(v),
        }
    };
    // `cachedTokens > 0` style checks use numeric coercion on the raw value.
    let cached = get_num("cachedTokens", 0.0);
    let cache_create = get_num("cacheCreationTokens", 0.0);
    let reasoning = get_num("reasoningTokens", 0.0);
    let prompt_tokens = obj_get(src, "promptTokens")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let completion_tokens = obj_get(src, "completionTokens")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let total_tokens = obj_get(src, "totalTokens")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let mut usage = Map::new();
    usage.insert("prompt_tokens".to_string(), prompt_tokens);
    usage.insert("completion_tokens".to_string(), completion_tokens);
    usage.insert("total_tokens".to_string(), total_tokens);
    if cached > 0.0 || cache_create > 0.0 {
        let mut details = Map::new();
        if cached > 0.0 {
            details.insert(
                "cached_tokens".to_string(),
                obj_get(src, "cachedTokens")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined),
            );
        }
        if cache_create > 0.0 {
            details.insert(
                "cache_creation_tokens".to_string(),
                obj_get(src, "cacheCreationTokens")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined),
            );
        }
        usage.insert("prompt_tokens_details".to_string(), Value::Object(details));
    }
    if reasoning > 0.0 {
        usage.insert(
            "completion_tokens_details".to_string(),
            json!({ "reasoning_tokens": obj_get(src, "reasoningTokens").cloned().unwrap_or_else(js_values::js::undefined) }),
        );
    }
    Ok(Value::Object(usage))
}

/// `n(v)` from usage.js: typeof number passthrough, else 0. `$num` markers are numbers.
fn usage_n(v: Option<&Value>) -> f64 {
    match v {
        Some(x) => js_values::js::as_number(x).unwrap_or(0.0),
        None => 0.0,
    }
}

fn usage_extract(kind: &str, raw: &Value) -> Option<Value> {
    match kind {
        "claude" => {
            let input = usage_n(prop(raw, "input_tokens"));
            let output = usage_n(prop(raw, "output_tokens"));
            let cache_read = usage_n(prop(raw, "cache_read_input_tokens"));
            let cache_create = usage_n(prop(raw, "cache_creation_input_tokens"));
            let prompt = input + cache_read + cache_create;
            Some(json!({
                "promptTokens": prompt, "completionTokens": output,
                "totalTokens": prompt + output,
                "cachedTokens": cache_read, "cacheCreationTokens": cache_create,
            }))
        }
        "gemini" => {
            let cached = usage_n(prop(raw, "cachedContentTokenCount"));
            let prompt = usage_n(prop(raw, "promptTokenCount"));
            let thoughts = usage_n(prop(raw, "thoughtsTokenCount"));
            let total = usage_n(prop(raw, "totalTokenCount"));
            let mut candidates = usage_n(prop(raw, "candidatesTokenCount"));
            if candidates == 0.0 && total > 0.0 {
                candidates = total - prompt - thoughts;
                if candidates < 0.0 {
                    candidates = 0.0;
                }
            }
            Some(json!({
                "promptTokens": prompt, "completionTokens": candidates + thoughts,
                "totalTokens": total, "cachedTokens": cached, "reasoningTokens": thoughts,
            }))
        }
        "kiro" => {
            let input = usage_n(prop(raw, "inputTokens"));
            let output = usage_n(prop(raw, "outputTokens"));
            // `n(a) || n(b) || n(c)`: first truthy number (0 and NaN are falsy).
            let pick = |xs: [f64; 3]| -> f64 {
                for x in xs {
                    if js_truthy_num(x) {
                        return x;
                    }
                }
                xs[2]
            };
            let cached = pick([
                usage_n(prop(raw, "cache_read_input_tokens")),
                usage_n(prop(raw, "cachedTokens")),
                usage_n(prop(raw, "cached_tokens")),
            ]);
            let cache_create = usage_n(prop(raw, "cache_creation_input_tokens"));
            let mut out = json!({
                "promptTokens": input, "completionTokens": output,
                "totalTokens": input + output,
            });
            if cached > 0.0 {
                out["cachedTokens"] = json!(cached);
            }
            if cache_create > 0.0 {
                out["cacheCreationTokens"] = json!(cache_create);
            }
            Some(out)
        }
        "ollama" => {
            let input = usage_n(prop(raw, "prompt_eval_count"));
            let output = usage_n(prop(raw, "eval_count"));
            let cached = usage_n(prop(raw, "prompt_eval_cached_count"));
            Some(json!({
                "promptTokens": input, "completionTokens": output,
                "totalTokens": input + output, "cachedTokens": cached,
            }))
        }
        "commandcode" => {
            let input = usage_n(prop(raw, "inputTokens"));
            let output = usage_n(prop(raw, "outputTokens"));
            let total = match prop(raw, "totalTokens").and_then(js_values::js::as_number) {
                Some(t) => t,
                None => input + output,
            };
            let details = prop(raw, "inputTokenDetails");
            let cached = usage_n(details.and_then(|d| prop(d, "cacheReadTokens")));
            let cache_create = usage_n(details.and_then(|d| prop(d, "cacheWriteTokens")));
            Some(json!({
                "promptTokens": input, "completionTokens": output,
                "totalTokens": total, "cachedTokens": cached,
                "cacheCreationTokens": cache_create,
            }))
        }
        _ => None,
    }
}

/// Port of `toOpenAIUsage` (`open-sse/translator/concerns/usage.js:71`).
pub fn to_open_ai_usage(
    raw: serde_json::Value,
    kind: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `!raw || typeof raw !== "object"` -> null. Arrays count as objects.
    if !js_truthy(&raw) || !matches!(raw, Value::Object(_) | Value::Array(_)) {
        return Ok(Value::Null);
    }
    // USAGE_EXTRACTORS[kind]: own keys, then Object.prototype members behave
    // as the source's plain object literal would.
    let key = to_property_key(&kind);
    let extract = usage_extract(&key, &raw);
    // Proto-member kinds ("toString", "constructor", ...) would be callable in
    // JS; emulate the reachable outcomes.
    let args = match extract {
        Some(a) => a,
        None => {
            match key.as_str() {
                "toString" => {
                    // Object.prototype.toString.call(undefined) -> "[object Undefined]"
                    return build_usage(json!("[object Undefined]"));
                }
                "constructor" => {
                    // Object(raw): object->itself, string->String wrapper, etc.
                    let wrapped = match &raw {
                        Value::Object(_) | Value::Array(_) => raw.clone(),
                        Value::String(s) => json!({ "0": s }),
                        Value::Number(n) => json!({ "0": n }),
                        Value::Bool(b) => json!({ "0": b }),
                        _ => json!({}),
                    };
                    return build_usage(wrapped);
                }
                "valueOf"
                | "hasOwnProperty"
                | "isPrototypeOf"
                | "propertyIsEnumerable"
                | "toLocaleString"
                | "__defineGetter__"
                | "__defineSetter__"
                | "__lookupGetter__"
                | "__lookupSetter__" => {
                    return Err("TypeError: Cannot convert undefined or null to object".to_string());
                }
                "__proto__" => {
                    return Err("TypeError: extract is not a function".to_string());
                }
                _ => return Ok(Value::Null),
            }
        }
    };
    build_usage(args)
}

// ---------------------------------------------------------------------------
// message.js / kiroConversation.js
// ---------------------------------------------------------------------------

/// `v[i]` element access: arrays index, strings index by UTF-16 unit, objects
/// read the numeric-string key, everything else yields undefined.
fn js_index(v: &Value, i: usize) -> Value {
    match v {
        Value::Array(a) => a.get(i).cloned().unwrap_or_else(js_values::js::undefined),
        Value::String(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            match units.get(i) {
                Some(&u) => js_values::js::utf16_string(&[u]),
                None => js_values::js::undefined(),
            }
        }
        Value::Object(m) => m
            .get(&i.to_string())
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
        _ => js_values::js::undefined(),
    }
}

/// Port of `collapseTextParts` (`open-sse/translator/concerns/message.js:5`).
pub fn collapse_text_parts(
    parts: serde_json::Value,
    opts: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `opts = {}` defaults only on undefined.
    let opts = if is_undef(&opts) { json!({}) } else { opts };
    // `parts.length` — null/undefined throw before anything else.
    if parts.is_null() || is_undef(&parts) {
        return Err(format!(
            "TypeError: Cannot read properties of {} (reading 'length')",
            if parts.is_null() { "null" } else { "undefined" }
        ));
    }
    let len_val = match &parts {
        Value::Array(a) => json!(a.len()),
        Value::String(s) => json!(s.encode_utf16().count()),
        Value::Object(m) => m
            .get("length")
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
        _ => js_values::js::undefined(),
    };
    if !js_strict_eq(&len_val, &json!(1)) {
        return Ok(parts);
    }
    let part = js_index(&parts, 0);
    // `parts[0].type` — a null/undefined element throws.
    if part.is_null() || is_undef(&part) {
        return Err(format!(
            "TypeError: Cannot read properties of {} (reading 'type')",
            if part.is_null() { "null" } else { "undefined" }
        ));
    }
    let is_text = prop(&part, "type").and_then(js_str).as_deref() == Some("text");
    if !is_text {
        return Ok(parts);
    }
    // `opts.preserveCacheControl` — read only now; null throws.
    if opts.is_null() {
        return Err(
            "TypeError: Cannot read properties of null (reading 'preserveCacheControl')"
                .to_string(),
        );
    }
    if prop(&opts, "preserveCacheControl").is_some_and(js_truthy)
        && prop(&part, "cache_control").is_some_and(js_truthy)
    {
        return Ok(parts);
    }
    Ok(prop(&part, "text")
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// Port of `kiroEmptyUserContent` (`open-sse/translator/concerns/kiroConversation.js:19`).
pub fn kiro_empty_user_content(
    has_tool_results: serde_json::Value,
) -> Result<serde_json::Value, String> {
    Ok(json!(if js_truthy(&has_tool_results) {
        "Tool results provided."
    } else {
        "continue"
    }))
}

fn clean_schema_value(v: &Value) -> Result<Value, String> {
    match v {
        Value::Array(a) => {
            let mut out = Vec::with_capacity(a.len());
            for x in a {
                out.push(clean_schema_value(x)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, child) in o {
                if k == "additionalProperties" {
                    continue;
                }
                if k == "required" && matches!(child, Value::Array(a) if a.is_empty()) {
                    continue;
                }
                out.insert(k.clone(), clean_schema_value(child)?);
            }
            Ok(Value::Object(out))
        }
        _ => Ok(v.clone()),
    }
}

fn normalize_root_schema(schema: &Value) -> Result<Value, String> {
    let base = if js_truthy(schema) && matches!(schema, Value::Object(_) | Value::Array(_)) {
        json_clone(schema)?
    } else {
        json!({})
    };
    let cleaned_val = clean_schema_value(&base)?;
    let mut cleaned = match cleaned_val {
        Value::Object(m) => m,
        // Arrays clone to arrays; JS would set expando props on them — unrepresentable.
        other => return Ok(other),
    };
    cleaned.insert("type".to_string(), json!("object"));
    let props_ok = matches!(cleaned.get("properties"), Some(Value::Object(_)));
    if !props_ok {
        cleaned.insert("properties".to_string(), json!({}));
    }
    if let Some(Value::Array(req)) = cleaned.get("required").cloned() {
        let props = cleaned
            .get("properties")
            .and_then(|p| p.as_object())
            .cloned()
            .unwrap_or_default();
        let kept: Vec<Value> = req
            .into_iter()
            .filter(|name| {
                js_str(name).is_some() && props.contains_key(&js_str(name).unwrap_or_default())
            })
            .collect();
        if kept.is_empty() {
            cleaned.shift_remove("required");
        } else {
            // dedupe preserving order
            let mut seen = Vec::new();
            for k in kept {
                if !seen.iter().any(|s| same_value_zero(s, &k)) {
                    seen.push(k);
                }
            }
            cleaned.insert("required".to_string(), Value::Array(seen));
        }
    }
    Ok(Value::Object(cleaned))
}

fn unique_name(raw_name: &str, index: usize, used: &mut Vec<String>) -> String {
    let cleaned = js_trim(&RE_NON_TOOL_NAME.replace_all(raw_name.trim(), "_"))
        .trim_matches('_')
        .to_string();
    let fallback = format!("tool_{}", index + 1);
    let base_src = if cleaned.is_empty() {
        fallback.as_str()
    } else {
        cleaned.as_str()
    };
    let base = trim_code_points(base_src, KIRO_TOOL_NAME_MAX);
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used.iter().any(|u| u == &candidate) {
        let tail = format!("_{}", suffix);
        suffix += 1;
        let keep = KIRO_TOOL_NAME_MAX.saturating_sub(tail.len());
        candidate = format!("{}{}", utf16_slice(&base, keep), tail);
    }
    used.push(candidate.clone());
    candidate
}

/// Port of `normalizeKiroToolSpecs` (`open-sse/translator/concerns/kiroConversation.js:92`).
pub fn normalize_kiro_tool_specs(tools: serde_json::Value) -> Result<serde_json::Value, String> {
    let items: &[Value] = match &tools {
        Value::Array(a) => a,
        _ => &[],
    };
    let mut specs = Vec::new();
    let mut name_map = NameMap::Map(Vec::new());
    let mut used_names: Vec<String> = Vec::new();

    for (index, tool) in items.iter().enumerate() {
        if !matches!(tool, Value::Object(_) | Value::Array(_)) {
            continue;
        }
        let func = prop(tool, "function");
        let raw_name = prop_nn(func.unwrap_or(&Value::Null), "name").or_else(|| prop(tool, "name"));
        let Some(raw_name) = raw_name.and_then(js_str) else {
            continue;
        };
        if js_trim(&raw_name).is_empty() {
            continue;
        }
        if name_map.has(&Value::String(raw_name.clone())) {
            continue;
        }
        let name = unique_name(&raw_name, index, &mut used_names);
        name_map.set(Value::String(raw_name.clone()), json!(name));

        let raw_desc = prop_nn(func.unwrap_or(&Value::Null), "description")
            .or_else(|| prop(tool, "description"))
            .cloned()
            .unwrap_or_else(|| json!(format!("Tool: {}", raw_name)));
        let desc_str = if js_truthy(&raw_desc) {
            js_to_string(&raw_desc)
        } else {
            format!("Tool: {}", raw_name)
        };
        let description = trim_code_points(&desc_str, KIRO_TOOL_DESCRIPTION_MAX);
        let schema = prop_nn(func.unwrap_or(&Value::Null), "parameters")
            .or_else(|| prop(tool, "parameters"))
            .or_else(|| prop(tool, "input_schema"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let normalized = normalize_root_schema(&schema)?;
        specs.push(json!({
            "toolSpecification": {
                "name": name,
                "description": description,
                "inputSchema": { "json": normalized },
            }
        }));
    }
    Ok(json!({ "specs": specs, "nameMap": name_map_output(&name_map) }))
}

fn raw_id(value: Option<&Value>) -> String {
    value.and_then(js_str).unwrap_or_default()
}

fn tool_call_text(tool_use: &Value) -> String {
    let name = prop(tool_use, "name")
        .and_then(js_str)
        .unwrap_or_else(|| "unknown".to_string());
    let input = prop(tool_use, "input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    format!(
        "[Tool call: {}({})]",
        name,
        kiro_text(&input).unwrap_or_default()
    )
}

fn tool_result_text(tool_result: &Value) -> String {
    let content = match prop(tool_result, "content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| {
                let v = prop_nn(part, "text").unwrap_or(part);
                kiro_text(v).unwrap_or_default()
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => kiro_text(other).unwrap_or_default(),
        None => String::new(),
    };
    let suffix = if prop(tool_result, "status").and_then(js_str).as_deref() == Some("error") {
        " (error)"
    } else {
        ""
    };
    format!("[Tool result{}: {}]", suffix, content)
}

fn append_text(target: &mut Value, extra: &Value) -> Result<(), String> {
    if !js_truthy(extra) {
        return Ok(());
    }
    let extra_s = js_to_string(extra);
    let cur = prop(target, "content").cloned();
    let new_content = match cur {
        Some(c) if js_truthy(&c) => format!("{}\n\n{}", js_to_string(&c), extra_s),
        _ => extra_s,
    };
    set_prop(target, "content", json!(new_content))
}

/// `arr || []` spread semantics for `[...(x || []), ...ys]`.
fn spread_items(v: Option<&Value>) -> Result<Vec<Value>, String> {
    match v {
        None => Ok(Vec::new()),
        Some(x) if is_nullish(x) || !js_truthy(x) => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a.clone()),
        Some(Value::String(s)) => Ok(s.chars().map(|c| json!(c.to_string())).collect()),
        Some(other) => Err(format!(
            "TypeError: {} is not iterable",
            js_to_string(other)
        )),
    }
}

fn merge_user(target: &mut Value, source: &Value) -> Result<(), String> {
    let content = prop(source, "content").cloned().unwrap_or(Value::Null);
    append_text(target, &content)?;
    if let Some(Value::Array(imgs)) = prop(source, "images")
        && !imgs.is_empty()
    {
        let mut merged = spread_items(prop(target, "images"))?;
        merged.extend(imgs.iter().cloned());
        set_prop(target, "images", Value::Array(merged))?;
    }
    if let Some(results) =
        prop(source, "userInputMessageContext").and_then(|c| prop(c, "toolResults"))
        && let Value::Array(rs) = results
        && !rs.is_empty()
    {
        // `target.userInputMessageContext ||= {}`
        let ctx_ok = prop(target, "userInputMessageContext").is_some_and(js_truthy);
        if !ctx_ok {
            set_prop(target, "userInputMessageContext", json!({}))?;
        }
        let mut ctx = prop(target, "userInputMessageContext")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut merged = spread_items(prop(&ctx, "toolResults"))?;
        merged.extend(rs.iter().cloned());
        set_prop(&mut ctx, "toolResults", Value::Array(merged))?;
        set_prop(target, "userInputMessageContext", ctx)?;
    }
    Ok(())
}

fn merge_assistant(target: &mut Value, source: &Value) -> Result<(), String> {
    let content = prop(source, "content").cloned().unwrap_or(Value::Null);
    append_text(target, &content)?;
    if let Some(Value::Array(tus)) = prop(source, "toolUses")
        && !tus.is_empty()
    {
        let mut merged = spread_items(prop(target, "toolUses"))?;
        merged.extend(tus.iter().cloned());
        set_prop(target, "toolUses", Value::Array(merged))?;
    }
    Ok(())
}

fn kiro_length(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Array(a)) => Some(a.len() as f64),
        Some(Value::String(s)) => Some(s.encode_utf16().count() as f64),
        Some(Value::Object(m)) => m.get("length").map(js_to_number),
        _ => None,
    }
}

fn normalize_turns(
    history: &Value,
    current_message: Option<&Value>,
    model_id: &Value,
) -> Result<Vec<Value>, String> {
    let mut raw_turns: Vec<Value> = match history {
        Value::Array(a) => a.clone(),
        Value::Null => Vec::new(),
        other if !js_truthy(other) => Vec::new(),
        Value::String(s) => s.chars().map(|c| json!(c.to_string())).collect(),
        other => {
            return Err(format!(
                "TypeError: {} is not iterable",
                js_to_string(other)
            ));
        }
    };
    if let Some(cm) = current_message
        && js_truthy(cm)
    {
        raw_turns.push(cm.clone());
    }
    let mut turns: Vec<Value> = Vec::new();
    for raw in &raw_turns {
        let is_user = prop(raw, "userInputMessage").is_some_and(js_truthy);
        let is_assistant = prop(raw, "assistantResponseMessage").is_some_and(js_truthy);
        if is_user == is_assistant {
            continue;
        }
        let inner = if is_user {
            prop(raw, "userInputMessage")
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            prop(raw, "assistantResponseMessage")
                .cloned()
                .unwrap_or(Value::Null)
        };
        let cloned = if is_nullish(&inner) {
            inner
        } else {
            json_clone(&inner)?
        };
        let turn = if is_user {
            json!({ "userInputMessage": cloned })
        } else {
            json!({ "assistantResponseMessage": cloned })
        };
        let prev = turns.last_mut();
        let merged = match (prev, &turn) {
            (Some(p), t) => {
                let p_user = prop(p, "userInputMessage");
                let t_user = prop(t, "userInputMessage");
                let p_asst = prop(p, "assistantResponseMessage");
                let t_asst = prop(t, "assistantResponseMessage");
                if let (Some(pu), Some(tu)) = (p_user, t_user) {
                    let mut pt = pu.clone();
                    merge_user(&mut pt, tu)?;
                    *p = json!({ "userInputMessage": pt });
                    true
                } else if let (Some(pa), Some(ta)) = (p_asst, t_asst) {
                    let mut pt = pa.clone();
                    merge_assistant(&mut pt, ta)?;
                    *p = json!({ "assistantResponseMessage": pt });
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if !merged {
            turns.push(turn);
        }
    }

    if prop(
        turns.first().unwrap_or(&Value::Null),
        "assistantResponseMessage",
    )
    .is_some()
    {
        turns.insert(
            0,
            json!({ "userInputMessage": { "content": "continue", "modelId": model_id } }),
        );
    }
    let last_is_assistant = prop(
        turns.last().unwrap_or(&Value::Null),
        "assistantResponseMessage",
    )
    .is_some();
    if turns.is_empty() || last_is_assistant {
        turns.push(json!({
            "userInputMessage": { "content": "continue", "modelId": model_id }
        }));
    }

    for turn in &mut turns {
        if let Some(user) = prop(turn, "userInputMessage").cloned() {
            let mut user = user;
            let content_text = kiro_text(&prop(&user, "content").cloned().unwrap_or(Value::Null))?;
            let has_results = kiro_length(
                prop(&user, "userInputMessageContext").and_then(|c| prop(c, "toolResults")),
            )
            .is_some_and(|l| l > 0.0);
            let placeholder = if js_truthy(&json!(has_results)) {
                "Tool results provided."
            } else {
                "continue"
            };
            let trimmed = js_trim(&content_text);
            let new_content = if trimmed.is_empty() {
                placeholder.to_string()
            } else {
                trimmed.to_string()
            };
            set_prop(&mut user, "content", json!(new_content))?;
            // `modelId ||= modelId`
            let cur = prop(&user, "modelId").cloned();
            if !cur.as_ref().is_some_and(js_truthy) {
                set_prop(&mut user, "modelId", model_id.clone())?;
            }
            if let Some(ctx) = prop(&user, "userInputMessageContext").cloned()
                && js_truthy(&ctx)
            {
                let mut ctx_obj = ctx;
                if prop(&ctx_obj, "tools").is_some_and(js_truthy) {
                    del_prop(&mut ctx_obj, "tools");
                }
                set_prop(&mut user, "userInputMessageContext", ctx_obj)?;
            }
            *turn = json!({ "userInputMessage": user });
        } else if let Some(asst) = prop(turn, "assistantResponseMessage").cloned() {
            let mut asst = asst;
            let content_text = kiro_text(&prop(&asst, "content").cloned().unwrap_or(Value::Null))?;
            let trimmed = js_trim(&content_text);
            let new_content = if trimmed.is_empty() {
                "...".to_string()
            } else {
                trimmed.to_string()
            };
            set_prop(&mut asst, "content", json!(new_content))?;
            *turn = json!({ "assistantResponseMessage": asst });
        }
    }
    Ok(turns)
}

fn reserve_tool_id(
    value: &str,
    turn_index: usize,
    call_index: usize,
    name: &str,
    used: &mut Vec<String>,
) -> String {
    let sanitized = sanitize_tool_id(value);
    let generated = format!(
        "call_msg{}_tc{}_{}",
        turn_index,
        call_index,
        if name.is_empty() { "tool" } else { name }
    );
    let base = {
        let candidate = if !sanitized.is_empty() && RE_FULL_TOOL_ID.is_match(&sanitized) {
            sanitized
        } else {
            generated
        };
        trim_code_points(&candidate, KIRO_TOOL_ID_MAX)
    };
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used.iter().any(|u| u == &candidate) {
        let tail = format!("_{}", suffix);
        suffix += 1;
        let keep = KIRO_TOOL_ID_MAX.saturating_sub(tail.len());
        candidate = format!("{}{}", utf16_slice(&base, keep), tail);
    }
    used.push(candidate.clone());
    candidate
}

fn normalize_tool_input(input: Option<&Value>) -> Option<Value> {
    match input {
        Some(v) if matches!(v, Value::Object(_)) => json_clone(v).ok(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(parsed) if matches!(parsed, Value::Object(_)) => Some(parsed),
            Ok(_) => None,
            Err(_) => None,
        },
        Some(v) if is_nullish(v) => Some(json!({})),
        Some(_) => None,
        None => Some(json!({})),
    }
}

fn normalize_tool_result(result: &Value) -> Value {
    let content = match prop(result, "content") {
        Some(Value::Array(parts)) => {
            let items: Vec<Value> = parts
                .iter()
                .map(|part| {
                    let v = prop_nn(part, "text").unwrap_or(part);
                    json!({ "text": kiro_text(v).unwrap_or_default() })
                })
                .collect();
            if items.is_empty() {
                vec![json!({ "text": "" })]
            } else {
                items
            }
        }
        _ => vec![json!({
            "text": kiro_text(&prop(result, "content").cloned().unwrap_or(Value::Null))
                .unwrap_or_default()
        })],
    };
    json!({
        "toolUseId": raw_id(prop(result, "toolUseId")),
        "status": if prop(result, "status").and_then(js_str).as_deref() == Some("error") {
            "error"
        } else {
            "success"
        },
        "content": content,
    })
}

fn flatten_results(user: &mut Value, results: &[Value]) -> Result<(), String> {
    for r in results {
        let text = tool_result_text(r);
        append_text(user, &json!(text))?;
    }
    Ok(())
}

fn clean_user_context(user: &mut Value) -> Result<(), String> {
    let Some(ctx) = prop(user, "userInputMessageContext").cloned() else {
        return Ok(());
    };
    if !js_truthy(&ctx) {
        return Ok(());
    }
    let mut ctx_obj = ctx;
    let tr_len = kiro_length(prop(&ctx_obj, "toolResults"));
    if !tr_len.is_some_and(|l| l != 0.0 && !l.is_nan()) {
        del_prop(&mut ctx_obj, "toolResults");
    }
    let tl_len = kiro_length(prop(&ctx_obj, "tools"));
    if !tl_len.is_some_and(|l| l != 0.0 && !l.is_nan()) {
        del_prop(&mut ctx_obj, "tools");
    }
    // Object.keys(context).length === 0 -> delete userInputMessageContext
    let keys = match &ctx_obj {
        Value::Object(m) => m.len(),
        Value::Array(a) => a.len(),
        Value::String(s) => s.encode_utf16().count(),
        _ => 0,
    };
    if keys == 0 {
        del_prop(user, "userInputMessageContext");
    } else {
        set_prop(user, "userInputMessageContext", ctx_obj)?;
    }
    Ok(())
}

fn reconcile_tool_pair(
    assistant: &mut Value,
    user: &mut Value,
    turn_index: usize,
    name_map: &NameMap,
    spec_names: &[Value],
    used_ids: &mut Vec<String>,
    repairs: &mut Map<String, Value>,
) -> Result<(), String> {
    let bump = |repairs: &mut Map<String, Value>, key: &str, by: i64| {
        let cur = repairs.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
        repairs.insert(key.to_string(), json!(cur + by));
    };
    let calls: Vec<Value> = match prop(assistant, "toolUses") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let results: Vec<Value> =
        match prop(user, "userInputMessageContext").and_then(|c| prop(c, "toolResults")) {
            Some(Value::Array(a)) => a.iter().map(normalize_tool_result).collect(),
            _ => Vec::new(),
        };

    if calls.is_empty() {
        if !results.is_empty() {
            flatten_results(user, &results)?;
            bump(repairs, "orphanResults", results.len() as i64);
        }
        if prop(user, "userInputMessageContext").is_some_and(js_truthy) {
            let mut u = user.clone();
            if let Some(ctx) = prop(&u, "userInputMessageContext").cloned() {
                let mut c = ctx;
                del_prop(&mut c, "toolResults");
                set_prop(&mut u, "userInputMessageContext", c)?;
            }
            *user = u;
        }
        return clean_user_context(user);
    }

    // callQueues: key -> Vec<record index>
    type CallRecord = (Value, usize, String, Value, Option<Value>, Option<Value>);
    let mut call_queues: Vec<(String, Vec<usize>)> = Vec::new();
    let mut call_records: Vec<CallRecord> = Vec::new();
    for (call_index, call) in calls.iter().enumerate() {
        let key = raw_id(prop(call, "toolUseId"));
        let call_name = prop(call, "name").cloned();
        let mapped_name = match name_map.get(call_name.as_ref().unwrap_or(&Value::Null))? {
            Some(v) if js_truthy(v) => v.clone(),
            _ => call_name.clone().unwrap_or(Value::Null),
        };
        let input = normalize_tool_input(prop(call, "input"));
        let idx = call_records.len();
        call_records.push((
            call.clone(),
            call_index,
            key.clone(),
            mapped_name,
            input,
            None,
        ));
        match call_queues.iter_mut().find(|(k, _)| k == &key) {
            Some((_, q)) => q.push(idx),
            None => call_queues.push((key, vec![idx])),
        }
    }

    let mut orphan_results: Vec<Value> = Vec::new();
    for result in &results {
        // normalizeToolResult already rawId'd toolUseId to a string.
        let key = raw_id(prop(result, "toolUseId"));
        let mut found = None;
        if let Some((_, q)) = call_queues.iter().find(|(k, _)| k == &key) {
            for &ri in q {
                if call_records[ri].5.is_none() {
                    found = Some(ri);
                    break;
                }
            }
        }
        match found {
            Some(ri) => call_records[ri].5 = Some(result.clone()),
            None => orphan_results.push(result.clone()),
        }
    }

    let mut kept_calls: Vec<Value> = Vec::new();
    let mut kept_results: Vec<Value> = Vec::new();
    for (call, call_index, key, mapped_name, input, result) in call_records {
        let has_spec = js_str(&mapped_name).is_some()
            && spec_names.iter().any(|s| same_value_zero(s, &mapped_name));
        let input_valid = !input.is_none();
        let valid = result.is_some() && has_spec && input_valid;
        if !valid {
            let synth = json!({ "name": mapped_name, "input": prop(&call, "input").cloned().unwrap_or(Value::Null) });
            append_text(assistant, &json!(tool_call_text(&synth)))?;
            if result.is_none() {
                bump(repairs, "missingResults", 1);
            }
            if !(has_spec && input_valid) {
                bump(repairs, "invalidToolUses", 1);
            }
            if let Some(r) = result {
                flatten_results(user, &[r])?;
                bump(repairs, "orphanResults", 1);
            }
            continue;
        }
        let name_str = js_str(&mapped_name).unwrap_or_default();
        let tool_use_id = reserve_tool_id(&key, turn_index, call_index, &name_str, used_ids);
        kept_calls.push(json!({
            "toolUseId": tool_use_id,
            "name": mapped_name,
            "input": input.unwrap_or(Value::Null),
        }));
        let mut kr = result.unwrap_or(Value::Null);
        if let Value::Object(m) = &mut kr {
            m.insert("toolUseId".to_string(), json!(tool_use_id));
        }
        kept_results.push(kr);
    }

    if !orphan_results.is_empty() {
        flatten_results(user, &orphan_results)?;
        bump(repairs, "orphanResults", orphan_results.len() as i64);
    }

    if !kept_calls.is_empty() {
        set_prop(assistant, "toolUses", Value::Array(kept_calls))?;
    } else {
        del_prop(assistant, "toolUses");
    }
    // `user.userInputMessageContext ||= {}`
    let ctx_exists = prop(user, "userInputMessageContext").is_some_and(js_truthy);
    if !ctx_exists {
        set_prop(user, "userInputMessageContext", json!({}))?;
    }
    if !kept_results.is_empty() {
        let mut ctx = prop(user, "userInputMessageContext")
            .cloned()
            .unwrap_or_else(|| json!({}));
        set_prop(&mut ctx, "toolResults", Value::Array(kept_results))?;
        set_prop(user, "userInputMessageContext", ctx)?;
    } else {
        let mut u = user.clone();
        if let Some(ctx) = prop(&u, "userInputMessageContext").cloned() {
            let mut c = ctx;
            del_prop(&mut c, "toolResults");
            set_prop(&mut u, "userInputMessageContext", c)?;
            *user = u;
        }
    }
    clean_user_context(user)
}

fn flatten_all_structured_tools(
    turns: &mut [Value],
    repairs: &mut Map<String, Value>,
) -> Result<(), String> {
    let bump = |repairs: &mut Map<String, Value>, key: &str, by: i64| {
        let cur = repairs.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
        repairs.insert(key.to_string(), json!(cur + by));
    };
    for turn in turns.iter_mut() {
        if let Some(asst) = prop(turn, "assistantResponseMessage").cloned() {
            let mut asst = asst;
            let calls = match prop(&asst, "toolUses") {
                Some(Value::Array(a)) if !a.is_empty() => a.clone(),
                _ => Vec::new(),
            };
            if !calls.is_empty() {
                for call in &calls {
                    append_text(&mut asst, &json!(tool_call_text(call)))?;
                }
                bump(repairs, "invalidToolUses", calls.len() as i64);
                del_prop(&mut asst, "toolUses");
                *turn = json!({ "assistantResponseMessage": asst });
            }
        }
        if let Some(user) = prop(turn, "userInputMessage").cloned() {
            let mut u = user;
            let results =
                match prop(&u, "userInputMessageContext").and_then(|c| prop(c, "toolResults")) {
                    Some(Value::Array(a)) if !a.is_empty() => a.clone(),
                    _ => Vec::new(),
                };
            if !results.is_empty() {
                flatten_results(&mut u, &results)?;
                bump(repairs, "orphanResults", results.len() as i64);
                if let Some(ctx) = prop(&u, "userInputMessageContext").cloned() {
                    let mut c = ctx;
                    del_prop(&mut c, "toolResults");
                    set_prop(&mut u, "userInputMessageContext", c)?;
                }
                clean_user_context(&mut u)?;
                *turn = json!({ "userInputMessage": u });
            }
        }
    }
    Ok(())
}

/// `x || []` where the result is then `.map`ed: falsy -> empty, arrays pass,
/// truthy non-arrays throw a TypeError.
fn kiro_list_or_throw(v: Option<Value>, what: &str) -> Result<Vec<Value>, String> {
    match v {
        None => Ok(Vec::new()),
        Some(x) if !js_truthy(&x) => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => Err(format!("TypeError: {} is not a function", what)),
    }
}

/// `toolSpecs = []` + `toolSpecs.map(...)`: undefined -> default, null and other
/// non-arrays throw the JS TypeErrors.
fn tool_specs_arg(v: &Value) -> Result<Vec<Value>, String> {
    if is_undef(v) {
        return Ok(Vec::new());
    }
    match v {
        Value::Null => Err("TypeError: Cannot read properties of null (reading 'map')".to_string()),
        Value::Array(a) => Ok(a.clone()),
        _ => Err("TypeError: toolSpecs.map is not a function".to_string()),
    }
}

fn spec_names_of(specs: &[Value]) -> Vec<Value> {
    specs
        .iter()
        .filter_map(|s| prop(prop(s, "toolSpecification")?, "name"))
        .filter(|n| js_truthy(n))
        .cloned()
        .collect()
}

/// Port of `validateKiroConversation` (`open-sse/translator/concerns/kiroConversation.js:341`).
pub fn validate_kiro_conversation(
    history: serde_json::Value,
    current_message: serde_json::Value,
    tool_specs: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let specs = tool_specs_arg(&tool_specs)?;
    let spec_names = spec_names_of(&specs);
    // [...(history || []), currentMessage].filter(Boolean)
    let mut turns: Vec<Value> = Vec::new();
    match &history {
        Value::Array(a) => turns.extend(a.iter().cloned()),
        Value::Null => {}
        other if !js_truthy(other) => {}
        Value::String(s) => turns.extend(s.chars().map(|c| json!(c.to_string()))),
        other => {
            return Err(format!(
                "TypeError: {} is not iterable",
                js_to_string(other)
            ));
        }
    }
    turns.push(current_message.clone());
    turns.retain(js_truthy);

    let mut errors: Vec<String> = Vec::new();
    let mut used_ids: Vec<Value> = Vec::new();
    for (index, turn) in turns.iter().enumerate() {
        let expected_user = index % 2 == 0;
        let is_user = prop(turn, "userInputMessage").is_some_and(js_truthy);
        if is_user != expected_user {
            errors.push(format!("role:{}", index));
        }
        if !is_user {
            let asst = prop(turn, "assistantResponseMessage").cloned();
            let next = turns.get(index + 1);
            // `x?.toolUses || []` then `.map` — truthy non-arrays throw TypeError.
            let calls_raw = asst.as_ref().and_then(|a| prop(a, "toolUses")).cloned();
            let calls = kiro_list_or_throw(calls_raw, "calls.map")?;
            let results_raw = next
                .and_then(|n| prop(n, "userInputMessage"))
                .and_then(|u| prop(u, "userInputMessageContext"))
                .and_then(|c| prop(c, "toolResults"))
                .cloned();
            let results = kiro_list_or_throw(results_raw, "results.map")?;
            let call_ids: Vec<Value> = calls
                .iter()
                .map(|c| {
                    prop(c, "toolUseId")
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined)
                })
                .collect();
            let result_ids: Vec<Value> = results
                .iter()
                .map(|r| {
                    prop(r, "toolUseId")
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined)
                })
                .collect();
            let pair_bad = calls.len() != results.len()
                || call_ids.iter().any(|id| !vec_contains(&result_ids, id));
            if pair_bad {
                errors.push(format!("pair:{}", index));
            }
            for call in &calls {
                let id = prop(call, "toolUseId")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if !js_truthy(&id) || vec_contains(&used_ids, &id) {
                    errors.push(format!("id:{}", index));
                }
                used_ids.push(id);
                let name = prop(call, "name")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if !spec_names.iter().any(|s| same_value_zero(s, &name)) {
                    errors.push(format!("spec:{}", index));
                }
            }
        } else if index == 0 {
            let results_len = prop(turn, "userInputMessage")
                .and_then(|u| prop(u, "userInputMessageContext"))
                .and_then(|c| prop(c, "toolResults"))
                .and_then(|r| kiro_length(Some(r)));
            if results_len.is_some_and(js_truthy_num) {
                errors.push("orphan:0".to_string());
            }
        }
    }
    let current_ok = prop(&current_message, "userInputMessage")
        .and_then(|u| prop(u, "content"))
        .is_some_and(js_truthy);
    if !current_ok {
        errors.push("current".to_string());
    }
    Ok(json!({
        "valid": errors.is_empty(),
        "errors": errors,
    }))
}

/// Port of `canonicalizeKiroConversation` (`open-sse/translator/concerns/kiroConversation.js:397`).
pub fn canonicalize_kiro_conversation(
    arg0: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `{ history, currentMessage, modelId, toolSpecs = [], nameMap = new Map() } = {}`
    let src = if is_undef(&arg0) {
        json!({})
    } else if arg0.is_null() {
        return Err(
            "TypeError: Cannot destructure property 'history' of '(intermediate value)(intermediate value)(intermediate value)' as it is null."
                .to_string(),
        );
    } else {
        arg0
    };
    let history = prop(&src, "history").cloned().unwrap_or(Value::Null);
    let current_message = prop(&src, "currentMessage").cloned();
    let model_id = prop(&src, "modelId")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let tool_specs = tool_specs_arg(
        &prop(&src, "toolSpecs")
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
    )?;
    let name_map = parse_name_map(prop(&src, "nameMap"));

    let mut turns = normalize_turns(&history, current_message.as_ref(), &model_id)?;
    let mut repairs = Map::new();
    repairs.insert("missingResults".to_string(), json!(0));
    repairs.insert("orphanResults".to_string(), json!(0));
    repairs.insert("invalidToolUses".to_string(), json!(0));
    let spec_names = spec_names_of(&tool_specs);
    let mut used_ids: Vec<String> = Vec::new();

    // Source loop: `for (index = 0; index < turns.length; index += 2)` —
    // leading orphan cleanup at index 0, then reconcile turns[index+1]
    // (assistant) with turns[index+2] (user) when both exist.
    let mut index = 0;
    while index < turns.len() {
        // `const user = turns[index].userInputMessage` — non-object turn -> undefined.
        let user_inner = prop(&turns[index], "userInputMessage").cloned();
        if index == 0
            && let Some(u) = user_inner.clone()
        {
            // `user.userInputMessageContext?.toolResults?.length` —
            // user could be a primitive: property reads yield undefined.
            let leading = prop(&u, "userInputMessageContext").and_then(|c| prop(c, "toolResults"));
            if let Some(Value::Array(rs)) = leading
                && !rs.is_empty()
            {
                let mut u2 = u.clone();
                flatten_results(&mut u2, rs)?;
                let cur = repairs
                    .get("orphanResults")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                repairs.insert("orphanResults".to_string(), json!(cur + rs.len() as i64));
                if let Some(ctx) = prop(&u2, "userInputMessageContext").cloned() {
                    let mut c = ctx;
                    del_prop(&mut c, "toolResults");
                    set_prop(&mut u2, "userInputMessageContext", c)?;
                }
                clean_user_context(&mut u2)?;
                turns[index] = json!({ "userInputMessage": u2 });
            }
        }
        let assistant = turns
            .get(index + 1)
            .and_then(|t| prop(t, "assistantResponseMessage"))
            .is_some_and(js_truthy);
        let next_user = turns
            .get(index + 2)
            .and_then(|t| prop(t, "userInputMessage"))
            .is_some_and(js_truthy);
        if assistant && next_user {
            let mut asst = prop(&turns[index + 1], "assistantResponseMessage")
                .cloned()
                .unwrap_or(Value::Null);
            let mut usr = prop(&turns[index + 2], "userInputMessage")
                .cloned()
                .unwrap_or(Value::Null);
            reconcile_tool_pair(
                &mut asst,
                &mut usr,
                index + 1,
                &name_map,
                &spec_names,
                &mut used_ids,
                &mut repairs,
            )?;
            turns[index + 1] = json!({ "assistantResponseMessage": asst });
            turns[index + 2] = json!({ "userInputMessage": usr });
        }
        index += 2;
    }

    // finalCurrent = last turn; ensure context + tools
    let last_idx = turns.len() - 1;
    let mut final_current = turns[last_idx].clone();
    {
        let mut u = prop(&final_current, "userInputMessage")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let ctx_ok = prop(&u, "userInputMessageContext").is_some_and(js_truthy);
        if !ctx_ok {
            set_prop(&mut u, "userInputMessageContext", json!({}))?;
        }
        if !tool_specs.is_empty() {
            let cloned_specs = if tool_specs.is_empty() {
                Value::Null
            } else {
                json_clone(&Value::Array(tool_specs.clone()))?
            };
            let mut ctx = prop(&u, "userInputMessageContext")
                .cloned()
                .unwrap_or_else(|| json!({}));
            set_prop(&mut ctx, "tools", cloned_specs)?;
            set_prop(&mut u, "userInputMessageContext", ctx)?;
        }
        clean_user_context(&mut u)?;
        final_current = json!({ "userInputMessage": u });
    }
    turns[last_idx] = final_current.clone();

    let mut final_history: Vec<Value> = turns[..turns.len() - 1].to_vec();
    let current_for_validation = final_current.clone();
    let validation = validate_kiro_conversation_inner(
        &Value::Array(final_history.clone()),
        &current_for_validation,
        &tool_specs,
    )?;
    let mut valid = prop(&validation, "valid")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut errors = prop(&validation, "errors")
        .cloned()
        .unwrap_or_else(|| json!([]));

    if !valid {
        flatten_all_structured_tools(&mut turns, &mut repairs)?;
        final_history = turns[..turns.len() - 1].to_vec();
        let v2 = validate_kiro_conversation_inner(
            &Value::Array(final_history.clone()),
            &current_for_validation,
            &tool_specs,
        )?;
        valid = prop(&v2, "valid")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        errors = prop(&v2, "errors").cloned().unwrap_or_else(|| json!([]));
    }

    Ok(json!({
        "history": final_history,
        "currentMessage": final_current,
        "repairs": Value::Object(repairs),
        "valid": valid,
        "errors": errors,
    }))
}

/// validateKiroConversation taking already-parsed args (internal reuse).
fn validate_kiro_conversation_inner(
    history: &Value,
    current_message: &Value,
    tool_specs: &[Value],
) -> Result<Value, String> {
    let specs_v = Value::Array(tool_specs.to_vec());
    validate_kiro_conversation(history.clone(), current_message.clone(), specs_v)
}

// ---------------------------------------------------------------------------
// openAICompletionToClaudeMessage (claudeMessage.js)
// ---------------------------------------------------------------------------

fn now_millis() -> u64 {
    // `Date.now()` — the typed API's `Entropy::now_ms` override wins, then the
    // pinned record clock, then the real clock.
    NOW_MS_OVERRIDE
        .with(|c| c.get())
        .map_or_else(|| pinned::now_ms() as u64, |n| n as u64)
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

/// `choices?.[0]` — property "0" on arrays, plain objects, and strings.
fn index_zero(v: Option<&Value>) -> Option<Value> {
    match v? {
        Value::Array(a) => a.first().cloned(),
        Value::Object(o) => o.get("0").cloned(),
        Value::String(s) => s
            .encode_utf16()
            .next()
            .map(|u| Value::String(String::from_utf16_lossy(&[u]))),
        _ => None,
    }
}

/// `parseToolArguments` (`claudeMessage.js:5`).
fn parse_tool_arguments(value: &Value) -> Value {
    if !js_truthy(value) {
        return json!({});
    }
    // `$utf16`/`$num` markers are JS strings/numbers, not objects — they take
    // the JSON.parse path like their JS counterparts.
    let is_object = match value {
        Value::Array(_) => true,
        Value::Object(_) => js_str(value).is_none() && js_values::js::as_number(value).is_none(),
        _ => false,
    };
    // `typeof value === "object"` → returned as-is (arrays, Map, Uint8Array…)
    if is_object {
        return value.clone();
    }
    // JSON.parse coerces its argument with ToString first.
    let text = js_to_string(value);
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => v,
        Err(_) => json!({}),
    }
}

/// Iterable kinds for `for…of` over a wire value.
fn for_of_items(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(s) => Ok(s
            .encode_utf16()
            .map(|u| Value::String(String::from_utf16_lossy(&[u])))
            .collect()),
        Value::Object(o) if o.len() == 1 => {
            if let Some(arr) = marker(v, "$set").and_then(|s| s.as_array()) {
                return Ok(arr.clone());
            }
            if let Some(arr) = marker(v, "$map").and_then(|m| m.as_array()) {
                return Ok(arr.clone());
            }
            if let Some(b) = as_bytes(v) {
                return Ok(b.into_iter().map(Value::from).collect());
            }
            Err("TypeError: message.tool_calls is not iterable".into())
        }
        _ => Err("TypeError: message.tool_calls is not iterable".into()),
    }
}

/// Port of `openAICompletionToClaudeMessage` (`claudeMessage.js:15`).
/// `Date.now()` fallbacks (`msg_`/`toolu_` ids) are nondeterministic.
pub fn open_ai_completion_to_claude_message(response_body: Value) -> Result<Value, String> {
    // `!responseBody?.choices?.[0]` → return responseBody unchanged.
    let choice = index_zero(prop(&response_body, "choices")).filter(js_truthy);
    let Some(choice) = choice else {
        return Ok(response_body);
    };

    // `choice.message || {}`
    let message = match prop(&choice, "message") {
        Some(m) if js_truthy(m) => m.clone(),
        _ => json!({}),
    };
    let mut content: Vec<Value> = Vec::new();

    // reasoning: first truthy of reasoning_content / psf.reasoning_content /
    // (string message.reasoning or "")
    let psf_rc =
        prop(&message, "provider_specific_fields").and_then(|p| prop(p, "reasoning_content"));
    let reasoning = [
        prop(&message, "reasoning_content").cloned(),
        psf_rc.cloned(),
        match js_str(prop(&message, "reasoning").unwrap_or(&Value::Null)) {
            Some(_) => prop(&message, "reasoning").cloned(),
            None => Some(Value::String(String::new())),
        },
    ]
    .into_iter()
    .flatten()
    .find(js_truthy)
    .unwrap_or_else(|| Value::String(String::new()));
    if js_truthy(&reasoning) {
        content.push(json!({ "type": "thinking", "thinking": reasoning }));
    }

    // `typeof message.content === "string" && length > 0`
    if let Some(c) = prop(&message, "content")
        && let Some(s) = js_str(c)
        && !s.is_empty()
    {
        // length>0 on utf16 units; non-empty decoded string ⇔ units non-empty
        // except lone-surrogate edge (decoded U+FFFD still non-empty).
        content.push(json!({ "type": "text", "text": s }));
    }

    // `for (const toolCall of message.tool_calls || [])`
    let tool_calls = match prop(&message, "tool_calls") {
        Some(t) if js_truthy(t) => for_of_items(t)?,
        _ => Vec::new(),
    };
    for tc in &tool_calls {
        // `toolCall.function` on null throws; primitives → undefined → {}
        if matches!(tc, Value::Null) {
            return Err("TypeError: Cannot read properties of null (reading 'function')".into());
        }
        let fn_v = match prop(tc, "function") {
            Some(f) if js_truthy(f) => f.clone(),
            _ => json!({}),
        };
        // `toolCall.id || `toolu_${Date.now()}_${content.length}``
        let tc_id = match prop(tc, "id") {
            Some(i) if js_truthy(i) => i.clone(),
            _ => json!(format!("toolu_{}_{}", now_millis(), content.len())),
        };
        // `fn.name || toolCall.name || ""`
        let name = [prop(&fn_v, "name").cloned(), prop(tc, "name").cloned()]
            .into_iter()
            .flatten()
            .find(js_truthy)
            .unwrap_or_else(|| Value::String(String::new()));
        // `parseToolArguments(fn.arguments || toolCall.arguments)`
        let args = [
            prop(&fn_v, "arguments").cloned(),
            prop(tc, "arguments").cloned(),
        ]
        .into_iter()
        .flatten()
        .find(js_truthy);
        let input = match args {
            Some(a) => parse_tool_arguments(&a),
            None => parse_tool_arguments(&Value::Null),
        };
        content.push(json!({
            "type": "tool_use",
            "id": tc_id,
            "name": name,
            "input": input,
        }));
    }
    if content.is_empty() {
        content.push(json!({ "type": "text", "text": "" }));
    }

    // `responseBody.usage || {}` then `a || b || 0` chains (0 is falsy).
    let usage = match prop(&response_body, "usage") {
        Some(u) if js_truthy(u) => u.clone(),
        _ => json!({}),
    };
    let or0 = |keys: [&str; 2]| -> Value {
        for k in keys {
            if let Some(v) = prop(&usage, k)
                && js_truthy(v)
            {
                return v.clone();
            }
        }
        json!(0)
    };

    // `String(responseBody.id || `msg_${Date.now()}`).replace(/^chatcmpl-/,"")`
    let raw_id = match prop(&response_body, "id") {
        Some(i) if js_truthy(i) => i.clone(),
        _ => json!(format!("msg_{}", now_millis())),
    };
    let mut id_str = js_to_string(&raw_id);
    if let Some(rest) = id_str.strip_prefix("chatcmpl-") {
        id_str = rest.to_string();
    }

    let model = match prop(&response_body, "model") {
        Some(m) if js_truthy(m) => m.clone(),
        _ => json!("unknown"),
    };
    let finish = prop(&choice, "finish_reason")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let stop_reason = from_open_ai_finish(finish, json!("claude"))?;

    Ok(json!({
        "id": id_str,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": or0(["prompt_tokens", "input_tokens"]),
            "output_tokens": or0(["completion_tokens", "output_tokens"]),
        },
    }))
}

// ---------------------------------------------------------------------------
// toolCall.js mutating helpers — fallbackToolCallId, ensureToolCallIds,
// fixMissingToolResponses. N-API cannot mutate the caller's body, so the JS
// adapter replays `edits`/`items`; the plain exports return the mutated body
// for diff parity.
// ---------------------------------------------------------------------------

/// JS `ToString` for template literals and `RegExp.test` coercion: strings
/// (plain or `$utf16`) pass through, `$bigint` prints digits, `$bytes`/`$buffer`
/// join like Uint8Array/Buffer `toString`, everything else uses `js_to_string`.
fn to_string_coerce(v: &Value) -> String {
    if let Some(s) = js_str(v) {
        return s;
    }
    if let Value::Object(o) = v
        && o.len() == 1
    {
        if let Some(b) = o.get("$bigint").and_then(Value::as_str) {
            return b.to_string();
        }
        if let Some(data) = o.get("$bytes").or_else(|| o.get("$buffer"))
            && let Some(a) = data.as_array()
        {
            return a.iter().map(js_to_string).collect::<Vec<_>>().join(",");
        }
    }
    js_to_string(v)
}

/// `/^[a-zA-Z0-9_-]+$/.test(v)` — ToString then a full ASCII match.
fn tool_id_pattern_ok(v: &Value) -> bool {
    let s = to_string_coerce(v);
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `sanitizeToolId`: falsy or non-string -> None; else the id with every
/// non `[a-zA-Z0-9_-]` UTF-16 unit removed; an empty result -> None.
fn sanitize_tool_id_opt(id: &Value) -> Option<Value> {
    if !js_truthy(id) {
        return None;
    }
    let units = js_values::js::string_units(id)?;
    let kept: Vec<u16> = units
        .into_iter()
        .filter(|u| matches!(u, 0x30..=0x39 | 0x41..=0x5a | 0x61..=0x7a | 0x5f | 0x2d))
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(js_values::js::utf16_string(&kept))
    }
}

/// `generateToolCallId(i, j, name)` for internal calls, with JS arg semantics:
/// falsy name -> "", string name -> "_" + stripped, other truthy -> TypeError.
fn gen_tool_call_id(i: usize, j: usize, name: Option<&Value>) -> Result<String, String> {
    let suffix = match name {
        Some(n) if js_truthy(n) => match js_str(n) {
            Some(s) => format!("_{}", RE_NON_TOOL_NAME.replace_all(&s, "")),
            None => {
                return Err("TypeError: toolName.replace is not a function".to_string());
            }
        },
        _ => String::new(),
    };
    Ok(format!(
        "call_msg{}_tc{}{}",
        js_values::js::number_to_string(i as f64),
        js_values::js::number_to_string(j as f64),
        suffix
    ))
}

/// V8 strict-mode `Cannot create property '<p>' on <prim> '<shown>'`, raised
/// when `tc.id = …`/`tc.type = …` targets a primitive.
fn cannot_create_property(prop: &str, v: &Value) -> String {
    let (ty, shown) = if let Some(s) = js_str(v) {
        ("string", s)
    } else if let Some(f) = js_values::js::as_number(v) {
        ("number", js_values::js::number_to_string(f))
    } else if let Value::Bool(b) = v {
        ("boolean", b.to_string())
    } else if let Some(b) = marker(v, "$bigint").and_then(Value::as_str) {
        ("bigint", b.to_string())
    } else {
        ("undefined", String::new())
    };
    format!("TypeError: Cannot create property '{prop}' on {ty} '{shown}'")
}

/// `body.messages` when it is a (truthy) array; the `!body.messages ||
/// !Array.isArray(...)` early-return guard shared by both mutators.
fn body_messages(body: &Value) -> Option<&Vec<Value>> {
    let m = prop(body, "messages")?;
    if !js_truthy(m) {
        return None;
    }
    match m {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

#[derive(Clone)]
enum PathElem {
    Prop(&'static str),
    Index(usize),
}

struct Edit {
    path: Vec<PathElem>,
    value: Value,
}

fn push_edit(edits: &mut Vec<Edit>, path: Vec<PathElem>, value: Value) {
    edits.push(Edit { path, value });
}

fn edits_to_json(edits: &[Edit]) -> Value {
    Value::Array(
        edits
            .iter()
            .map(|e| {
                json!({
                    "path": e.path.iter().map(|p| match p {
                        PathElem::Prop(s) => json!(s),
                        PathElem::Index(i) => json!(i),
                    }).collect::<Vec<_>>(),
                    "value": e.value,
                })
            })
            .collect(),
    )
}

/// Apply one recorded edit onto the owned `body` (plain-export path).
fn apply_edit(body: &mut Value, e: &Edit) {
    let mut cur = body;
    for p in &e.path[..e.path.len() - 1] {
        cur = match p {
            PathElem::Prop(k) => match cur {
                Value::Object(m) => m.get_mut(*k).unwrap(),
                _ => unreachable!(),
            },
            PathElem::Index(i) => match cur {
                Value::Array(a) => &mut a[*i],
                _ => unreachable!(),
            },
        };
    }
    match (&e.path[e.path.len() - 1], cur) {
        (PathElem::Prop(k), Value::Object(m)) => {
            js_set_prop(m, k, e.value.clone());
        }
        (PathElem::Index(i), Value::Array(a)) => a[*i] = e.value.clone(),
        _ => unreachable!(),
    }
}

/// `ensureToolCallIds` core: walks `body.messages` and records every
/// assignment the JS source performs, in order. On a throw the edits so far
/// are kept (JS mutates progressively) alongside the error.
fn collect_ensure_edits(body: &Value, edits: &mut Vec<Edit>) -> Result<(), String> {
    if is_nullish(body) {
        let name = if is_undef(body) { "undefined" } else { "null" };
        return Err(format!(
            "TypeError: Cannot read properties of {name} (reading 'messages')"
        ));
    }
    let Some(msgs) = body_messages(body) else {
        return Ok(());
    };
    for (i, msg) in msgs.iter().enumerate() {
        if is_nullish(msg) {
            let name = if is_undef(msg) { "undefined" } else { "null" };
            return Err(format!(
                "TypeError: Cannot read properties of {name} (reading 'role')"
            ));
        }
        let role = prop(msg, "role").and_then(js_str);
        if role.as_deref() == Some("assistant")
            && let Some(tcs) = prop(msg, "tool_calls")
            && js_truthy(tcs)
            && let Value::Array(items) = tcs
        {
            for (j, tc) in items.iter().enumerate() {
                ensure_tc_edits(i, j, tc, edits)?;
            }
        }
        if role.as_deref() == Some("tool")
            && let Some(tcid) = prop(msg, "tool_call_id")
            && js_truthy(tcid)
            && !tool_id_pattern_ok(tcid)
        {
            let new_id = match sanitize_tool_id_opt(tcid) {
                Some(v) => v,
                None => json!(gen_tool_call_id(i, 0, None)?),
            };
            push_edit(
                edits,
                vec![
                    PathElem::Prop("messages"),
                    PathElem::Index(i),
                    PathElem::Prop("tool_call_id"),
                ],
                new_id,
            );
        }
        if let Some(Value::Array(blocks)) = prop(msg, "content") {
            for (k, block) in blocks.iter().enumerate() {
                if is_nullish(block) {
                    let name = if is_undef(block) { "undefined" } else { "null" };
                    return Err(format!(
                        "TypeError: Cannot read properties of {name} (reading 'type')"
                    ));
                }
                let btype = prop(block, "type").and_then(js_str);
                if btype.as_deref() == Some("tool_use")
                    && let Some(idv) = prop(block, "id")
                    && js_truthy(idv)
                    && !tool_id_pattern_ok(idv)
                {
                    let new_id = match sanitize_tool_id_opt(idv) {
                        Some(v) => v,
                        None => json!(gen_tool_call_id(i, k, prop(block, "name"))?),
                    };
                    push_edit(
                        edits,
                        vec![
                            PathElem::Prop("messages"),
                            PathElem::Index(i),
                            PathElem::Prop("content"),
                            PathElem::Index(k),
                            PathElem::Prop("id"),
                        ],
                        new_id,
                    );
                }
                if btype.as_deref() == Some("tool_result")
                    && let Some(tuid) = prop(block, "tool_use_id")
                    && js_truthy(tuid)
                    && !tool_id_pattern_ok(tuid)
                {
                    let new_id = match sanitize_tool_id_opt(tuid) {
                        Some(v) => v,
                        None => json!(gen_tool_call_id(i, k, None)?),
                    };
                    push_edit(
                        edits,
                        vec![
                            PathElem::Prop("messages"),
                            PathElem::Index(i),
                            PathElem::Prop("content"),
                            PathElem::Index(k),
                            PathElem::Prop("tool_use_id"),
                        ],
                        new_id,
                    );
                }
            }
        }
    }
    Ok(())
}

/// One `tool_calls[j]` element of `ensureToolCallIds`.
fn ensure_tc_edits(i: usize, j: usize, tc: &Value, edits: &mut Vec<Edit>) -> Result<(), String> {
    if is_nullish(tc) {
        let name = if is_undef(tc) { "undefined" } else { "null" };
        return Err(format!(
            "TypeError: Cannot read properties of {name} (reading 'id')"
        ));
    }
    let idv = prop(tc, "id")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    // `!tc.id || !TOOL_ID_PATTERN.test(tc.id)` — falsy ids are regenerated too.
    if !js_truthy(&idv) || !tool_id_pattern_ok(&idv) {
        let new_id = match sanitize_tool_id_opt(&idv) {
            Some(v) => v,
            None => {
                let fn_name = prop(tc, "function").and_then(|f| prop(f, "name"));
                json!(gen_tool_call_id(i, j, fn_name)?)
            }
        };
        // `tc.id = …` throws on primitives (strict mode); RHS errors first.
        if !matches!(tc, Value::Object(_) | Value::Array(_)) {
            return Err(cannot_create_property("id", tc));
        }
        push_edit(
            edits,
            vec![
                PathElem::Prop("messages"),
                PathElem::Index(i),
                PathElem::Prop("tool_calls"),
                PathElem::Index(j),
                PathElem::Prop("id"),
            ],
            new_id,
        );
    }
    let typev = prop(tc, "type")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !js_truthy(&typev) {
        if !matches!(tc, Value::Object(_) | Value::Array(_)) {
            return Err(cannot_create_property("type", tc));
        }
        push_edit(
            edits,
            vec![
                PathElem::Prop("messages"),
                PathElem::Index(i),
                PathElem::Prop("tool_calls"),
                PathElem::Index(j),
                PathElem::Prop("type"),
            ],
            json!("function"),
        );
    }
    // `tc.function?.arguments && typeof … !== "string"` → JSON.stringify assign.
    if let Some(args) = prop(tc, "function").and_then(|f| prop(f, "arguments"))
        && js_truthy(args)
        && js_str(args).is_none()
    {
        let s = js_stringify_text(args)?;
        push_edit(
            edits,
            vec![
                PathElem::Prop("messages"),
                PathElem::Index(i),
                PathElem::Prop("tool_calls"),
                PathElem::Index(j),
                PathElem::Prop("function"),
                PathElem::Prop("arguments"),
            ],
            json!(s),
        );
    }
    Ok(())
}

/// Port of `ensureToolCallIds` (`toolCall.js`): returns `body` with the same
/// mutations applied (diff path).
pub fn ensure_tool_call_ids(body: Value) -> Result<Value, String> {
    let mut edits = Vec::new();
    collect_ensure_edits(&body, &mut edits)?;
    let mut body = body;
    for e in &edits {
        apply_edit(&mut body, e);
    }
    Ok(body)
}

/// Adapter export: `{ edits }` on success, `{ edits, error }` when the JS
/// source throws mid-mutation (partial edits must still be replayed).
pub fn ensure_tool_call_ids_edits(body: Value) -> Result<Value, String> {
    let mut edits = Vec::new();
    match collect_ensure_edits(&body, &mut edits) {
        Ok(()) => Ok(json!({ "edits": edits_to_json(&edits) })),
        Err(e) => Ok(json!({ "edits": edits_to_json(&edits), "error": e })),
    }
}

/// Port of `fallbackToolCallId` (`toolCall.js`): `call_<ts>` or
/// `call_<index>_<ts>`; `Date.now()` makes it nondeterministic.
pub fn fallback_tool_call_id(index: Value) -> Result<Value, String> {
    let now = now_millis();
    if is_undef(&index) {
        Ok(json!(format!("call_{now}")))
    } else {
        Ok(json!(format!("call_{}_{}", to_string_coerce(&index), now)))
    }
}

enum FixItem {
    Ref(usize),
    New(Value),
}

/// `fixMissingToolResponses` core: the new `messages` array as
/// original-reference / fresh-object items, in JS push order.
fn collect_fix_items(msgs: &[Value]) -> Result<Vec<FixItem>, String> {
    let mut items = Vec::new();
    for (i, msg) in msgs.iter().enumerate() {
        items.push(FixItem::Ref(i));
        let ids_v = get_tool_call_ids(msg.clone())?;
        let Value::Array(ids) = &ids_v else {
            continue;
        };
        if ids.is_empty() {
            continue;
        }
        // `nextMsg &&` — past-the-end reads as undefined (falsy).
        let Some(next) = msgs.get(i + 1) else {
            continue;
        };
        if !js_truthy(next) {
            continue;
        }
        let has = has_tool_results(next.clone(), ids_v.clone())?;
        if !js_truthy(&has) {
            for id in ids {
                let mut o = Map::new();
                o.insert("role".to_string(), json!("tool"));
                o.insert("tool_call_id".to_string(), id.clone());
                o.insert("content".to_string(), json!(""));
                items.push(FixItem::New(Value::Object(o)));
            }
        }
    }
    Ok(items)
}

/// Port of `fixMissingToolResponses` (`toolCall.js`): returns `body` with
/// `messages` replaced (diff path).
pub fn fix_missing_tool_responses(body: Value) -> Result<Value, String> {
    if is_nullish(&body) {
        let name = if is_undef(&body) { "undefined" } else { "null" };
        return Err(format!(
            "TypeError: Cannot read properties of {name} (reading 'messages')"
        ));
    }
    let Some(msgs) = body_messages(&body) else {
        return Ok(body);
    };
    let items = collect_fix_items(msgs)?;
    let arr: Vec<Value> = items
        .iter()
        .map(|it| match it {
            FixItem::Ref(i) => msgs[*i].clone(),
            FixItem::New(v) => v.clone(),
        })
        .collect();
    let mut body = body;
    if let Value::Object(m) = &mut body {
        m.insert("messages".to_string(), Value::Array(arr));
    }
    Ok(body)
}

/// Adapter export: `{ items }` — kept messages as `{"$ref": i}` wrappers the
/// JS adapter resolves against the original `body.messages` (identity).
pub fn fix_missing_tool_responses_edits(body: Value) -> Result<Value, String> {
    if is_nullish(&body) {
        let name = if is_undef(&body) { "undefined" } else { "null" };
        return Err(format!(
            "TypeError: Cannot read properties of {name} (reading 'messages')"
        ));
    }
    let Some(msgs) = body_messages(&body) else {
        return Ok(json!({}));
    };
    let items = collect_fix_items(msgs)?;
    Ok(json!({
        "items": items.iter().map(|it| match it {
            FixItem::Ref(i) => json!({ "$ref": i }),
            FixItem::New(v) => v.clone(),
        }).collect::<Vec<_>>(),
    }))
}

// ---------------------------------------------------------------------------
// modality.js — stripUnsupportedModalities. Mutates the source-format body;
// the JS adapter replays `edits` (`{"$ref": i}` items resolve against the
// array being replaced, preserving block identity).
// ---------------------------------------------------------------------------

const PH_CURRENT_VISION: &str = "[image omitted: model has no vision support]";
const PH_CURRENT_AUDIO: &str = "[audio omitted: model has no audio support]";
const PH_CURRENT_PDF: &str = "[file omitted: model has no document support]";
const PH_PREV_VISION: &str = "[Previous image omitted from context.]";
const PH_PREV_AUDIO: &str = "[Previous audio omitted from context.]";
const PH_PREV_PDF: &str = "[Previous file omitted from context.]";

fn placeholder(cap: &str, is_last: bool) -> &'static str {
    match (cap, is_last) {
        ("vision", true) => PH_CURRENT_VISION,
        ("audioInput", true) => PH_CURRENT_AUDIO,
        ("pdf", true) => PH_CURRENT_PDF,
        ("vision", false) => PH_PREV_VISION,
        ("audioInput", false) => PH_PREV_AUDIO,
        _ => PH_PREV_PDF,
    }
}

/// `caps[cap] === false` (strict).
fn cap_is_false(caps: &Value, cap: &str) -> bool {
    matches!(prop(caps, cap), Some(Value::Bool(false)))
}

/// `capForMime`: string mime -> required capability.
fn cap_for_mime(mime: &Value) -> Option<&'static str> {
    let m = js_str(mime)?;
    if m.starts_with("image/") {
        Some("vision")
    } else if m.starts_with("audio/") {
        Some("audioInput")
    } else if m == "application/pdf" {
        Some("pdf")
    } else {
        None
    }
}

/// `capForOpenAIBlock`: `block?.type` -> capability (null keeps the block).
fn cap_for_openai_block(block: &Value) -> Option<&'static str> {
    match prop(block, "type").and_then(js_str).as_deref() {
        Some("image_url") | Some("image") => Some("vision"),
        Some("input_audio") | Some("audio_url") => Some("audioInput"),
        Some("file") => Some("pdf"),
        _ => None,
    }
}

/// `capForClaudeBlock`.
fn cap_for_claude_block(block: &Value) -> Option<&'static str> {
    match prop(block, "type").and_then(js_str).as_deref() {
        Some("image") => Some("vision"),
        Some("document") => Some("pdf"),
        _ => None,
    }
}

/// The attachments filter predicate: keep = `!(A || B)` where
/// A = `a?.contentType?.startsWith("image/")`, B = url is a `data:image/` string.
fn attachment_keep(a: &Value) -> Result<bool, String> {
    let drop_a = match prop(a, "contentType") {
        None => false,
        Some(ct) if is_nullish(ct) => false,
        Some(ct) => match js_str(ct) {
            Some(s) => s.starts_with("image/"),
            None => {
                return Err("TypeError: a?.contentType?.startsWith is not a function".to_string());
            }
        },
    };
    let drop_b = prop(a, "url")
        .and_then(js_str)
        .is_some_and(|u| u.starts_with("data:image/"));
    Ok(!(drop_a || drop_b))
}

/// `p?.inlineData?.mimeType || p?.fileData?.mimeType` — first truthy wins.
fn gemini_part_mime(p: &Value) -> Option<Value> {
    let inline = prop(p, "inlineData").and_then(|d| prop(d, "mimeType"));
    let file = prop(p, "fileData").and_then(|d| prop(d, "mimeType"));
    match (inline, file) {
        (Some(a), Some(b)) => {
            if js_truthy(a) {
                Some(a.clone())
            } else {
                Some(b.clone())
            }
        }
        (Some(a), None) => {
            if js_truthy(a) {
                Some(a.clone())
            } else {
                None
            }
        }
        (None, Some(b)) => Some(b.clone()),
        (None, None) => None,
    }
}

/// Object property that is an array, or None.
fn array_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    match prop(v, key) {
        Some(Value::Array(a)) => Some(a),
        _ => None,
    }
}

/// Modality edits: whole-array replacements carry `items` (`{"$ref": i}` into
/// the old array, or fresh placeholder objects); `Delete` removes a key.
enum ModEdit {
    Delete(Vec<PathElem>),
    SetItems {
        path: Vec<PathElem>,
        items: Vec<Value>,
    },
}

fn path_elem_json(p: &PathElem) -> Value {
    match p {
        PathElem::Prop(s) => json!(s),
        PathElem::Index(i) => json!(i),
    }
}

fn mod_edits_to_json(edits: &[ModEdit]) -> Value {
    Value::Array(
        edits
            .iter()
            .map(|e| match e {
                ModEdit::Delete(path) => json!({
                    "op": "delete",
                    "path": path.iter().map(path_elem_json).collect::<Vec<_>>(),
                }),
                ModEdit::SetItems { path, items } => json!({
                    "op": "set",
                    "path": path.iter().map(path_elem_json).collect::<Vec<_>>(),
                    "items": items,
                }),
            })
            .collect(),
    )
}

/// Resolve `items` against the old array at `path`'s parent key.
fn resolve_items(old: &Value, items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .map(|it| {
            if let Value::Object(o) = it
                && o.len() == 1
                && let Some(idx) = o.get("$ref").and_then(Value::as_u64)
            {
                return old
                    .as_array()
                    .and_then(|a| a.get(idx as usize))
                    .cloned()
                    .unwrap_or(Value::Null);
            }
            it.clone()
        })
        .collect()
}

/// Apply recorded modality edits onto the owned `body` (plain-export path).
fn apply_mod_edit(body: &mut Value, e: &ModEdit) {
    let (path, items) = match e {
        ModEdit::Delete(path) => (path, None),
        ModEdit::SetItems { path, items } => (path, Some(items)),
    };
    let mut cur = body;
    for p in &path[..path.len() - 1] {
        cur = match p {
            PathElem::Prop(k) => match cur {
                Value::Object(m) => m.get_mut(*k).unwrap(),
                _ => unreachable!(),
            },
            PathElem::Index(i) => match cur {
                Value::Array(a) => &mut a[*i],
                _ => unreachable!(),
            },
        };
    }
    if let (PathElem::Prop(k), Value::Object(m)) = (&path[path.len() - 1], cur) {
        match items {
            None => js_delete_prop(m, k),
            Some(items) => {
                let old = m.get(*k).cloned().unwrap_or(Value::Null);
                js_set_prop(m, k, Value::Array(resolve_items(&old, items)));
            }
        }
    }
}

/// `filterBlocks` core: kept elements become `{"$ref": idx}` items, then one
/// placeholder per removed capability (Set insertion order) is appended.
fn filter_block_items(
    blocks: &[Value],
    cap_of: fn(&Value) -> Option<&'static str>,
    caps: &Value,
    is_last: bool,
    block_type: &str,
) -> Vec<Value> {
    let mut items = Vec::new();
    let mut removed: Vec<&'static str> = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        let cap = cap_of(block);
        if let Some(c) = cap
            && cap_is_false(caps, c)
        {
            if !removed.contains(&c) {
                removed.push(c);
            }
            continue;
        }
        items.push(json!({ "$ref": idx }));
    }
    for c in removed {
        let mut o = Map::new();
        o.insert("type".to_string(), json!(block_type));
        o.insert("text".to_string(), json!(placeholder(c, is_last)));
        items.push(Value::Object(o));
    }
    items
}

/// Shared gemini/antigravity parts filter; `prefix` is the edit path to
/// `contents` (`["contents"]` or `["request","contents"]`).
fn strip_parts_edits(
    contents: Option<&Vec<Value>>,
    caps: &Value,
    prefix: &[PathElem],
    edits: &mut Vec<ModEdit>,
) -> Result<(), String> {
    let Some(cs) = contents else {
        return Ok(());
    };
    let last = cs.len() as isize - 1;
    for (i, c) in cs.iter().enumerate() {
        if is_nullish(c) {
            let name = if is_undef(c) { "undefined" } else { "null" };
            return Err(format!(
                "TypeError: Cannot read properties of {name} (reading 'parts')"
            ));
        }
        let Some(parts) = array_prop(c, "parts") else {
            continue;
        };
        let mut out = Vec::new();
        let mut removed: Vec<&'static str> = Vec::new();
        for (idx, p) in parts.iter().enumerate() {
            let cap = gemini_part_mime(p).as_ref().and_then(cap_for_mime);
            if let Some(cn) = cap
                && cap_is_false(caps, cn)
            {
                if !removed.contains(&cn) {
                    removed.push(cn);
                }
                continue;
            }
            out.push(json!({ "$ref": idx }));
        }
        for cn in removed {
            let mut o = Map::new();
            o.insert(
                "text".to_string(),
                json!(placeholder(cn, i as isize == last)),
            );
            out.push(Value::Object(o));
        }
        let mut path = prefix.to_vec();
        path.push(PathElem::Index(i));
        path.push(PathElem::Prop("parts"));
        edits.push(ModEdit::SetItems { path, items: out });
    }
    Ok(())
}

/// `stripOpenAI` (also the `default:` case).
fn strip_openai_edits(body: &Value, caps: &Value, edits: &mut Vec<ModEdit>) -> Result<(), String> {
    let Some(msgs) = array_prop(body, "messages") else {
        return Ok(());
    };
    let last = msgs.len() as isize - 1;
    for (i, msg) in msgs.iter().enumerate() {
        let is_last = i as isize == last;
        let base = vec![PathElem::Prop("messages"), PathElem::Index(i)];
        // First property read is `msg.images` only when vision is stripped;
        // otherwise it is `msg.content` — nullish msg errors differ.
        if cap_is_false(caps, "vision") {
            if is_nullish(msg) {
                let name = if is_undef(msg) { "undefined" } else { "null" };
                return Err(format!(
                    "TypeError: Cannot read properties of {name} (reading 'images')"
                ));
            }
            if matches!(prop(msg, "images"), Some(Value::Array(_))) {
                let mut p = base.clone();
                p.push(PathElem::Prop("images"));
                edits.push(ModEdit::Delete(p));
            }
            for key in ["experimental_attachments", "attachments"] {
                if let Some(old) = array_prop(msg, key) {
                    let mut items = Vec::with_capacity(old.len());
                    for (idx, a) in old.iter().enumerate() {
                        if attachment_keep(a)? {
                            items.push(json!({ "$ref": idx }));
                        }
                    }
                    let mut p = base.clone();
                    p.push(PathElem::Prop(key));
                    edits.push(ModEdit::SetItems { path: p, items });
                }
            }
        }
        if is_nullish(msg) {
            let name = if is_undef(msg) { "undefined" } else { "null" };
            return Err(format!(
                "TypeError: Cannot read properties of {name} (reading 'content')"
            ));
        }
        let Some(blocks) = array_prop(msg, "content") else {
            continue;
        };
        let items = filter_block_items(blocks, cap_for_openai_block, caps, is_last, "text");
        let mut p = base;
        p.push(PathElem::Prop("content"));
        edits.push(ModEdit::SetItems { path: p, items });
    }
    Ok(())
}

/// `stripClaude`.
fn strip_claude_edits(body: &Value, caps: &Value, edits: &mut Vec<ModEdit>) -> Result<(), String> {
    let Some(msgs) = array_prop(body, "messages") else {
        return Ok(());
    };
    let last = msgs.len() as isize - 1;
    for (i, msg) in msgs.iter().enumerate() {
        if is_nullish(msg) {
            let name = if is_undef(msg) { "undefined" } else { "null" };
            return Err(format!(
                "TypeError: Cannot read properties of {name} (reading 'content')"
            ));
        }
        let Some(blocks) = array_prop(msg, "content") else {
            continue;
        };
        let items = filter_block_items(
            blocks,
            cap_for_claude_block,
            caps,
            i as isize == last,
            "text",
        );
        edits.push(ModEdit::SetItems {
            path: vec![
                PathElem::Prop("messages"),
                PathElem::Index(i),
                PathElem::Prop("content"),
            ],
            items,
        });
    }
    Ok(())
}

/// `stripResponses` — inline filter + `input_text` placeholders.
fn strip_responses_edits(
    body: &Value,
    caps: &Value,
    edits: &mut Vec<ModEdit>,
) -> Result<(), String> {
    let Some(items_arr) = array_prop(body, "input") else {
        return Ok(());
    };
    let last = items_arr.len() as isize - 1;
    for (i, item) in items_arr.iter().enumerate() {
        if is_nullish(item) {
            let name = if is_undef(item) { "undefined" } else { "null" };
            return Err(format!(
                "TypeError: Cannot read properties of {name} (reading 'content')"
            ));
        }
        let Some(blocks) = array_prop(item, "content") else {
            continue;
        };
        let mut out = Vec::new();
        let mut removed: Vec<&'static str> = Vec::new();
        for (idx, b) in blocks.iter().enumerate() {
            let t = prop(b, "type").and_then(js_str);
            let cap = match t.as_deref() {
                Some("input_image") => Some("vision"),
                Some("input_file") => Some("pdf"),
                _ => None,
            };
            if let Some(c) = cap
                && cap_is_false(caps, c)
            {
                if !removed.contains(&c) {
                    removed.push(c);
                }
                continue;
            }
            out.push(json!({ "$ref": idx }));
        }
        for c in removed {
            let mut o = Map::new();
            o.insert("type".to_string(), json!("input_text"));
            o.insert(
                "text".to_string(),
                json!(placeholder(c, i as isize == last)),
            );
            out.push(Value::Object(o));
        }
        edits.push(ModEdit::SetItems {
            path: vec![
                PathElem::Prop("input"),
                PathElem::Index(i),
                PathElem::Prop("content"),
            ],
            items: out,
        });
    }
    Ok(())
}

/// `stripUnsupportedModalities` core: returns the JS boolean result; edits
/// are recorded for the adapter (mutations happen progressively in JS, so on
/// a throw the partial edits are kept next to the error).
fn collect_modality_edits(
    body: &Value,
    source_format: &Value,
    caps: &Value,
    edits: &mut Vec<ModEdit>,
) -> Result<bool, String> {
    if !js_truthy(body) || !js_truthy(caps) {
        return Ok(false);
    }
    // Fast exit: model supports everything we'd strip.
    if !cap_is_false(caps, "vision")
        && !cap_is_false(caps, "audioInput")
        && !cap_is_false(caps, "pdf")
    {
        return Ok(false);
    }
    let fmt = js_str(source_format).unwrap_or_default();
    match fmt.as_str() {
        "claude" => strip_claude_edits(body, caps, edits)?,
        "openai-responses" | "openai-response" | "codex" => {
            strip_responses_edits(body, caps, edits)?
        }
        "gemini" | "gemini-cli" | "vertex" => strip_parts_edits(
            array_prop(body, "contents"),
            caps,
            &[PathElem::Prop("contents")],
            edits,
        )?,
        "antigravity" => {
            let contents = prop(body, "request").and_then(|r| array_prop(r, "contents"));
            strip_parts_edits(
                contents,
                caps,
                &[PathElem::Prop("request"), PathElem::Prop("contents")],
                edits,
            )?;
        }
        _ => strip_openai_edits(body, caps, edits)?,
    }
    Ok(true)
}

/// Port of `stripUnsupportedModalities` (diff path): returns the boolean;
/// edits are applied to the owned body and discarded.
pub fn strip_unsupported_modalities(
    body: Value,
    source_format: Value,
    caps: Value,
) -> Result<Value, String> {
    let mut edits = Vec::new();
    let result = collect_modality_edits(&body, &source_format, &caps, &mut edits)?;
    let mut body = body;
    for e in &edits {
        apply_mod_edit(&mut body, e);
    }
    Ok(json!(result))
}

/// Adapter export: `{ result, edits }` on success, `{ edits, error }` on a
/// mid-mutation throw (partial edits replay first, like the JS source).
pub fn strip_unsupported_modalities_edits(
    body: Value,
    source_format: Value,
    caps: Value,
) -> Result<Value, String> {
    let mut edits = Vec::new();
    match collect_modality_edits(&body, &source_format, &caps, &mut edits) {
        Ok(result) => Ok(json!({
            "result": result,
            "edits": mod_edits_to_json(&edits),
        })),
        Err(e) => Ok(json!({
            "edits": mod_edits_to_json(&edits),
            "error": e,
        })),
    }
}

// ---------------------------------------------------------------------------
// paramSupport.js — stripUnsupportedParams. Mutates `body` in place and
// returns it; the JS adapter replays `edits` (`{"op":"delete"|"set"}`). The
// capability-table dependency (`getCapabilitiesForModel().maxOutput`) is
// supplied by the JS adapter as `model_max_output`; the plain diff export
// treats it as unavailable (documented — recorded cases avoid the
// modelCeiling<cap divergence window).
// ---------------------------------------------------------------------------

static RE_PARAM_CLAUDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)claude").unwrap());
static RE_PARAM_GPT54: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)gpt-5\.4").unwrap());
static RE_PARAM_CLAUDE_46: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)claude.*(opus|sonnet).*4\.6").unwrap());
static RE_PARAM_GLM5: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)glm-5").unwrap());
static RE_PARAM_KIMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)kimi").unwrap());
static RE_PARAM_DEEPSEEK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^deepseek").unwrap());

/// `typeof v === "number"` and finite — `$num` markers count as numbers.
fn js_finite_number(v: &Value) -> Option<f64> {
    let f = js_values::js::as_number(v)?;
    f.is_finite().then_some(f)
}

/// `body[key] = ceiling` number emission: integers stay integers.
fn js_num_json(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
        json!(f as i64)
    } else {
        json!(f)
    }
}

#[derive(Clone)]
enum ParamEdit {
    Delete(Vec<PathElem>),
    Set { path: Vec<PathElem>, value: Value },
}

fn param_edits_to_json(edits: &[ParamEdit]) -> Value {
    Value::Array(
        edits
            .iter()
            .map(|e| match e {
                ParamEdit::Delete(path) => json!({
                    "op": "delete",
                    "path": path.iter().map(path_elem_json).collect::<Vec<_>>(),
                }),
                ParamEdit::Set { path, value } => json!({
                    "op": "set",
                    "path": path.iter().map(path_elem_json).collect::<Vec<_>>(),
                    "value": value,
                }),
            })
            .collect(),
    )
}

/// Value at a path inside `work` (read helper for the sequential simulation).
fn val_at<'a>(v: &'a Value, path: &[PathElem]) -> Option<&'a Value> {
    let mut cur = v;
    for p in path {
        cur = match p {
            PathElem::Prop(k) => prop(cur, k)?,
            PathElem::Index(i) => cur.as_array()?.get(*i)?,
        };
    }
    Some(cur)
}

/// Apply one param edit onto the working clone (keeps later rule reads exact).
fn apply_param_edit(work: &mut Value, e: &ParamEdit) {
    let (path, value) = match e {
        ParamEdit::Delete(path) => (path, None),
        ParamEdit::Set { path, value } => (path, Some(value)),
    };
    let mut cur = work;
    for p in &path[..path.len() - 1] {
        cur = match p {
            PathElem::Prop(k) => match cur {
                Value::Object(m) => m.get_mut(*k).unwrap(),
                _ => unreachable!(),
            },
            PathElem::Index(i) => match cur {
                Value::Array(a) => &mut a[*i],
                _ => unreachable!(),
            },
        };
    }
    if let (PathElem::Prop(k), Value::Object(m)) = (&path[path.len() - 1], cur) {
        match value {
            None => js_delete_prop(m, k),
            Some(v) => js_set_prop(m, k, v.clone()),
        }
    }
}

/// JS `obj[key] = value`: an existing key keeps its position; `Map::insert`
/// would move it to the end.
fn js_set_prop(m: &mut Map<String, Value>, k: &str, v: Value) {
    if m.contains_key(k) {
        let mut nm = Map::with_capacity(m.len());
        for (ek, ev) in m.iter() {
            if ek == k {
                nm.insert(ek.clone(), v.clone());
            } else {
                nm.insert(ek.clone(), ev.clone());
            }
        }
        *m = nm;
    } else {
        m.insert(k.to_string(), v);
    }
}

/// JS `delete obj[key]`: remaining keys keep their order; `Map::remove`
/// swap-removes (last key fills the slot).
fn js_delete_prop(m: &mut Map<String, Value>, k: &str) {
    if m.contains_key(k) {
        let old = std::mem::take(m);
        for (ek, ev) in old {
            if ek != k {
                m.insert(ek, ev);
            }
        }
    }
}

/// One STRIP_RULES entry. `provider: None` matches any provider.
struct StripRule {
    provider: Option<&'static str>,
    /// Regex id or the github-claude predicate.
    match_kind: u8,
    drop_top: &'static [&'static str],
    rename_params: &'static [(&'static str, &'static str)],
    drop_msg: &'static [&'static str],
    rename_msg: &'static [(&'static str, &'static str)],
    flatten: bool,
    clamp_model: bool,
    max_cap: Option<f64>,
}

const M_ANY: u8 = 0;
const M_CLAUDE: u8 = 1;
const M_GPT54: u8 = 2;
const M_GH_CLAUDE: u8 = 3;
const M_GLM5: u8 = 4;
const M_KIMI: u8 = 5;
const M_DEEPSEEK: u8 = 6;

const RULES: &[StripRule] = &[
    StripRule {
        provider: None,
        match_kind: M_CLAUDE,
        drop_top: &["temperature"],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("github"),
        match_kind: M_GPT54,
        drop_top: &["temperature"],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("github"),
        match_kind: M_GH_CLAUDE,
        drop_top: &["thinking", "reasoning_effort"],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("cloudflare-ai"),
        match_kind: M_ANY,
        drop_top: &[],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: true,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("volcengine-ark"),
        match_kind: M_GLM5,
        drop_top: &[],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: true,
        max_cap: None,
    },
    StripRule {
        provider: Some("volcengine-ark"),
        match_kind: M_KIMI,
        drop_top: &[],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: true,
        max_cap: Some(32768.0),
    },
    StripRule {
        provider: Some("groq"),
        match_kind: M_ANY,
        drop_top: &[],
        rename_params: &[],
        drop_msg: &["reasoning_content", "reasoning", "reasoning_details"],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("mistral"),
        match_kind: M_ANY,
        drop_top: &[],
        rename_params: &[],
        drop_msg: &["reasoning_content", "reasoning", "reasoning_details"],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("cerebras"),
        match_kind: M_ANY,
        drop_top: &[],
        rename_params: &[],
        drop_msg: &["reasoning_content", "reasoning", "reasoning_details"],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("nvidia"),
        match_kind: M_ANY,
        drop_top: &[
            "client_metadata",
            "prompt_cache_key",
            "service_tier",
            "anthropic_beta",
            "thinking_budget",
            "user_id",
            "custom_field",
        ],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[("reasoning", "reasoning_content")],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("opencode-go"),
        match_kind: M_DEEPSEEK,
        drop_top: &["response_format"],
        rename_params: &[],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
    StripRule {
        provider: Some("openai"),
        match_kind: M_ANY,
        drop_top: &[],
        rename_params: &[("max_tokens", "max_completion_tokens")],
        drop_msg: &[],
        rename_msg: &[],
        flatten: false,
        clamp_model: false,
        max_cap: None,
    },
];

/// `matches(rule, model)` — regex `.test`/`predicate` over ToString(model).
fn rule_matches(kind: u8, model_str: &str) -> bool {
    match kind {
        M_ANY => true,
        M_CLAUDE => RE_PARAM_CLAUDE.is_match(model_str),
        M_GPT54 => RE_PARAM_GPT54.is_match(model_str),
        M_GH_CLAUDE => {
            RE_PARAM_CLAUDE.is_match(model_str) && !RE_PARAM_CLAUDE_46.is_match(model_str)
        }
        M_GLM5 => RE_PARAM_GLM5.is_match(model_str),
        M_KIMI => RE_PARAM_KIMI.is_match(model_str),
        M_DEEPSEEK => RE_PARAM_DEEPSEEK.is_match(model_str),
        _ => false,
    }
}

/// `stripUnsupportedParams` core. `model_max_output` is the JS adapter's
/// `getCapabilitiesForModel(provider, model).maxOutput` (None = unavailable,
/// matching a non-finite ceiling). Mutations are applied to `work` as they
/// are recorded so later rules read post-mutation state.
fn collect_param_edits(
    provider: &Value,
    model: &Value,
    body: &Value,
    model_max_output: Option<f64>,
    edits: &mut Vec<ParamEdit>,
) -> Result<Value, String> {
    // `if (!model || !body || typeof body !== "object") return body;`
    if !js_truthy(model) || !js_truthy(body) {
        return Ok(body.clone());
    }
    if !matches!(body, Value::Object(_) | Value::Array(_)) {
        return Ok(body.clone());
    }
    let mut work = body.clone();
    let model_str = to_string_coerce(model);
    for rule in RULES {
        if let Some(p) = rule.provider
            && js_str(provider).as_deref() != Some(p)
        {
            continue;
        }
        if !rule_matches(rule.match_kind, &model_str) {
            continue;
        }
        // renameParams: `body[from] === undefined` skips; target kept if set.
        for &(from, to) in rule.rename_params {
            if prop(&work, from).is_none() {
                continue;
            }
            if prop(&work, to).is_none() {
                let v = prop(&work, from).cloned().unwrap_or(Value::Null);
                let e = ParamEdit::Set {
                    path: vec![PathElem::Prop(to)],
                    value: v,
                };
                apply_param_edit(&mut work, &e);
                edits.push(e);
            }
            let e = ParamEdit::Delete(vec![PathElem::Prop(from)]);
            apply_param_edit(&mut work, &e);
            edits.push(e);
        }
        // drop: `body[key] !== undefined` → delete.
        for &key in rule.drop_top {
            if prop(&work, key).is_some() {
                let e = ParamEdit::Delete(vec![PathElem::Prop(key)]);
                apply_param_edit(&mut work, &e);
                edits.push(e);
            }
        }
        // Message-field rules, gated on `Array.isArray(body.messages)`.
        if !(rule.rename_msg.is_empty() && rule.drop_msg.is_empty())
            && let Some(msgs) = array_prop(&work, "messages")
        {
            let n = msgs.len();
            for i in 0..n {
                let base = vec![PathElem::Prop("messages"), PathElem::Index(i)];
                // `!msg || msg.role !== "assistant"` → skip.
                let msg = val_at(&work, &base).cloned().unwrap_or(Value::Null);
                if !js_truthy(&msg) {
                    continue;
                }
                if prop(&msg, "role").and_then(js_str).as_deref() != Some("assistant") {
                    continue;
                }
                for &(from, to) in rule.rename_msg {
                    let from_path = {
                        let mut p = base.clone();
                        p.push(PathElem::Prop(from));
                        p
                    };
                    if val_at(&work, &from_path).is_none() {
                        continue;
                    }
                    let to_path = {
                        let mut p = base.clone();
                        p.push(PathElem::Prop(to));
                        p
                    };
                    let existing = val_at(&work, &to_path);
                    let should_set = match existing {
                        None => true,
                        Some(Value::Null) => true,
                        Some(v) => js_str(v).is_some_and(|s| js_trim(&s).is_empty()),
                    };
                    if should_set {
                        let v = val_at(&work, &from_path).cloned().unwrap_or(Value::Null);
                        let e = ParamEdit::Set {
                            path: to_path.clone(),
                            value: v,
                        };
                        apply_param_edit(&mut work, &e);
                        edits.push(e);
                    }
                    let e = ParamEdit::Delete(from_path);
                    apply_param_edit(&mut work, &e);
                    edits.push(e);
                }
                for &key in rule.drop_msg {
                    let mut p = base.clone();
                    p.push(PathElem::Prop(key));
                    if val_at(&work, &p).is_some() {
                        let e = ParamEdit::Delete(p);
                        apply_param_edit(&mut work, &e);
                        edits.push(e);
                    }
                }
            }
        }
        // flattenContent (cloudflare-ai): content array → joined text.
        if rule.flatten
            && let Some(msgs) = array_prop(&work, "messages")
        {
            let n = msgs.len();
            for i in 0..n {
                let base = vec![PathElem::Prop("messages"), PathElem::Index(i)];
                let msg = val_at(&work, &base).cloned().unwrap_or(Value::Null);
                if !js_truthy(&msg) {
                    continue;
                }
                let Some(blocks) = array_prop(&msg, "content") else {
                    continue;
                };
                let mut joined = String::new();
                for b in blocks.iter() {
                    let text = match (prop(b, "type").and_then(js_str), prop(b, "text")) {
                        (Some(t), Some(txt)) if t == "text" => js_str(txt).unwrap_or_default(),
                        _ => String::new(),
                    };
                    joined.push_str(&text);
                }
                let mut p = base;
                p.push(PathElem::Prop("content"));
                let e = ParamEdit::Set {
                    path: p,
                    value: json!(joined),
                };
                apply_param_edit(&mut work, &e);
                edits.push(e);
            }
        }
        // Output-token clamp.
        if rule.clamp_model || rule.max_cap.is_some() {
            let mut candidates: Vec<f64> = Vec::new();
            if rule.clamp_model
                && let Some(mc) = model_max_output
                && mc.is_finite()
                && mc > 0.0
            {
                candidates.push(mc);
            }
            if let Some(cap) = rule.max_cap
                && cap.is_finite()
                && cap > 0.0
            {
                candidates.push(cap);
            }
            if !candidates.is_empty() {
                let ceiling = candidates.iter().copied().fold(f64::INFINITY, f64::min);
                for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
                    let Some(v) = prop(&work, key) else {
                        continue;
                    };
                    let Some(f) = js_finite_number(v) else {
                        continue;
                    };
                    if f > ceiling {
                        let e = ParamEdit::Set {
                            path: vec![PathElem::Prop(key)],
                            value: js_num_json(ceiling),
                        };
                        apply_param_edit(&mut work, &e);
                        edits.push(e);
                    }
                }
            }
        }
    }
    Ok(work)
}

/// Port of `stripUnsupportedParams` (diff path): returns the mutated body.
/// `model_max_output` is unavailable here (see module note).
pub fn strip_unsupported_params(
    provider: Value,
    model: Value,
    body: Value,
) -> Result<Value, String> {
    let mut edits = Vec::new();
    collect_param_edits(&provider, &model, &body, None, &mut edits)
}

/// Adapter export: `{ edits }` — the JS wrapper replays them onto `body`
/// and returns `body` (the JS fn's return value). `model_max_output` is the
/// adapter-computed `getCapabilitiesForModel(provider, model).maxOutput`
/// (JSON number or null).
pub fn strip_unsupported_params_edits(
    provider: Value,
    model: Value,
    body: Value,
    model_max_output: Value,
) -> Result<Value, String> {
    let ceiling = match &model_max_output {
        Value::Null => None,
        v => js_finite_number(v),
    };
    let mut edits = Vec::new();
    collect_param_edits(&provider, &model, &body, ceiling, &mut edits)?;
    Ok(json!({ "edits": param_edits_to_json(&edits) }))
}

// ---------------------------------------------------------------------------
// thinkingUnified.js — applyThinking. Mutates `body` in place and returns it;
// the JS adapter computes `getCapabilitiesForModel`/`getThinkingLevels`/
// PROVIDERS lookups (capability tables stay in JS) and replays `edits`
// (`{"op":"delete"|"set","path","value"}`). `deps` carries
// { caps, supportedLevels, transportFmt, providerFmt }.
// ---------------------------------------------------------------------------

static RE_THINK_CLAUDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)claude").unwrap());

/// FORMAT_TO_NATIVE: wire format -> native thinking format.
fn format_to_native(fmt: &str) -> Option<&'static str> {
    Some(match fmt {
        "openai" | "openai-responses" | "openai-response" | "codex" => "openai",
        "claude" => "claude-budget",
        "gemini" | "gemini-cli" | "vertex" | "antigravity" => "gemini-budget",
        "kiro" => "kiro",
        "commandcode" => "commandcode",
        _ => return None,
    })
}

const NATIVE_ONLY: &[&str] = &[
    "gemini-level",
    "gemini-budget",
    "claude-budget",
    "claude-adaptive",
    "kiro",
];

/// `isOpenAICompatibleNode`: `String(provider || "").startsWith(...)`.
fn is_openai_compatible_node(provider: &Value) -> bool {
    let s = if js_truthy(provider) {
        to_string_coerce(provider)
    } else {
        String::new()
    };
    s.starts_with("openai-compatible-")
}

/// `hasOwnProperty`-style check at a path (includes undefined-valued keys,
/// which `delete` still removes).
fn has_own_at(v: &Value, path: &[PathElem]) -> bool {
    let mut cur = v;
    for p in &path[..path.len() - 1] {
        cur = match p {
            PathElem::Prop(k) => match cur {
                Value::Object(m) => match m.get(*k) {
                    Some(x) => x,
                    None => return false,
                },
                _ => return false,
            },
            PathElem::Index(i) => match cur {
                Value::Array(a) => match a.get(*i) {
                    Some(x) => x,
                    None => return false,
                },
                _ => return false,
            },
        };
    }
    match (&path[path.len() - 1], cur) {
        (PathElem::Prop(k), Value::Object(m)) => m.contains_key(*k),
        (PathElem::Index(i), Value::Array(a)) => *i < a.len(),
        _ => false,
    }
}

fn push_think_delete(work: &mut Value, edits: &mut Vec<ParamEdit>, path: Vec<PathElem>) {
    if has_own_at(work, &path) {
        let e = ParamEdit::Delete(path);
        apply_param_edit(work, &e);
        edits.push(e);
    }
}

fn push_think_set(work: &mut Value, edits: &mut Vec<ParamEdit>, path: Vec<PathElem>, value: Value) {
    let e = ParamEdit::Set { path, value };
    apply_param_edit(work, &e);
    edits.push(e);
}

/// `supportedLevels?.includes(needle)` — Array -> strict match; String ->
/// substring `includes`; anything else -> falsy.
fn js_includes(haystack: &Value, needle: &Value) -> bool {
    match haystack {
        Value::Array(a) => a.iter().any(|v| js_strict_eq(v, needle)),
        Value::String(s) => {
            if let Some(n) = js_str(needle) {
                s.contains(&n)
            } else {
                false
            }
        }
        _ => false,
    }
}

/// `toBudget(cfg, range)` -> Some(budget) or None (JS `undefined`).
/// `Some(-1.0)` is the "auto" sentinel.
fn think_to_budget(cfg: &Value, range: Option<&Value>) -> Option<f64> {
    let mode = prop(cfg, "mode").and_then(js_str);
    let budget: Option<f64> = match mode.as_deref() {
        Some("budget") => prop(cfg, "budget").and_then(js_finite_number),
        Some("level") => {
            let lvl = prop(cfg, "level").cloned().unwrap_or(Value::Null);
            effort_to_budget(lvl)
                .ok()
                .and_then(|v| js_finite_number(&v))
        }
        Some("auto") => return Some(-1.0),
        _ => None,
    };
    let b = budget?;
    if let Some(r) = range {
        let mut b = b;
        for (key, is_min) in [("min", true), ("max", false)] {
            if let Some(bound) = prop(r, key).filter(|v| !is_nullish(v)) {
                let bv = js_to_number(bound);
                if (is_min && b < bv) || (!is_min && b > bv) {
                    b = bv;
                }
            }
        }
        return Some(b);
    }
    Some(b)
}

/// `toLevel(cfg)` -> level Value (string / null / passthrough).
fn think_to_level(cfg: &Value) -> Value {
    let mode = prop(cfg, "mode").and_then(js_str);
    match mode.as_deref() {
        Some("level") => prop(cfg, "level").cloned().unwrap_or(Value::Null),
        Some("budget") => {
            let b = prop(cfg, "budget").cloned().unwrap_or(Value::Null);
            match budget_to_level(b) {
                Ok(v) if js_truthy(&v) => v,
                _ => json!("medium"),
            }
        }
        Some("auto") => json!("auto"),
        _ => Value::Null,
    }
}

/// `normalizeOpenAILevel(level, supportedLevels)`.
fn normalize_openai_level(level: &Value, supported: &Value) -> Value {
    let ls = js_str(level);
    if ls.as_deref() != Some("max") && ls.as_deref() != Some("ultra") {
        return level.clone();
    }
    if js_includes(supported, level) {
        return level.clone();
    }
    if ls.as_deref() == Some("ultra") && js_includes(supported, &json!("max")) {
        return json!("max");
    }
    json!("xhigh")
}

/// `toGeminiThinkingLevel(cfg)` -> level string.
fn to_gemini_thinking_level(cfg: &Value) -> String {
    let mode = prop(cfg, "mode").and_then(js_str);
    // `(toLevel(cfg) || "high")` — truthy passthrough, effortToThinkingLevel
    // coerces via ToString internally.
    let raw = if mode.as_deref() == Some("auto") {
        json!("high")
    } else {
        let l = think_to_level(cfg);
        if js_truthy(&l) { l } else { json!("high") }
    };
    effort_to_thinking_level(raw)
        .ok()
        .and_then(|v| js_str(&v))
        .unwrap_or_else(|| "high".to_string())
}

/// `toKimiReasoningEffort(cfg)` -> Option<String> (JS null -> None).
fn to_kimi_reasoning_effort(cfg: &Value) -> Option<String> {
    let level = think_to_level(cfg);
    let ls = js_str(&level)?;
    Some(match ls.as_str() {
        "auto" => "high".to_string(),
        "minimal" => "low".to_string(),
        "xhigh" => "max".to_string(),
        "low" | "medium" | "high" | "max" => ls,
        _ => return None,
    })
}

fn gemini_level_output_floor(level: &str) -> i64 {
    match level {
        "minimal" => 4096,
        "low" => 8192,
        "medium" => 16384,
        _ => 65535,
    }
}

/// `geminiBudgetOutputFloor(budget)` — budget is already `?? -1` resolved.
fn gemini_budget_output_floor(budget: f64) -> i64 {
    if budget == -1.0 || !budget.is_finite() {
        return 32768;
    }
    if budget <= 1024.0 {
        8192
    } else if budget <= 8192.0 {
        16384
    } else if budget <= 24576.0 {
        32768
    } else {
        65535
    }
}

/// `getGeminiGenerationConfig(body)` — returns the gc base path, emitting the
/// `{}` creation edit when the slot is missing/falsy/non-object.
fn gemini_gc_base(work: &mut Value, edits: &mut Vec<ParamEdit>) -> Vec<PathElem> {
    let use_req = prop(work, "request")
        .is_some_and(|r| js_truthy(r) && matches!(r, Value::Object(_) | Value::Array(_)));
    let base: Vec<PathElem> = if use_req {
        vec![
            PathElem::Prop("request"),
            PathElem::Prop("generationConfig"),
        ]
    } else {
        vec![PathElem::Prop("generationConfig")]
    };
    let needs_create = match val_at(work, &base) {
        Some(v) => !(js_truthy(v) && matches!(v, Value::Object(_) | Value::Array(_))),
        None => true,
    };
    if needs_create {
        push_think_set(work, edits, base.clone(), json!({}));
    }
    base
}

/// `setGeminiThinking(body, tc)`.
fn set_gemini_thinking(work: &mut Value, edits: &mut Vec<ParamEdit>, tc: Value) {
    let base = gemini_gc_base(work, edits);
    let mut p = base;
    p.push(PathElem::Prop("thinkingConfig"));
    push_think_set(work, edits, p, tc);
}

/// `ensureGeminiOutputFloor(body, floor, caps)`.
fn ensure_gemini_output_floor(
    work: &mut Value,
    edits: &mut Vec<ParamEdit>,
    floor: i64,
    caps: &Value,
) {
    let cap = prop(caps, "maxOutput")
        .and_then(js_finite_number)
        .unwrap_or(floor as f64);
    let target = (floor as f64).min(cap);
    let base = gemini_gc_base(work, edits);
    let mut p = base.clone();
    p.push(PathElem::Prop("maxOutputTokens"));
    let current = val_at(work, &p).map(js_to_number).unwrap_or(f64::NAN);
    if !current.is_finite() || current < target {
        let mut p2 = base;
        p2.push(PathElem::Prop("maxOutputTokens"));
        push_think_set(work, edits, p2, js_num_json(target));
    }
}

/// `stripAll(body)` — unconditional JS `delete`s recorded only when the own
/// key exists (delete of an absent key is a no-op).
fn think_strip_all(work: &mut Value, edits: &mut Vec<ParamEdit>) {
    for k in [
        "thinking",
        "reasoning_effort",
        "reasoning",
        "thinkingConfig",
        "enable_thinking",
        "thinking_budget",
        "output_config",
    ] {
        push_think_delete(work, edits, vec![PathElem::Prop(k)]);
    }
    // `if (body.generationConfig) delete body.generationConfig.thinkingConfig`
    if prop(work, "generationConfig").is_some_and(js_truthy) {
        push_think_delete(
            work,
            edits,
            vec![
                PathElem::Prop("generationConfig"),
                PathElem::Prop("thinkingConfig"),
            ],
        );
    }
    // `if (body.request?.generationConfig) delete ...thinkingConfig`
    let req_gc = prop(work, "request")
        .filter(|r| !is_nullish(r))
        .and_then(|r| prop(r, "generationConfig"));
    if req_gc.is_some_and(js_truthy) {
        push_think_delete(
            work,
            edits,
            vec![
                PathElem::Prop("request"),
                PathElem::Prop("generationConfig"),
                PathElem::Prop("thinkingConfig"),
            ],
        );
    }
    // `if (body.params && typeof body.params === "object")`
    if prop(work, "params")
        .is_some_and(|p| js_truthy(p) && matches!(p, Value::Object(_) | Value::Array(_)))
    {
        for k in ["reasoning_effort", "thinking"] {
            push_think_delete(
                work,
                edits,
                vec![PathElem::Prop("params"), PathElem::Prop(k)],
            );
        }
    }
}

/// `resolveFormat(targetFormat, model, provider)` — provider lookups arrive
/// via `deps` (`transportFmt`, `providerFmt`); caps.thinkingFormat via `caps`.
fn resolve_thinking_format(target_format: &Value, caps: &Value, deps: &Value) -> Value {
    if js_str(target_format).as_deref() == Some("commandcode") {
        return json!("commandcode");
    }
    for key in ["transportFmt", "providerFmt"] {
        if let Some(v) = prop(deps, key)
            && js_truthy(v)
        {
            return v.clone();
        }
    }
    let is_openai_wire = matches!(
        js_str(target_format).as_deref(),
        Some("openai") | Some("openai-responses")
    );
    if let Some(cf) = prop(caps, "thinkingFormat")
        && js_truthy(cf)
    {
        let native_only = js_str(cf).is_some_and(|s| NATIVE_ONLY.contains(&s.as_str()));
        if !(is_openai_wire && native_only) {
            return cf.clone();
        }
    }
    match js_str(target_format).as_deref().and_then(format_to_native) {
        Some(f) => json!(f),
        None => json!("openai"),
    }
}

/// Build `{ type: "enabled", budget_tokens: X, ...(display) }` with JS
/// literal key order (type, then budget_tokens, then display).
fn thinking_enabled_obj(budget_tokens: Option<f64>, display: &Value) -> Value {
    let mut m = Map::new();
    m.insert("type".to_string(), json!("enabled"));
    if let Some(b) = budget_tokens {
        m.insert("budget_tokens".to_string(), js_num_json(b));
    }
    if js_truthy(display) {
        m.insert("display".to_string(), display.clone());
    }
    Value::Object(m)
}

/// `budget || 8192` — JS `||` on the toBudget result.
fn budget_or_8192(budget: Option<f64>) -> f64 {
    match budget {
        Some(b) if b != 0.0 && !b.is_nan() => b,
        _ => 8192.0,
    }
}

/// `applyFormat(fmt, body, cfg, caps, supportedLevels, display, model,
/// budgetPassthrough)` — records every assignment/deletion.
#[allow(clippy::too_many_arguments)]
fn apply_thinking_format(
    fmt: &Value,
    work: &mut Value,
    cfg: &Value,
    caps: &Value,
    supported: &Value,
    display: &Value,
    model_str: &str,
    budget_passthrough: bool,
    edits: &mut Vec<ParamEdit>,
) {
    let none = prop(cfg, "mode").and_then(js_str).as_deref() == Some("none");
    let can_disable =
        !prop(caps, "thinkingCanDisable").is_some_and(|v| js_strict_eq(v, &json!(false)));
    // `none && !canDisable` clamps to minimal effort.
    let eff_storage;
    let eff: &Value = if none && !can_disable {
        eff_storage = json!({ "mode": "level", "level": "minimal" });
        &eff_storage
    } else {
        cfg
    };
    match js_str(fmt).as_deref() {
        Some("openai") => {
            if none && can_disable {
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("reasoning_effort")],
                    json!("none"),
                );
            } else {
                let level = think_to_level(eff);
                if js_truthy(&level) {
                    let v = normalize_openai_level(&level, supported);
                    push_think_set(work, edits, vec![PathElem::Prop("reasoning_effort")], v);
                }
            }
        }
        Some("openai-responses") => {
            if none && can_disable {
                push_think_delete(work, edits, vec![PathElem::Prop("reasoning")]);
            } else {
                let level = think_to_level(eff);
                if js_truthy(&level) {
                    // `body.reasoning && typeof === "object" && !Array.isArray`
                    let current = prop(work, "reasoning")
                        .filter(|r| js_truthy(r) && matches!(r, Value::Object(_)));
                    let mut newr = current.cloned().unwrap_or_else(|| json!({}));
                    let effort = normalize_openai_level(&level, supported);
                    if let Value::Object(m) = &mut newr {
                        js_set_prop(m, "effort", effort);
                    }
                    push_think_set(work, edits, vec![PathElem::Prop("reasoning")], newr);
                    // `if (!body.reasoning.summary) body.reasoning.summary = "auto"`
                    let summary_falsy = val_at(
                        work,
                        &[PathElem::Prop("reasoning"), PathElem::Prop("summary")],
                    )
                    .is_none_or(|s| !js_truthy(s));
                    if summary_falsy {
                        push_think_set(
                            work,
                            edits,
                            vec![PathElem::Prop("reasoning"), PathElem::Prop("summary")],
                            json!("auto"),
                        );
                    }
                }
            }
            push_think_delete(work, edits, vec![PathElem::Prop("reasoning_effort")]);
        }
        Some("claude-adaptive") => {
            if none && can_disable {
                let mut o = Map::new();
                o.insert("type".to_string(), json!("disabled"));
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
            } else {
                let level = think_to_level(eff);
                let level_is_minimal = js_strict_eq(&level, &json!("minimal"));
                if can_disable {
                    let mut o = Map::new();
                    o.insert("type".to_string(), json!("adaptive"));
                    if js_truthy(display) {
                        o.insert("display".to_string(), display.clone());
                    }
                    push_think_set(
                        work,
                        edits,
                        vec![PathElem::Prop("thinking")],
                        Value::Object(o),
                    );
                } else if js_truthy(display)
                    && !level_is_minimal
                    && RE_THINK_CLAUDE.is_match(model_str)
                {
                    let mut o = Map::new();
                    o.insert("type".to_string(), json!("adaptive"));
                    o.insert("display".to_string(), display.clone());
                    push_think_set(
                        work,
                        edits,
                        vec![PathElem::Prop("thinking")],
                        Value::Object(o),
                    );
                } else {
                    push_think_delete(work, edits, vec![PathElem::Prop("thinking")]);
                }
                // `body.output_config = { effort: ... }`
                let effort_v = if js_strict_eq(&level, &json!("auto")) {
                    json!("high")
                } else if js_strict_eq(&level, &json!("minimal")) {
                    json!("low")
                } else if js_strict_eq(&level, &json!("xhigh"))
                    && !js_includes(supported, &json!("xhigh"))
                {
                    json!("high")
                } else {
                    level
                };
                let mut o = Map::new();
                o.insert("effort".to_string(), effort_v);
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("output_config")],
                    Value::Object(o),
                );
            }
        }
        Some("claude-budget") => {
            if none && can_disable {
                let mut o = Map::new();
                o.insert("type".to_string(), json!("disabled"));
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
            } else {
                let range = prop(caps, "thinkingRange");
                let budget = think_to_budget(eff, range);
                let obj = if budget == Some(-1.0) {
                    let mut o = Map::new();
                    o.insert("type".to_string(), json!("enabled"));
                    if js_truthy(display) {
                        o.insert("display".to_string(), display.clone());
                    }
                    Value::Object(o)
                } else {
                    thinking_enabled_obj(Some(budget_or_8192(budget)), display)
                };
                push_think_set(work, edits, vec![PathElem::Prop("thinking")], obj);
            }
        }
        Some("gemini-level") => {
            let mut level = if none {
                "minimal".to_string()
            } else {
                to_gemini_thinking_level(eff)
            };
            // `supportedLevels?.find(l => l !== "none")` — first non-"none".
            let lowest = match supported {
                Value::Array(a) => a.iter().filter_map(js_str).find(|s| s != "none"),
                _ => None,
            };
            let supported_len = match supported {
                Value::Array(a) => a.len(),
                _ => 0,
            };
            if supported_len > 0
                && let Some(low) = &lowest
                && !js_includes(supported, &json!(level))
            {
                level = low.clone();
            }
            let include_thoughts = level != "minimal";
            let mut o = Map::new();
            o.insert("thinkingLevel".to_string(), json!(level));
            o.insert("includeThoughts".to_string(), json!(include_thoughts));
            set_gemini_thinking(work, edits, Value::Object(o));
            ensure_gemini_output_floor(work, edits, gemini_level_output_floor(&level), caps);
        }
        Some("gemini-budget") => {
            if none && can_disable {
                let mut o = Map::new();
                o.insert("thinkingBudget".to_string(), json!(0));
                o.insert("includeThoughts".to_string(), json!(false));
                set_gemini_thinking(work, edits, Value::Object(o));
            } else {
                let range = prop(caps, "thinkingRange");
                let budget = think_to_budget(eff, range);
                let tb = budget.unwrap_or(-1.0);
                let mut o = Map::new();
                o.insert("thinkingBudget".to_string(), js_num_json(tb));
                o.insert("includeThoughts".to_string(), json!(true));
                set_gemini_thinking(work, edits, Value::Object(o));
                ensure_gemini_output_floor(work, edits, gemini_budget_output_floor(tb), caps);
            }
        }
        Some("zai") => {
            if none && can_disable {
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("enable_thinking")],
                    json!(false),
                );
                push_think_delete(work, edits, vec![PathElem::Prop("thinking")]);
            } else {
                let mut o = Map::new();
                o.insert("type".to_string(), json!("enabled"));
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
                if prop(caps, "thinkingEffortSupported").is_some_and(js_truthy) {
                    let zai_lvl = think_to_level(eff);
                    let zl = js_str(&zai_lvl).unwrap_or_default();
                    let effort = if zl == "low" || zl == "minimal" {
                        "low"
                    } else if zl == "high" || zl == "medium" {
                        "high"
                    } else {
                        "max"
                    };
                    push_think_set(
                        work,
                        edits,
                        vec![PathElem::Prop("reasoning_effort")],
                        json!(effort),
                    );
                }
            }
        }
        Some("qwen") => {
            if none && can_disable {
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("enable_thinking")],
                    json!(false),
                );
            } else {
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("enable_thinking")],
                    json!(true),
                );
                let range = prop(caps, "thinkingRange");
                let budget = think_to_budget(eff, range);
                if let Some(b) = budget
                    && b.is_finite()
                    && b > 0.0
                {
                    push_think_set(
                        work,
                        edits,
                        vec![PathElem::Prop("thinking_budget")],
                        js_num_json(b),
                    );
                }
            }
        }
        Some("deepseek") => {
            if none && can_disable {
                let mut o = Map::new();
                o.insert("type".to_string(), json!("disabled"));
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
            } else {
                let cfg_budget = prop(cfg, "budget").cloned();
                let cfg_mode = prop(cfg, "mode").and_then(js_str);
                let passthrough = budget_passthrough
                    && cfg_mode.as_deref() == Some("budget")
                    && cfg_budget
                        .as_ref()
                        .and_then(js_finite_number)
                        .is_some_and(|b| b > 0.0);
                // `{ type: "enabled", budget_tokens?: cfg.budget }` — no
                // display spread in the deepseek case; the passthrough budget
                // is the raw cfg.budget value.
                let mut o = Map::new();
                o.insert("type".to_string(), json!("enabled"));
                if passthrough {
                    o.insert(
                        "budget_tokens".to_string(),
                        cfg_budget.unwrap_or(Value::Null),
                    );
                }
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
                let level = think_to_level(eff);
                let ls = js_str(&level);
                let want = if ls.as_deref() == Some("xhigh") || ls.as_deref() == Some("max") {
                    "max"
                } else if (ls.as_deref() == Some("low") || ls.as_deref() == Some("minimal"))
                    && js_includes(supported, &json!("low"))
                {
                    "low"
                } else {
                    "high"
                };
                let final_effort = if want == "max"
                    && js_truthy(supported)
                    && !js_includes(supported, &json!("max"))
                {
                    "high"
                } else {
                    want
                };
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("reasoning_effort")],
                    json!(final_effort),
                );
            }
        }
        Some("kimi") => {
            if none && can_disable {
                let mut o = Map::new();
                o.insert("type".to_string(), json!("disabled"));
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
            } else if let Some(effort) = to_kimi_reasoning_effort(eff) {
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("reasoning_effort")],
                    json!(effort),
                );
            }
        }
        Some("minimax") => {
            let ty = if none && can_disable {
                "disabled"
            } else {
                "adaptive"
            };
            let mut o = Map::new();
            o.insert("type".to_string(), json!(ty));
            push_think_set(
                work,
                edits,
                vec![PathElem::Prop("thinking")],
                Value::Object(o),
            );
        }
        Some("hunyuan") => {
            if none && can_disable {
                let mut o = Map::new();
                o.insert("type".to_string(), json!("disabled"));
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("thinking")],
                    Value::Object(o),
                );
            } else {
                let range = prop(caps, "thinkingRange");
                let budget = think_to_budget(eff, range);
                // `{ type: "enabled", budget_tokens: budget || 8192 }` — no
                // display spread in the hunyuan case.
                let obj = if budget == Some(-1.0) {
                    let mut o = Map::new();
                    o.insert("type".to_string(), json!("enabled"));
                    Value::Object(o)
                } else {
                    let mut o = Map::new();
                    o.insert("type".to_string(), json!("enabled"));
                    o.insert(
                        "budget_tokens".to_string(),
                        js_num_json(budget_or_8192(budget)),
                    );
                    Value::Object(o)
                };
                push_think_set(work, edits, vec![PathElem::Prop("thinking")], obj);
            }
        }
        Some("step") => {
            if !(none && can_disable) {
                let level = think_to_level(eff);
                if js_truthy(&level) {
                    let ls = js_str(&level);
                    let v = if ls.as_deref() == Some("xhigh") || ls.as_deref() == Some("max") {
                        json!("high")
                    } else {
                        level
                    };
                    push_think_set(work, edits, vec![PathElem::Prop("reasoning_effort")], v);
                }
            }
        }
        Some("nous") => {
            if !(none && can_disable) {
                let eff_mode = prop(eff, "mode").and_then(js_str);
                let level = if eff_mode.as_deref() == Some("auto") {
                    json!("medium")
                } else {
                    think_to_level(eff)
                };
                let mut o = Map::new();
                o.insert("enabled".to_string(), json!(true));
                if js_truthy(&level) {
                    o.insert("effort".to_string(), level);
                }
                push_think_set(
                    work,
                    edits,
                    vec![PathElem::Prop("reasoning")],
                    Value::Object(o),
                );
            }
        }
        Some("tokenrouter") => {
            let eff_mode = prop(eff, "mode").and_then(js_str);
            if !(none || eff_mode.as_deref() == Some("auto")) {
                let level = think_to_level(eff);
                if js_truthy(&level) {
                    push_think_set(work, edits, vec![PathElem::Prop("reasoning_effort")], level);
                }
            }
        }
        Some("commandcode") => {
            // `if (!body.params || typeof body.params !== "object") body.params = {}`
            let params_ok = prop(work, "params")
                .is_some_and(|p| js_truthy(p) && matches!(p, Value::Object(_) | Value::Array(_)));
            if !params_ok {
                push_think_set(work, edits, vec![PathElem::Prop("params")], json!({}));
            }
            if none && can_disable {
                push_think_delete(
                    work,
                    edits,
                    vec![PathElem::Prop("params"), PathElem::Prop("reasoning_effort")],
                );
            } else {
                let raw = think_to_level(eff);
                let level = match js_str(&raw).as_deref() {
                    Some("auto") => Some("high".to_string()),
                    Some("minimal") => Some("low".to_string()),
                    Some(s) => Some(s.to_string()),
                    None => None,
                };
                if let Some(l) = level
                    && ["off", "low", "medium", "high", "xhigh", "max"].contains(&l.as_str())
                {
                    push_think_set(
                        work,
                        edits,
                        vec![PathElem::Prop("params"), PathElem::Prop("reasoning_effort")],
                        json!(l),
                    );
                }
            }
        }
        _ => {}
    }
}

/// Shared `applyThinking` core: returns the mutated working clone plus the
/// recorded edits. `deps` = `{ caps, supportedLevels, transportFmt,
/// providerFmt }` computed JS-side from the capability/provider tables.
fn collect_apply_thinking(
    target_format: Value,
    model: Value,
    body: Value,
    provider: Value,
    intent: Value,
    deps: Value,
) -> Result<(Value, Vec<ParamEdit>), String> {
    let mut edits: Vec<ParamEdit> = Vec::new();
    // `if (!body || typeof body !== "object") return body;`
    if !js_truthy(&body) || !matches!(body, Value::Object(_) | Value::Array(_)) {
        return Ok((body, edits));
    }
    let mut work = body.clone();

    // parseSuffix(model) -> { cleanModel, override }
    let ps = parse_suffix(model)?;
    let clean_model = prop(&ps, "cleanModel").cloned().unwrap_or(Value::Null);
    let override_v = prop(&ps, "override").cloned().unwrap_or(Value::Null);

    // `const cfg = override || intent || extractThinking(body)`
    let cfg = if js_truthy(&override_v) {
        override_v
    } else if js_truthy(&intent) {
        intent.clone()
    } else {
        extract_thinking(body.clone())?
    };

    let caps = prop(&deps, "caps").cloned().unwrap_or(Value::Null);

    // `if (!caps.reasoning) { stripAll(body); return body; }`
    if !prop(&caps, "reasoning").is_some_and(js_truthy) {
        think_strip_all(&mut work, &mut edits);
        return Ok((work, edits));
    }
    if !js_truthy(&cfg) {
        return Ok((work, edits));
    }

    let fmt = resolve_thinking_format(&target_format, &caps, &deps);
    let supported = prop(&deps, "supportedLevels")
        .cloned()
        .unwrap_or(Value::Null);

    // `display`: string body.thinking.display else intent?.display.
    let display = match prop(&work, "thinking")
        .and_then(|t| prop(t, "display"))
        .and_then(js_str)
    {
        Some(s) => json!(s),
        None => prop(&intent, "display")
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
    };

    think_strip_all(&mut work, &mut edits);
    let model_str = to_string_coerce(&clean_model);
    let budget_passthrough = is_openai_compatible_node(&provider);
    apply_thinking_format(
        &fmt,
        &mut work,
        &cfg,
        &caps,
        &supported,
        &display,
        &model_str,
        budget_passthrough,
        &mut edits,
    );
    Ok((work, edits))
}

/// `applyThinking` diff path: returns the mutated body. `deps` is required
/// (capability tables live in JS) — recorded cases pass it as a 6th arg the
/// JS original ignores.
pub fn apply_thinking(
    target_format: Value,
    model: Value,
    body: Value,
    provider: Value,
    intent: Value,
    deps: Value,
) -> Result<Value, String> {
    let (work, _) = collect_apply_thinking(target_format, model, body, provider, intent, deps)?;
    Ok(work)
}

/// `applyThinkingEdits` — adapter export returning `{ edits }`; the JS
/// wrapper replays them onto `body` and returns `body`.
pub fn apply_thinking_edits(
    target_format: Value,
    model: Value,
    body: Value,
    provider: Value,
    intent: Value,
    deps: Value,
) -> Result<Value, String> {
    let (_, edits) = collect_apply_thinking(target_format, model, body, provider, intent, deps)?;
    Ok(json!({ "edits": param_edits_to_json(&edits) }))
}
