#![forbid(unsafe_code)]

//! Port of `open-sse/translator/webTools.js` — tool-call translation helpers
//! for web-cookie providers (DeepSeek Web, Perplexity Web, ChatGPT Web,
//! Gemini Web).
//!
//! 9 of 10 exports are ported. `getToolNonce` stays JS: it is a `WeakMap`
//! keyed on `tools[]` object identity plus `Math.random()` — neither survives
//! the JSON wire. The JS adapter keeps it and resolves the nonce itself,
//! passing it to the four consumers (`serializeToolsToPrompt`,
//! `parseToolCallsFromText`, `prepareToolMessages`, `buildToolAwareResult`)
//! through a trailing `entropy` argument `{"nonce": <string>, "now": <epoch
//! ms>}`. `now` feeds `buildToolAwareResult`'s `${idSeed}-${Date.now()}`
//! seed; absent it falls back to the OS clock, matching `Date.now()`.
//!
//! `findTagBlocks` is inlined: its only
//! consumer is this module and its RegExp parameters are the literal
//! `<tool>`/`<tool_call>` patterns below, so the port scans UTF-16 units
//! directly with identical leftmost-non-overlapping semantics (an
//! unterminated opening tag ends the whole scan).
//!
//! Wire-level divergences (documented in the behavioral spec): lone
//! surrogates inside JSON-stringified output are emitted as `\uXXXX` escapes
//! instead of raw code units (Rust `String` is UTF-8); `String(date)` for a
//! valid `$date` marker cannot reproduce V8's locale `Date#toString`
//! (returns `"Invalid Date"`); `findBareJsonCandidates` in the source is
//! dead code (never called) and is not ported.

use serde_json::{Map, Value};

// ============================ JS value helpers ==============================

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
            } else if is_undef(v) {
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

/// `obj.key` on plain objects only; primitives/arrays read as `undefined`
/// for every property this module touches (`.function`, `.name`, `.role`, …).
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if !is_undef(v) => o.get(key),
        _ => None,
    }
}

/// `v.key` that reproduces the V8 property-access TypeError on nullish
/// receivers (`null.x` / `undefined.x`); primitives box → `undefined`.
fn js_prop_read<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if is_nullish(v) {
        let kind = if v.is_null() { "null" } else { "undefined" };
        return Err(format!(
            "TypeError: Cannot read properties of {kind} (reading '{key}')"
        ));
    }
    Ok(safe_prop(v, key))
}

/// `toRecord`: `value && typeof value === "object" && !Array.isArray(value)`.
fn to_record(v: &Value) -> Option<&Map<String, Value>> {
    if js_truthy(v) && js_typeof(v) == "object" && !matches!(v, Value::Array(_)) {
        v.as_object()
    } else {
        None
    }
}

// ------------------------------ strings (UTF-16) ----------------------------

const JS_WS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_space(u: u16) -> bool {
    JS_WS.contains(&u)
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn str_of(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn val_of(units: &[u16]) -> Value {
    js_values::js::utf16_string(units)
}

/// `String(v)` → UTF-16 units.
fn js_str_units(v: &Value) -> Result<Vec<u16>, String> {
    match js_typeof(v) {
        "undefined" => Ok(units("undefined")),
        "object" => {
            if v.is_null() {
                return Ok(units("null"));
            }
            if let Some(u) = js_values::js::string_units(v) {
                return Ok(u);
            }
            if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ-bound — cannot cross the wire.
                return Ok(units("Invalid Date"));
            }
            if marker(v, "$map").is_some() {
                return Ok(units("[object Map]"));
            }
            if marker(v, "$set").is_some() {
                return Ok(units("[object Set]"));
            }
            if let Some(b) = marker(v, "$bigint") {
                return Ok(b.as_str().map(units).unwrap_or_default());
            }
            match v {
                Value::Array(items) => {
                    // Array#toString = join(","); null/undefined → "".
                    let mut out: Vec<u16> = Vec::new();
                    for (i, x) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(b',' as u16);
                        }
                        if !is_nullish(x) {
                            out.extend(js_str_units(x)?);
                        }
                    }
                    Ok(out)
                }
                _ => Ok(units("[object Object]")),
            }
        }
        "number" => Ok(units(&js_values::js::number_to_string(
            js_values::js::as_number(v).unwrap_or(f64::NAN),
        ))),
        "boolean" => Ok(units(if matches!(v, Value::Bool(true)) {
            "true"
        } else {
            "false"
        })),
        "string" => Ok(js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => Ok(marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(units)
            .unwrap_or_default()),
        _ => Ok(Vec::new()),
    }
}

fn js_trim_units(u: &[u16]) -> Vec<u16> {
    let start = u.iter().position(|c| !is_js_space(*c)).unwrap_or(u.len());
    let end = u
        .iter()
        .rposition(|c| !is_js_space(*c))
        .map(|i| i + 1)
        .unwrap_or(start);
    u[start..end.max(start)].to_vec()
}

fn find_subslice(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(hay.len()));
    }
    let from = from.min(hay.len());
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

fn units_eq(a: &[u16], b: &[u16]) -> bool {
    a == b
}

fn units_contains(hay: &[u16], needle: &[u16]) -> bool {
    find_subslice(hay, needle, 0).is_some()
}

fn units_includes(hay: &[u16], needle: &[u16]) -> bool {
    units_contains(hay, needle)
}

fn units_starts_with(u: &[u16], prefix: &[u16]) -> bool {
    u.len() >= prefix.len() && &u[..prefix.len()] == prefix
}

fn units_eq_ascii_ci(a: &[u16], b: &str) -> bool {
    let bu = units(b);
    a.len() == bu.len()
        && a.iter()
            .zip(bu.iter())
            .all(|(x, y)| ascii_lower_u16(*x) == ascii_lower_u16(*y))
}

fn ascii_lower_u16(u: u16) -> u16 {
    if (0x41..=0x5a).contains(&u) {
        u + 32
    } else {
        u
    }
}

fn is_ascii_alpha_u16(u: u16) -> bool {
    (0x41..=0x5a).contains(&u) || (0x61..=0x7a).contains(&u)
}

fn is_ascii_alnum_u16(u: u16) -> bool {
    is_ascii_alpha_u16(u) || (0x30..=0x39).contains(&u)
}

fn match_literal_units_at(u: &[u16], i: usize, lit: &str) -> bool {
    let lu = units(lit);
    i + lu.len() <= u.len() && &u[i..i + lu.len()] == lu.as_slice()
}

fn skip_ws_units(u: &[u16], mut i: usize) -> usize {
    while i < u.len() && is_js_space(u[i]) {
        i += 1;
    }
    i
}

// --------------------------- ToNumber / ToInteger ----------------------------

fn js_to_integer(x: f64) -> f64 {
    // ToIntegerOrInfinity: NaN → 0, ±Infinity kept, else truncate toward 0.
    if x.is_nan() { 0.0 } else { x.trunc() }
}

/// `Number(str)` for a JS string's UTF-16 units (trim + decimal/hex/binary/
/// octal literals + Infinity).
fn js_str_to_number(u: &[u16]) -> f64 {
    let t = str_of(&js_trim_units(u));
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
    let (neg, rest) = match lower.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, lower.strip_prefix('+').unwrap_or(&lower)),
    };
    let parsed = if let Some(hex) = rest.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).ok().map(|n| n as f64)
    } else if let Some(bin) = rest.strip_prefix("0b") {
        u64::from_str_radix(bin, 2).ok().map(|n| n as f64)
    } else if let Some(oct) = rest.strip_prefix("0o") {
        u64::from_str_radix(oct, 8).ok().map(|n| n as f64)
    } else {
        // JS decimal grammar is a superset Rust accepts except edge forms
        // like ".5"/"5." which Rust also parses; "1e" style fails → NaN.
        t.parse::<f64>().ok()
    };
    match parsed {
        Some(n) => {
            if neg {
                -n
            } else {
                n
            }
        }
        None => f64::NAN,
    }
}

/// `new Date(iso).getTime()` for the fixed `toISOString()` shape the wire
/// marker carries: `YYYY-MM-DDTHH:mm:ss.sssZ`.
fn iso_to_ms(iso: &str) -> Option<f64> {
    let b = iso.as_bytes();
    if b.len() != 24
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
        || b[23] != b'Z'
    {
        return None;
    }
    let num = |i: usize, n: usize| -> Option<i64> { iso[i..i + n].parse().ok() };
    let (y, mo, d, h, mi, s, ms) = (
        num(0, 4)?,
        num(5, 2)?,
        num(8, 2)?,
        num(11, 2)?,
        num(14, 2)?,
        num(17, 2)?,
        num(20, 3)?,
    );
    // days-from-civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((((days * 24 + h) * 60 + mi) * 60 + s) * 1000 + ms) as f64)
}

/// `ToNumber(v)` for the coercions this module performs.
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "number" => js_values::js::as_number(v).unwrap_or(f64::NAN),
        "string" => js_str_to_number(&js_values::js::string_units(v).unwrap_or_default()),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "undefined" => f64::NAN,
        "bigint" => f64::NAN, // JS throws; unreachable in recorded paths
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                if d == "Invalid" {
                    f64::NAN
                } else {
                    iso_to_ms(d).unwrap_or(f64::NAN)
                }
            } else if let Some(arr) = v.as_array() {
                // Array#toString → join(",") → Number.
                let mut parts: Vec<u16> = Vec::new();
                for (i, x) in arr.iter().enumerate() {
                    if i > 0 {
                        parts.push(b',' as u16);
                    }
                    if !is_nullish(x) {
                        parts.extend(js_str_units(x).unwrap_or_default());
                    }
                }
                js_str_to_number(&parts)
            } else {
                f64::NAN // "[object Object]" → NaN
            }
        }
        _ => f64::NAN,
    }
}

// ------------------------------ JSON (UTF-16) -------------------------------

/// `JSON.parse` over UTF-16 units. Fast path: well-formed UTF-16 → UTF-8 →
/// serde_json; falls back to a hand-rolled parser that accepts what JS
/// accepts but serde rejects (`1e999` → Infinity, lone-surrogate escapes).
fn js_json_parse_units(text: &[u16]) -> Result<Value, ()> {
    // Depth cap before either parser (serde_json rejects deep input,
    // then the hand parser below would recurse to its old 10_000 cap):
    // upstream
    // tool-call text nested past MAX_JSON_DEPTH is a parse error,
    // like V8's JSON.parse RangeError, not a stack-overflow abort.
    if crate::json_depth::json_depth_exceeds_utf16(text, crate::json_depth::MAX_JSON_DEPTH) {
        return Err(());
    }
    if let Ok(s) = String::from_utf16(text)
        && let Ok(v) = serde_json::from_str::<Value>(&s)
    {
        return Ok(v);
    }
    JsonParser::new(text.to_vec()).parse().map_err(|_| ())
}

struct JsonParser {
    u: Vec<u16>,
    i: usize,
}

impl JsonParser {
    fn new(u: Vec<u16>) -> Self {
        Self { u, i: 0 }
    }

    fn unit(&self) -> Option<u16> {
        self.u.get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.unit(), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.i += 1;
        }
    }

    fn parse(mut self) -> Result<Value, ()> {
        self.ws();
        let v = self.value(0)?;
        self.ws();
        if self.i == self.u.len() {
            Ok(v)
        } else {
            Err(())
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, ()> {
        self.ws();
        // `depth` counts enclosing containers; a new container past
        // MAX_JSON_DEPTH is rejected (defense in depth behind the
        // pre-scan in js_json_parse_units).
        if depth >= crate::json_depth::MAX_JSON_DEPTH && matches!(self.unit(), Some(0x7b | 0x5b)) {
            return Err(());
        }
        match self.unit().ok_or(())? {
            0x7b => self.object(depth),
            0x5b => self.array(depth),
            0x22 => Ok(val_of(&self.string_units()?)),
            0x74 => self.lit("true", Value::Bool(true)),
            0x66 => self.lit("false", Value::Bool(false)),
            0x6e => self.lit("null", Value::Null),
            0x2d | 0x30..=0x39 => self.number(),
            _ => Err(()),
        }
    }

    fn lit(&mut self, word: &str, v: Value) -> Result<Value, ()> {
        let wu = units(word);
        if self.u.len() >= self.i + wu.len() && self.u[self.i..self.i + wu.len()] == wu[..] {
            self.i += wu.len();
            Ok(v)
        } else {
            Err(())
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, ()> {
        self.i += 1;
        let mut map = Map::new();
        self.ws();
        if self.unit() == Some(0x7d) {
            self.i += 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.ws();
            if self.unit() != Some(0x22) {
                return Err(());
            }
            let key_units = self.string_units()?;
            let key = str_of(&key_units);
            self.ws();
            if self.unit() != Some(0x3a) {
                return Err(());
            }
            self.i += 1;
            let val = self.value(depth + 1)?;
            map.insert(key, val);
            self.ws();
            match self.unit() {
                Some(0x2c) => self.i += 1,
                Some(0x7d) => {
                    self.i += 1;
                    return Ok(Value::Object(map));
                }
                _ => return Err(()),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, ()> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.unit() == Some(0x5d) {
            self.i += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.ws();
            match self.unit() {
                Some(0x2c) => self.i += 1,
                Some(0x5d) => {
                    self.i += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn string_units(&mut self) -> Result<Vec<u16>, ()> {
        if self.unit() != Some(0x22) {
            return Err(());
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let c = self.unit().ok_or(())?;
            self.i += 1;
            match c {
                0x22 => return Ok(out),
                0x5c => {
                    let e = self.unit().ok_or(())?;
                    self.i += 1;
                    match e {
                        0x22 => out.push(0x22),
                        0x5c => out.push(0x5c),
                        0x2f => out.push(0x2f),
                        0x62 => out.push(0x08),
                        0x66 => out.push(0x0c),
                        0x6e => out.push(0x0a),
                        0x72 => out.push(0x0d),
                        0x74 => out.push(0x09),
                        0x75 => {
                            let h1 = self.hex4()?;
                            if (0xd800..0xdc00).contains(&h1) {
                                let save = self.i;
                                if self.unit() == Some(0x5c) {
                                    self.i += 1;
                                    if self.unit() == Some(0x75) {
                                        self.i += 1;
                                        let h2 = self.hex4()?;
                                        if (0xdc00..0xe000).contains(&h2) {
                                            out.push(h1);
                                            out.push(h2);
                                            continue;
                                        }
                                    }
                                }
                                self.i = save;
                                out.push(h1);
                            } else {
                                out.push(h1);
                            }
                        }
                        _ => return Err(()),
                    }
                }
                c if c < 0x20 => return Err(()),
                c => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, ()> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let c = self.unit().ok_or(())?;
            self.i += 1;
            let d = char::from_u32(c as u32)
                .and_then(|ch| ch.to_digit(16))
                .ok_or(())?;
            v = v * 16 + d as u16;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Value, ()> {
        let start = self.i;
        if self.unit() == Some(0x2d) {
            self.i += 1;
        }
        match self.unit() {
            Some(0x30) => self.i += 1,
            Some(0x31..=0x39) => {
                while matches!(self.unit(), Some(0x30..=0x39)) {
                    self.i += 1;
                }
            }
            _ => return Err(()),
        }
        if self.unit() == Some(0x2e) {
            self.i += 1;
            let ds = self.i;
            while matches!(self.unit(), Some(0x30..=0x39)) {
                self.i += 1;
            }
            if self.i == ds {
                return Err(());
            }
        }
        if matches!(self.unit(), Some(0x65 | 0x45)) {
            self.i += 1;
            if matches!(self.unit(), Some(0x2b | 0x2d)) {
                self.i += 1;
            }
            let ds = self.i;
            while matches!(self.unit(), Some(0x30..=0x39)) {
                self.i += 1;
            }
            if self.i == ds {
                return Err(());
            }
        }
        let text = str_of(&self.u[start..self.i]);
        let n: f64 = text.parse().map_err(|_| ())?;
        if n.is_finite() {
            serde_json::Number::from_f64(n).map(Value::Number).ok_or(())
        } else {
            Ok(js_values::js::number(n))
        }
    }
}

// ------------------------------ JSON.stringify ------------------------------

fn is_array_index_key(k: &str) -> Option<u32> {
    // Canonical array index: ToString(ToUint32(k)) === k && k !== "4294967295".
    if k.is_empty() || !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if k.len() > 1 && k.starts_with('0') {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    if n >= u32::MAX as u64 {
        return None;
    }
    if n.to_string() == k {
        Some(n as u32)
    } else {
        None
    }
}

fn js_json_write(v: &Value, out: &mut String) -> Result<(), String> {
    match js_typeof(v) {
        "undefined" => Err("__undefined__".into()),
        "object" => {
            if v.is_null() {
                out.push_str("null");
                return Ok(());
            }
            if let Some(u) = js_values::js::string_units(v) {
                js_json_escape_into(out, &u);
                return Ok(());
            }
            if let Some(n) = js_values::js::as_number(v) {
                if n.is_finite() {
                    out.push_str(&js_values::js::number_to_string(n));
                } else {
                    out.push_str("null");
                }
                return Ok(());
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if marker(v, "$date").is_some() {
                let s = marker(v, "$date").and_then(|d| d.as_str()).unwrap_or("");
                if s == "Invalid" || s.is_empty() {
                    out.push_str("null");
                } else {
                    js_json_write(&Value::String(s.to_string()), out)?;
                }
                return Ok(());
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                out.push_str("{}");
                return Ok(());
            }
            // Uint8Array → {"0":b,...}; Buffer → Buffer#toJSON shape.
            if let Some(bytes) = marker(v, "$bytes").and_then(|m| m.as_array()) {
                out.push('{');
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{i}\":"));
                    out.push_str(&js_values::js::number_to_string(
                        b.as_f64().unwrap_or(f64::NAN),
                    ));
                }
                out.push('}');
                return Ok(());
            }
            if let Some(bytes) = marker(v, "$buffer").and_then(|m| m.as_array()) {
                out.push_str("{\"type\":\"Buffer\",\"data\":[");
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&js_values::js::number_to_string(
                        b.as_f64().unwrap_or(f64::NAN),
                    ));
                }
                out.push_str("]}");
                return Ok(());
            }
            match v {
                Value::Array(items) => {
                    out.push('[');
                    for (i, x) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        match js_json_write(x, out) {
                            Ok(()) => {}
                            Err(e) if e == "__undefined__" => out.push_str("null"),
                            Err(e) => return Err(e),
                        }
                    }
                    out.push(']');
                    Ok(())
                }
                Value::Object(o) => {
                    // JS own-key order: canonical array indices ascending,
                    // then remaining string keys in insertion order.
                    let mut idx: Vec<(&String, &Value)> = Vec::new();
                    let mut rest: Vec<(&String, &Value)> = Vec::new();
                    for (k, x) in o.iter() {
                        if is_undef(x) {
                            continue;
                        }
                        if is_array_index_key(k).is_some() {
                            idx.push((k, x));
                        } else {
                            rest.push((k, x));
                        }
                    }
                    idx.sort_by_key(|(k, _)| is_array_index_key(k).unwrap());
                    out.push('{');
                    let mut first = true;
                    for (k, x) in idx.into_iter().chain(rest) {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        js_json_escape_into(out, &units(k));
                        out.push(':');
                        js_json_write(x, out)?;
                    }
                    out.push('}');
                    Ok(())
                }
                _ => unreachable!("js_typeof object covers all remaining values"),
            }
        }
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            if n.is_finite() {
                out.push_str(&js_values::js::number_to_string(n));
            } else {
                out.push_str("null");
            }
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
        "string" => {
            js_json_escape_into(out, &js_values::js::string_units(v).unwrap_or_default());
            Ok(())
        }
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        _ => Ok(()),
    }
}

fn js_json_stringify(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    js_json_write(v, &mut out)?;
    Ok(out)
}

fn js_json_escape_into(out: &mut String, units: &[u16]) {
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
                        0x10000 + (((u as u32) - 0xd800) << 10) + (units[i + 1] as u32 - 0xdc00);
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

// ------------------------- loose JSON normalization -------------------------

fn strip_code_fence(v: &Value) -> Result<Vec<u16>, String> {
    // `value.trim()` — non-strings throw; nullish reads `.trim` on null.
    if js_typeof(v) != "string" {
        if v.is_null() {
            return Err("TypeError: Cannot read properties of null (reading 'trim')".into());
        }
        if is_undef(v) {
            return Err("TypeError: Cannot read properties of undefined (reading 'trim')".into());
        }
        return Err("TypeError: value.trim is not a function".into());
    }
    let mut t = js_trim_units(&js_values::js::string_units(v).unwrap_or_default());
    // /^```(?:json|javascript|js|python)?\s*/i — the optional group is greedy
    // but a non-matching lang simply leaves `\s*` to consume whitespace.
    if units_starts_with(&t, &units("```")) {
        let mut i = 3;
        for lang in ["json", "javascript", "js", "python"] {
            let lu = units(lang);
            if t.len() >= i + lu.len() && units_eq_ascii_ci(&t[i..i + lu.len()], lang) {
                i += lu.len();
                break;
            }
        }
        while i < t.len() && is_js_space(t[i]) {
            i += 1;
        }
        t = t[i..].to_vec();
    }
    // /\s*```$/i — trailing fence (the leading .trim() already removed
    // trailing whitespace, but be liberal).
    let tl = t.len();
    if tl >= 3 {
        let mut i = tl;
        while i > 0 && is_js_space(t[i - 1]) {
            i -= 1;
        }
        if i >= 3 && units_eq_ascii_ci(&t[i - 3..i], "```") {
            t = js_trim_units(&t[..i - 3]);
        }
    }
    Ok(js_trim_units(&t))
}

fn convert_single_quoted_strings(value: &[u16]) -> Vec<u16> {
    let mut result = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for &ch in value {
        if escaped {
            if ch == 0x22 && in_single {
                result.push(0x5c);
                result.push(0x22);
            } else {
                result.push(ch);
            }
            escaped = false;
            continue;
        }
        if ch == 0x5c {
            result.push(ch);
            escaped = true;
            continue;
        }
        if ch == 0x22 {
            if in_single {
                result.push(0x5c);
                result.push(0x22);
            } else {
                in_double = !in_double;
                result.push(ch);
            }
            continue;
        }
        if ch == 0x27 && !in_double {
            in_single = !in_single;
            result.push(0x22);
            continue;
        }
        result.push(ch);
    }
    result
}

fn replace_python_literals(value: &[u16]) -> Vec<u16> {
    let mut result = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut token: Vec<u16> = Vec::new();

    macro_rules! flush {
        () => {
            if !token.is_empty() {
                if token == units("True") {
                    result.extend(units("true"));
                } else if token == units("False") {
                    result.extend(units("false"));
                } else if token == units("None") {
                    result.extend(units("null"));
                } else {
                    result.extend(token.iter().copied());
                }
                token.clear();
            }
        };
    }

    for &ch in value {
        if escaped {
            flush!();
            result.push(ch);
            escaped = false;
            continue;
        }
        if ch == 0x5c {
            flush!();
            result.push(ch);
            escaped = in_string;
            continue;
        }
        if ch == 0x22 {
            flush!();
            in_string = !in_string;
            result.push(ch);
            continue;
        }
        if !in_string && is_ascii_alpha_u16(ch) {
            token.push(ch);
            continue;
        }
        flush!();
        result.push(ch);
    }
    flush!();
    result
}

/// `([{,]\s*)([A-Za-z_][A-Za-z0-9_-]*)(\s*:)` → `$1"$2"$3`, then
/// `,\s*([}\]])` → `$1`.
fn normalize_loose_json(value: &[u16]) -> Vec<u16> {
    let v = replace_python_literals(&convert_single_quoted_strings(value));
    // Pass 1: quote bare object keys. The regex scans left to right; after a
    // match consumption resumes after the colon.
    let mut out: Vec<u16> = Vec::with_capacity(v.len() + 8);
    let mut i = 0;
    while i < v.len() {
        if matches!(v[i], 0x7b | 0x2c) {
            // { or ,
            let mut j = i + 1;
            while j < v.len() && is_js_space(v[j]) {
                j += 1;
            }
            if j < v.len() && (is_ascii_alpha_u16(v[j]) || v[j] == 0x5f) {
                let ks = j;
                j += 1;
                while j < v.len() && (is_ascii_alnum_u16(v[j]) || v[j] == 0x5f || v[j] == 0x2d) {
                    j += 1;
                }
                let ke = j;
                let mut k = j;
                while k < v.len() && is_js_space(v[k]) {
                    k += 1;
                }
                if k < v.len() && v[k] == 0x3a {
                    // Emit: v[i] + ws + '"' + key + '"' + ws + ':'
                    out.push(v[i]);
                    let mut w = i + 1;
                    while w < ks {
                        out.push(v[w]);
                        w += 1;
                    }
                    out.push(0x22);
                    out.extend_from_slice(&v[ks..ke]);
                    out.push(0x22);
                    let mut w = ke;
                    while w < k {
                        out.push(v[w]);
                        w += 1;
                    }
                    out.push(v[k]);
                    i = k + 1;
                    continue;
                }
            }
        }
        out.push(v[i]);
        i += 1;
    }
    // Pass 2: `,\s*([}\]])` → `$1` — drop the comma AND its whitespace run.
    let mut res: Vec<u16> = Vec::with_capacity(out.len());
    let mut i = 0;
    while i < out.len() {
        if out[i] == 0x2c {
            let mut j = i + 1;
            while j < out.len() && is_js_space(out[j]) {
                j += 1;
            }
            if j < out.len() && matches!(out[j], 0x7d | 0x5d) {
                i = j;
                continue;
            }
        }
        res.push(out[i]);
        i += 1;
    }
    res
}

// --------------------------- tool-name matching ------------------------------

fn normalize_tool_name(name: &[u16]) -> Vec<u16> {
    // name.toLowerCase().replace(/[^a-z0-9]/g, "")
    let mut out = Vec::new();
    let mut i = 0;
    while i < name.len() {
        let u = name[i];
        if (0xd800..0xdc00).contains(&u)
            && i + 1 < name.len()
            && (0xdc00..0xdfff).contains(&name[i + 1])
        {
            let cp = 0x10000 + (((u as u32) - 0xd800) << 10) + (name[i + 1] as u32 - 0xdc00);
            if let Some(c) = char::from_u32(cp) {
                for lc in c.to_lowercase() {
                    if lc.is_ascii_lowercase() || lc.is_ascii_digit() {
                        out.extend(lc.to_string().encode_utf16());
                    }
                }
            }
            i += 2;
            continue;
        }
        if let Some(c) = char::from_u32(u as u32) {
            for lc in c.to_lowercase() {
                if lc.is_ascii_lowercase() || lc.is_ascii_digit() {
                    out.extend(lc.to_string().encode_utf16());
                }
            }
        }
        i += 1;
    }
    out
}

fn levenshtein_distance(a: &[u16], b: &[u16]) -> usize {
    if a == b {
        return 0;
    }
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        current[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            current[j] = (current[j - 1] + 1)
                .min(previous[j] + 1)
                .min(previous[j - 1] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

fn js_strict_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => {
            js_values::js::string_units(a).unwrap_or_default()
                == js_values::js::string_units(b).unwrap_or_default()
        }
        ("number", "number") => js_values::js::as_number(a) == js_values::js::as_number(b),
        ("boolean", "boolean") => matches!((a, b), (Value::Bool(x), Value::Bool(y)) if x == y),
        ("undefined", "undefined") => true,
        ("object", "object") => a.is_null() && b.is_null(),
        ("bigint", "bigint") => {
            marker(a, "$bigint").and_then(|v| v.as_str())
                == marker(b, "$bigint").and_then(|v| v.as_str())
        }
        _ => false,
    }
}

/// `scoreToolName(emitted, requested)`.
fn score_tool_name(emitted: &Value, requested: &Value) -> Result<f64, String> {
    // `requested.original` is the first property read — nullish receivers
    // throw the V8 access TypeError before anything else happens.
    let orig = js_prop_read(requested, "original")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_strict_eq(emitted, &orig) {
        return Ok(1.0);
    }
    // normalizeToolName(emitted) → `name.toLowerCase()` inside; non-strings
    // throw the V8 property-access error.
    if js_typeof(emitted) != "string" {
        return Err(match js_typeof(emitted) {
            "object" if emitted.is_null() => {
                "TypeError: Cannot read properties of null (reading 'toLowerCase')".into()
            }
            "undefined" => {
                "TypeError: Cannot read properties of undefined (reading 'toLowerCase')".into()
            }
            _ => "TypeError: name.toLowerCase is not a function".into(),
        });
    }
    let normalized = normalize_tool_name(&js_values::js::string_units(emitted).unwrap_or_default());
    if normalized.is_empty() {
        return Ok(0.0);
    }
    let req_norm_v = safe_prop(requested, "normalized")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !js_truthy(&req_norm_v) || js_typeof(&req_norm_v) != "string" {
        return Ok(0.0);
    }
    let req_norm = js_values::js::string_units(&req_norm_v).unwrap_or_default();
    if req_norm.is_empty() {
        return Ok(0.0);
    }
    if units_eq(&normalized, &req_norm) {
        return Ok(0.98);
    }
    let shorter = normalized.len().min(req_norm.len()) as f64;
    let longer = normalized.len().max(req_norm.len()) as f64;
    if shorter >= 4.0
        && (units_includes(&normalized, &req_norm) || units_includes(&req_norm, &normalized))
    {
        return Ok(0.86 - (longer - shorter) / longer.max(1.0) / 4.0);
    }
    let distance = levenshtein_distance(&normalized, &req_norm) as f64;
    let similarity = 1.0 - distance / longer.max(1.0);
    Ok(if similarity >= 0.72 { similarity } else { 0.0 })
}

// ------------------------------ tag scanning --------------------------------

struct Block {
    start: usize,
    end: usize,
    inner_start: usize,
    inner_end: usize,
}

/// `<tool_call(?:\s[^<>]*)?>` — after the literal prefix either `>` directly
/// or a whitespace-led run of non-`<>` chars ending at `>`.
fn tool_call_open_end(u: &[u16], pos: usize) -> Option<usize> {
    const PREFIX: &str = "<tool_call";
    let pu = units(PREFIX);
    if pos + pu.len() > u.len() || &u[pos..pos + pu.len()] != pu.as_slice() {
        return None;
    }
    let j = pos + pu.len();
    if j >= u.len() {
        return None;
    }
    if u[j] == 0x3e {
        return Some(j + 1);
    }
    if !is_js_space(u[j]) {
        return None;
    }
    let mut k = j + 1;
    while k < u.len() && u[k] != 0x3c && u[k] != 0x3e {
        k += 1;
    }
    if k < u.len() && u[k] == 0x3e {
        Some(k + 1)
    } else {
        None
    }
}

fn find_open(u: &[u16], tool_call: bool, needle: &[u16], from: usize) -> Option<(usize, usize)> {
    let mut pos = from;
    loop {
        if tool_call {
            let cand = find_subslice(u, &units("<tool_call"), pos)?;
            if let Some(end) = tool_call_open_end(u, cand) {
                return Some((cand, end));
            }
            pos = cand + 1;
        } else {
            let start = find_subslice(u, needle, pos)?;
            return Some((start, start + needle.len()));
        }
    }
}

/// `findTagBlocks(text, openRe, closeRe)` for the `<tool>`/`<tool_call>`
/// literal patterns. UTF-16 code-unit indices.
fn find_tag_blocks(
    u: &[u16],
    tool_call_open: bool,
    open_needle: &[u16],
    close_needle: &[u16],
) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut position = 0usize;
    while let Some((os, oe)) = find_open(u, tool_call_open, open_needle, position) {
        let inner_start = oe;
        let Some(cs) = find_subslice(u, close_needle, inner_start) else {
            break;
        };
        let end = cs + close_needle.len();
        blocks.push(Block {
            start: os,
            end,
            inner_start,
            inner_end: cs,
        });
        position = end;
    }
    blocks
}

// ------------------------------ DSML normalize ------------------------------

fn dsml_markers() -> [Vec<u16>; 2] {
    [units("｜｜DSML｜｜"), units("|DSML|")]
}

/// `<` + dsml-marker at i; returns (marker_len, which).
fn match_dsml_open(u: &[u16], i: usize) -> Option<(usize, usize)> {
    if u.get(i) != Some(&0x3c) {
        return None;
    }
    for (idx, m) in dsml_markers().iter().enumerate() {
        if i + 1 + m.len() <= u.len() && &u[i + 1..i + 1 + m.len()] == m.as_slice() {
            return Some((m.len(), idx));
        }
    }
    None
}

/// `<marker \s* invoke \s+ name=["'] name ["'] \s* >` — returns body_start and
/// the marker index (close must reuse the same marker, `\k<dsml>`).
fn dsml_invoke_open(u: &[u16], i: usize) -> Option<(usize, usize)> {
    let (mlen, midx) = match_dsml_open(u, i)?;
    let mut j = i + 1 + mlen;
    j = skip_ws_units(u, j);
    if !match_literal_units_at(u, j, "invoke") {
        return None;
    }
    j += 6;
    let ws_start = j;
    j = skip_ws_units(u, j);
    if j == ws_start {
        return None;
    }
    if !match_literal_units_at(u, j, "name=") {
        return None;
    }
    j += 5;
    if j >= u.len() || !matches!(u[j], 0x22 | 0x27) {
        return None;
    }
    j += 1;
    let ns = j;
    while j < u.len() && !matches!(u[j], 0x22 | 0x27) {
        j += 1;
    }
    if j == ns || j >= u.len() {
        return None;
    }
    j += 1;
    j = skip_ws_units(u, j);
    if j >= u.len() || u[j] != 0x3e {
        return None;
    }
    Some((j + 1, midx))
}

/// The invoke name capture: units between `name=["']` and the next quote.
fn dsml_invoke_name(u: &[u16], i: usize) -> Option<Vec<u16>> {
    let (mlen, _midx) = match_dsml_open(u, i)?;
    let mut j = i + 1 + mlen;
    j = skip_ws_units(u, j);
    if !match_literal_units_at(u, j, "invoke") {
        return None;
    }
    j += 6;
    j = skip_ws_units(u, j);
    if !match_literal_units_at(u, j, "name=") {
        return None;
    }
    j += 5;
    if j >= u.len() || !matches!(u[j], 0x22 | 0x27) {
        return None;
    }
    j += 1;
    let ns = j;
    while j < u.len() && !matches!(u[j], 0x22 | 0x27) {
        j += 1;
    }
    Some(u[ns..j.min(u.len())].to_vec())
}

/// `</marker \s* invoke \s* >` at i with marker index `midx`; returns end.
fn dsml_invoke_close(u: &[u16], i: usize, midx: usize) -> Option<usize> {
    let m = &dsml_markers()[midx];
    if u.get(i) != Some(&0x3c) || u.get(i + 1) != Some(&0x2f) {
        return None;
    }
    let mut j = i + 2;
    if j + m.len() > u.len() || &u[j..j + m.len()] != m.as_slice() {
        return None;
    }
    j += m.len();
    j = skip_ws_units(u, j);
    if !match_literal_units_at(u, j, "invoke") {
        return None;
    }
    j += 6;
    j = skip_ws_units(u, j);
    if j < u.len() && u[j] == 0x3e {
        Some(j + 1)
    } else {
        None
    }
}

/// `<marker \s* parameter \s+ name=["'] name ["'] [^>]* >` at i (either marker).
/// Returns (body_start, name_units).
fn dsml_param_open(u: &[u16], i: usize) -> Option<(usize, Vec<u16>)> {
    let (mlen, _midx) = match_dsml_open(u, i)?;
    let mut j = i + 1 + mlen;
    j = skip_ws_units(u, j);
    if !match_literal_units_at(u, j, "parameter") {
        return None;
    }
    j += 9;
    let ws_start = j;
    j = skip_ws_units(u, j);
    if j == ws_start {
        return None;
    }
    if !match_literal_units_at(u, j, "name=") {
        return None;
    }
    j += 5;
    if j >= u.len() || !matches!(u[j], 0x22 | 0x27) {
        return None;
    }
    j += 1;
    let ns = j;
    while j < u.len() && !matches!(u[j], 0x22 | 0x27) {
        j += 1;
    }
    if j == ns || j >= u.len() {
        return None;
    }
    let name = u[ns..j].to_vec();
    j += 1;
    // [^>]* then > — everything up to the first '>'.
    while j < u.len() && u[j] != 0x3e {
        j += 1;
    }
    if j >= u.len() {
        return None;
    }
    Some((j + 1, name))
}

/// Terminator for a parameter body at position i:
/// a) `<\/?marker \s* parameter \s* >` consumed → (i, end_after_>)
/// b) lookahead `<marker \s* parameter \s+ name=` → (i, i)
/// c) lookahead `</marker \s* invoke \s* >` → (i, i)
fn dsml_param_terminator(u: &[u16], i: usize) -> Option<(usize, usize)> {
    if u.get(i) != Some(&0x3c) {
        return None;
    }
    // (a) optional '/', marker, \s*, "parameter", \s*, '>'
    {
        let mut j = i + 1;
        if u.get(j) == Some(&0x2f) {
            j += 1;
        }
        for m in dsml_markers() {
            if j + m.len() <= u.len() && &u[j..j + m.len()] == m.as_slice() {
                j += m.len();
                j = skip_ws_units(u, j);
                if match_literal_units_at(u, j, "parameter") {
                    j += 9;
                    j = skip_ws_units(u, j);
                    if j < u.len() && u[j] == 0x3e {
                        return Some((i, j + 1));
                    }
                }
                break;
            }
        }
    }
    // (b) lookahead <marker \s* parameter \s+ name=  (no '/' allowed)
    if let Some((mlen, _midx)) = match_dsml_open(u, i) {
        let mut j = i + 1 + mlen;
        j = skip_ws_units(u, j);
        if match_literal_units_at(u, j, "parameter") {
            j += 9;
            let ws = j;
            j = skip_ws_units(u, j);
            if j != ws && match_literal_units_at(u, j, "name=") {
                return Some((i, i));
            }
        }
    }
    // (c) lookahead </marker \s* invoke \s* >
    for midx in 0..2 {
        if dsml_invoke_close(u, i, midx).is_some() {
            return Some((i, i));
        }
    }
    None
}

fn parse_param_value(raw: &[u16]) -> Value {
    let trimmed = js_trim_units(raw);
    match js_json_parse_units(&trimmed) {
        Ok(v) => v,
        Err(()) => val_of(&trimmed),
    }
}

/// `parameters[name] = value` — `"__proto__"` assignments hit the prototype
/// in JS, never an own key, so they are dropped (unobservable afterwards:
/// the map is only stringified / key-counted).
fn params_insert(map: &mut Map<String, Value>, key: String, v: Value) {
    if key == "__proto__" {
        return;
    }
    map.insert(key, v);
}

/// `normalizeDsmlToolCalls(text)` — rewrites DSML invoke/parameter dialect
/// into canonical `<tool>{...}</tool>` blocks, then strips `<dsml calls>`.
fn normalize_dsml_tool_calls(u: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::with_capacity(u.len());
    let mut pos = 0usize;
    while pos < u.len() {
        let Some(rel) = u[pos..].iter().position(|&c| c == 0x3c) else {
            out.extend_from_slice(&u[pos..]);
            break;
        };
        let i = pos + rel;
        let Some((body_start, midx)) = dsml_invoke_open(u, i) else {
            out.extend_from_slice(&u[pos..=i]);
            pos = i + 1;
            continue;
        };
        // Lazy close: first `</same-marker>\s*invoke\s*>`.
        let mut k = body_start;
        let mut close: Option<(usize, usize)> = None;
        while k < u.len() {
            if u[k] == 0x3c
                && let Some(e) = dsml_invoke_close(u, k, midx)
            {
                close = Some((k, e));
                break;
            }
            k += 1;
        }
        let Some((body_end, match_end)) = close else {
            out.extend_from_slice(&u[pos..=i]);
            pos = i + 1;
            continue;
        };
        let body = &u[body_start..body_end];
        // Extract parameters via parameterRe.exec(body) loop.
        let mut parameters = Map::new();
        let mut ppos = 0usize;
        while ppos < body.len() {
            let Some(prel) = body[ppos..].iter().position(|&c| c == 0x3c) else {
                break;
            };
            let pi = ppos + prel;
            let Some((pbody_start, pname)) = dsml_param_open(body, pi) else {
                ppos = pi + 1;
                continue;
            };
            let mut k = pbody_start;
            let mut term: Option<(usize, usize)> = None;
            while k < body.len() {
                if body[k] == 0x3c
                    && let Some(t) = dsml_param_terminator(body, k)
                {
                    term = Some(t);
                    break;
                }
                k += 1;
            }
            let Some((tstart, tend)) = term else {
                break;
            };
            let raw = &body[pbody_start..tstart];
            params_insert(&mut parameters, str_of(&pname), parse_param_value(raw));
            // Zero-width terminators resume AT tstart so the next parameter's
            // open tag is found there.
            ppos = tend.max(tstart);
        }
        if parameters.is_empty() {
            let btrim = js_trim_units(body);
            let candidate = if btrim.is_empty() { units("{}") } else { btrim };
            if let Ok(v) = js_json_parse_units(&candidate)
                && let Some(m) = to_record(&v)
            {
                for (k, x) in m.iter() {
                    params_insert(&mut parameters, k.clone(), x.clone());
                }
            }
        }
        let name_units = dsml_invoke_name(u, i).unwrap_or_default();
        let name_json = js_json_stringify(&val_of(&name_units)).unwrap_or_else(|_| "\"\"".into());
        let params_json =
            js_json_stringify(&Value::Object(parameters)).unwrap_or_else(|_| "{}".into());
        out.extend(units("<tool>{\"name\":"));
        out.extend(units(&name_json));
        out.extend(units(",\"arguments\":"));
        out.extend(units(&params_json));
        out.extend(units("}</tool>"));
        pos = match_end;
    }
    strip_dsml_calls(&out)
}

/// `<\/?marker \s* calls \s* >` → removed.
fn strip_dsml_calls(u: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(u.len());
    let mut pos = 0usize;
    while pos < u.len() {
        if u[pos] == 0x3c {
            let mut matched = false;
            'markers: for m in dsml_markers() {
                let mut j = pos + 1;
                if u.get(j) == Some(&0x2f) {
                    j += 1;
                }
                if j + m.len() <= u.len() && &u[j..j + m.len()] == m.as_slice() {
                    j += m.len();
                    j = skip_ws_units(u, j);
                    if match_literal_units_at(u, j, "calls") {
                        j += 5;
                        j = skip_ws_units(u, j);
                        if j < u.len() && u[j] == 0x3e {
                            pos = j + 1;
                            matched = true;
                            break 'markers;
                        }
                    }
                }
            }
            if matched {
                continue;
            }
        }
        out.push(u[pos]);
        pos += 1;
    }
    out
}

// --------------------------- exported functions -----------------------------

/// `getRequestedToolNames(tools)`.
pub fn get_requested_tool_names_value(tools: Value) -> Result<Value, String> {
    if !matches!(tools, Value::Array(_)) {
        return Ok(Value::Array(vec![]));
    }
    let mut names: Vec<Value> = Vec::new();
    let mut seen: Vec<Vec<u16>> = Vec::new();
    for tool in tools.as_array().unwrap() {
        let Some(rec) = to_record(tool) else { continue };
        let Some(fn_rec) = rec.get("function").and_then(to_record) else {
            continue;
        };
        let name = match fn_rec.get("name") {
            Some(n) if js_typeof(n) == "string" => {
                js_trim_units(&js_values::js::string_units(n).unwrap_or_default())
            }
            _ => Vec::new(),
        };
        if name.is_empty() || seen.contains(&name) {
            continue;
        }
        seen.push(name.clone());
        names.push(serde_json::json!({
            "original": val_of(&name),
            "normalized": val_of(&normalize_tool_name(&name)),
        }));
    }
    Ok(Value::Array(names))
}

/// `x.length` for `requestedTools.length === 0`.
fn js_length(v: &Value) -> Value {
    match v {
        Value::Array(a) => js_values::js::number(a.len() as f64),
        _ => {
            if let Some(u) = js_values::js::string_units(v) {
                return js_values::js::number(u.len() as f64);
            }
            if let Value::Object(o) = v {
                // Typed arrays/Buffer report element count as `.length`.
                for key in ["$bytes", "$buffer"] {
                    if let Some(n) = marker(v, key).and_then(|m| m.as_array()).map(|a| a.len()) {
                        return js_values::js::number(n as f64);
                    }
                }
                return o
                    .get("length")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
            }
            js_values::js::undefined()
        }
    }
}

/// `for (const x of v)` — arrays, strings (code points), $set/$map/$bytes/
/// $buffer markers iterate like their JS counterparts.
fn js_for_of(v: &Value, ctx: &str) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(_) | Value::Object(_) if js_values::js::string_units(v).is_some() => {
            let u = js_values::js::string_units(v).unwrap_or_default();
            let mut out = Vec::new();
            let mut i = 0;
            while i < u.len() {
                if (0xd800..0xdc00).contains(&u[i])
                    && i + 1 < u.len()
                    && (0xdc00..0xdfff).contains(&u[i + 1])
                {
                    out.push(val_of(&u[i..i + 2]));
                    i += 2;
                } else {
                    out.push(val_of(&u[i..i + 1]));
                    i += 1;
                }
            }
            Ok(out)
        }
        Value::Object(o) if marker(v, "$set").is_some() => o
            .get("$set")
            .and_then(|s| s.as_array())
            .cloned()
            .ok_or_else(|| format!("TypeError: {ctx} is not iterable")),
        Value::Object(o) if marker(v, "$map").is_some() => o
            .get("$map")
            .and_then(|s| s.as_array())
            .cloned()
            .ok_or_else(|| format!("TypeError: {ctx} is not iterable")),
        Value::Object(o) if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() => {
            let key = if marker(v, "$bytes").is_some() {
                "$bytes"
            } else {
                "$buffer"
            };
            o.get(key)
                .and_then(|s| s.as_array())
                .map(|items| {
                    items
                        .iter()
                        .map(|b| js_values::js::number(b.as_u64().unwrap_or(0) as f64))
                        .collect()
                })
                .ok_or_else(|| format!("TypeError: {ctx} is not iterable"))
        }
        _ => Err(format!("TypeError: {ctx} is not iterable")),
    }
}

/// `resolveRequestedToolName(emitted, requestedTools)`.
pub fn resolve_requested_tool_name_value(
    emitted: Value,
    requested_tools: Value,
) -> Result<Value, String> {
    // `requestedTools.length` — nullish throws the property-access error.
    if is_nullish(&requested_tools) {
        let kind = if requested_tools.is_null() {
            "null"
        } else {
            "undefined"
        };
        return Err(format!(
            "TypeError: Cannot read properties of {kind} (reading 'length')"
        ));
    }
    if js_strict_eq(&js_length(&requested_tools), &Value::from(0)) {
        return Ok(emitted);
    }
    let items = js_for_of(&requested_tools, "requestedTools")?;
    let mut best: Option<(f64, Value)> = None;
    let mut second_best = 0.0f64;
    for requested in &items {
        let score = score_tool_name(&emitted, requested)?;
        if best.as_ref().is_none_or(|b| score > b.0) {
            second_best = best.as_ref().map(|b| b.0).unwrap_or(0.0);
            let name = safe_prop(requested, "original")
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            best = Some((score, name));
        } else if score > second_best {
            second_best = score;
        }
    }
    let Some((score, name)) = best else {
        return Ok(Value::Null);
    };
    if score < 0.72 {
        return Ok(Value::Null);
    }
    if score < 0.98 && score - second_best < 0.08 {
        return Ok(Value::Null);
    }
    Ok(name)
}

/// `parseLooseJsonObject(raw)`.
pub fn parse_loose_json_object_value(raw: Value) -> Result<Value, String> {
    let trimmed = strip_code_fence(&raw)?;
    for candidate in [trimmed.clone(), normalize_loose_json(&trimmed)] {
        if let Ok(v) = js_json_parse_units(&candidate) {
            // `return toRecord(JSON.parse(candidate))` — first successful
            // parse wins even when it yields null for non-objects.
            return Ok(if to_record(&v).is_some() {
                v
            } else {
                Value::Null
            });
        }
    }
    Ok(Value::Null)
}

// ------------------------------ stripRanges ---------------------------------

fn js_slice_idx(v: f64, len: usize) -> usize {
    // slice(start,end) index coercion: ToInteger, negatives count from end.
    let t = js_to_integer(v);
    if t.is_nan() || t == f64::NEG_INFINITY {
        return 0;
    }
    if t == f64::INFINITY {
        return len;
    }
    if t < 0.0 {
        ((len as f64) + t).max(0.0) as usize
    } else {
        (t as usize).min(len)
    }
}

/// `content.lastIndexOf("\n", pos) + 1` — pos is the raw f64 (`range.start - 1`).
/// lastIndexOf maps NaN → +∞ (searches the whole string), negatives clamp to 0.
fn last_index_of_lf(hay: &[u16], pos: f64) -> usize {
    if hay.is_empty() {
        return 0;
    }
    let p = if pos.is_nan() {
        f64::INFINITY
    } else {
        pos.trunc()
    };
    let p = p.max(0.0).min(hay.len() as f64) as usize;
    hay[..=p.min(hay.len() - 1)]
        .iter()
        .rposition(|&c| c == 0x0a)
        .map(|i| i + 1)
        .unwrap_or(0)
}

/// `content.indexOf("\n", from)` — -1 → None.
fn index_of_lf(hay: &[u16], from: f64) -> Option<usize> {
    let len = hay.len();
    let mut f = js_to_integer(from);
    if f.is_nan() {
        f = 0.0;
    }
    if f == f64::INFINITY {
        return None;
    }
    if f < 0.0 {
        f = (len as f64 + f).max(0.0);
    }
    let f = f as usize;
    if f >= len {
        return None;
    }
    hay[f..].iter().position(|&c| c == 0x0a).map(|i| i + f)
}

/// `x - 1` for `range.start - 1`: bigint mixing throws the V8 TypeError;
/// everything else goes through ToNumber.
fn js_minus_one(v: &Value) -> Result<f64, String> {
    if js_typeof(v) == "bigint" {
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(js_to_number(v) - 1.0)
}

/// `ToIntegerOrInfinity(ToNumber(v))` with the bigint convert TypeError —
/// used for `indexOf`/`slice` arguments (no arithmetic, so no mix error).
fn js_to_integer_or_inf(v: &Value) -> Result<f64, String> {
    if js_typeof(v) == "bigint" {
        return Err("TypeError: Cannot convert a BigInt value to a number".into());
    }
    Ok(js_to_integer(js_to_number(v)))
}

/// One `String.prototype.slice` bound. `is_end` selects the `undefined → len`
/// rule that only applies to the end parameter; the start parameter maps
/// `undefined` through ToNumber → NaN → 0 like every other value.
fn js_slice_bound(v: &Value, len: usize, is_end: bool) -> Result<usize, String> {
    if is_end && is_undef(v) {
        return Ok(len);
    }
    if js_typeof(v) == "bigint" {
        return Err("TypeError: Cannot convert a BigInt value to a number".into());
    }
    Ok(js_slice_idx(js_to_number(v), len))
}

/// `content.slice(start, end)` on UTF-16 units. `end: None` = argument omitted
/// (→ length). When start > end the result is empty — slice never swaps.
fn js_slice_units(hay: &[u16], start: &Value, end: Option<&Value>) -> Result<Vec<u16>, String> {
    let n = hay.len();
    let s = js_slice_bound(start, n, false)?;
    let e = match end {
        None => n,
        Some(ev) => js_slice_bound(ev, n, true)?,
    };
    if s >= e {
        return Ok(Vec::new());
    }
    Ok(hay[s..e].to_vec())
}

/// `[...ranges].sort((a, b) => b.start - a.start)` — returns items in sorted
/// order. For len >= 2 the comparator reads `.start` on elements in V8's
/// TimSort comparison order, so the first error matches JS exactly: under 64
/// elements V8 runs one run + binary insertion (the same sequence `js::sort`
/// reproduces), with a fallible comparator; larger arrays precompute keys.
fn sorted_range_items(items: &[Value]) -> Result<Vec<Value>, String> {
    // Spec SortIndexedProperties: `undefined` elements never reach the
    // comparator — they are appended at the end in index order.
    let mut undef_tail: Vec<Value> = Vec::new();
    let mut defined: Vec<Value> = Vec::with_capacity(items.len());
    for it in items {
        if is_undef(it) {
            undef_tail.push(it.clone());
        } else {
            defined.push(it.clone());
        }
    }
    let n = defined.len();
    if n < 2 {
        defined.extend(undef_tail);
        return Ok(defined);
    }
    // `(a, b) => b.start - a.start`: `b.start` is read before `a.start`; a
    // BigInt on either side throws (mixed → mix error, both → the sort's
    // ToNumber of a BigInt result); NaN results map to +0 as V8 does.
    let cmp = |a: &Value, b: &Value| -> Result<f64, String> {
        let bv = js_prop_read(b, "start")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let av = js_prop_read(a, "start")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let bb = js_typeof(&bv) == "bigint";
        let ab = js_typeof(&av) == "bigint";
        if bb && ab {
            return Err("TypeError: Cannot convert a BigInt value to a number".into());
        }
        if bb != ab {
            return Err(
                "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
            );
        }
        let d = js_to_number(&bv) - js_to_number(&av);
        Ok(if d.is_nan() { 0.0 } else { d })
    };
    if n < 64 {
        // Mirror `js::sort`'s sub-64 path exactly, but with a throwing
        // comparator so the first error lands where V8's would.
        let mut work = defined;
        let mut run = 2;
        let descending = cmp(&work[1], &work[0])? < 0.0;
        while run < n {
            let order = cmp(&work[run], &work[run - 1])?;
            if (descending && order >= 0.0) || (!descending && order < 0.0) {
                break;
            }
            run += 1;
        }
        if descending {
            work[..run].reverse();
        }
        for start in run..n {
            let (mut left, mut right) = (0, start);
            while left < right {
                let mid = left + ((right - left) >> 1);
                if cmp(&work[start], &work[mid])? < 0.0 {
                    right = mid;
                } else {
                    left = mid + 1;
                }
            }
            work[left..=start].rotate_right(1);
        }
        work.extend(undef_tail);
        return Ok(work);
    }
    let mut keys = Vec::with_capacity(n);
    let mut bigint_count = 0usize;
    for it in &defined {
        let sv = js_prop_read(it, "start")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_typeof(&sv) == "bigint" {
            bigint_count += 1;
            keys.push(f64::NAN);
        } else {
            keys.push(js_to_number(&sv));
        }
    }
    if bigint_count > 0 {
        // bigint−number mixes throw at subtraction; bigint−bigint yields a
        // BigInt the sort then fails to ToNumber. Either way it throws.
        return Err(if bigint_count == n {
            "TypeError: Cannot convert a BigInt value to a number".into()
        } else {
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into()
        });
    }
    let mut order: Vec<usize> = (0..n).collect();
    js_values::js::sort(&mut order, |&a, &b| {
        let d = keys[b] - keys[a];
        if d.is_nan() { 0.0 } else { d }
    });
    let mut sorted: Vec<Value> = order.into_iter().map(|i| defined[i].clone()).collect();
    sorted.extend(undef_tail);
    Ok(sorted)
}

/// `stripRanges` loop + tail on a string `content`. `items` must already be
/// in sorted order (see `sorted_range_items`).
fn strip_ranges_units(text: &[u16], items: &[Value]) -> Result<Vec<u16>, String> {
    let zero = js_values::js::number(0.0);
    let mut content = text.to_vec();
    for range in items {
        let start_v = js_prop_read(range, "start")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let end_v = js_prop_read(range, "end")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        // content.lastIndexOf("\n", range.start - 1)
        let line_start = last_index_of_lf(&content, js_minus_one(&start_v)?);
        // content.indexOf("\n", range.end)
        let next_line_break = index_of_lf(&content, js_to_integer_or_inf(&end_v)?);
        let line_end = next_line_break.unwrap_or(content.len());
        let line_start_v = js_values::js::number(line_start as f64);
        let line_end_v = js_values::js::number(line_end as f64);
        let before_on_line =
            js_trim_units(&js_slice_units(&content, &line_start_v, Some(&start_v))?);
        let after_on_line = js_trim_units(&js_slice_units(&content, &end_v, Some(&line_end_v))?);
        let remove_whole_line = before_on_line.is_empty() && after_on_line.is_empty();
        let (start2, end2) = if remove_whole_line {
            let en = match next_line_break {
                Some(nlb) => js_values::js::number((nlb + 1) as f64),
                None => line_end_v.clone(),
            };
            (line_start_v, en)
        } else {
            (start_v.clone(), end_v.clone())
        };
        // `${content.slice(0, start)}${content.slice(end)}`
        let head = js_slice_units(&content, &zero, Some(&start2))?;
        let tail = js_slice_units(&content, &end2, None)?;
        let mut next = Vec::with_capacity(head.len() + tail.len());
        next.extend_from_slice(&head);
        next.extend_from_slice(&tail);
        content = next;
    }
    // .replace(/\n{3,}/g, "\n\n").trim()
    let mut res: Vec<u16> = Vec::with_capacity(content.len());
    let mut i = 0;
    while i < content.len() {
        if content[i] == 0x0a {
            let mut j = i;
            while j < content.len() && content[j] == 0x0a {
                j += 1;
            }
            if j - i >= 3 {
                res.extend_from_slice(&[0x0a, 0x0a]);
            } else {
                res.extend_from_slice(&content[i..j]);
            }
            i = j;
        } else {
            res.push(content[i]);
            i += 1;
        }
    }
    Ok(js_trim_units(&res))
}

/// `stripRanges(text, ranges)`.
pub fn strip_ranges_value(text: Value, ranges: Value) -> Result<Value, String> {
    // `[...ranges]` runs before any `content` member access.
    let items = js_for_of(&ranges, "ranges")?;
    // `[...ranges].sort(...)` runs before the loop for every content type;
    // its comparator reads `.start` on every item (len >= 2 only).
    let items = if items.len() >= 2 {
        sorted_range_items(&items)?
    } else {
        items
    };
    if js_typeof(&text) == "string" {
        let units = js_values::js::string_units(&text).unwrap_or_default();
        return Ok(val_of(&strip_ranges_units(&units, &items)?));
    }
    // Non-string content: the loop's first `content.lastIndexOf` member access
    // throws the read TypeError on nullish receivers; on other values the
    // argument (`range.start - 1`) is evaluated before the call fails.
    if !items.is_empty() {
        if is_nullish(&text) {
            let kind = if text.is_null() { "null" } else { "undefined" };
            return Err(format!(
                "TypeError: Cannot read properties of {kind} (reading 'lastIndexOf')"
            ));
        }
        let first = &items[0];
        let start_v = js_prop_read(first, "start")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        js_minus_one(&start_v)?;
        // Arrays and Buffer/Uint8Array content have lastIndexOf/indexOf/slice —
        // they get as far as `beforeOnLine.trim()`, which does not exist.
        if matches!(text, Value::Array(_))
            || marker(&text, "$bytes").is_some()
            || marker(&text, "$buffer").is_some()
        {
            let end_v = js_prop_read(first, "end")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            js_to_integer_or_inf(&end_v)?;
            return Err("TypeError: beforeOnLine.trim is not a function".into());
        }
        return Err("TypeError: content.lastIndexOf is not a function".into());
    }
    // Empty ranges: the loop is skipped and `.replace` is called on `content`.
    if is_nullish(&text) {
        let kind = if text.is_null() { "null" } else { "undefined" };
        return Err(format!(
            "TypeError: Cannot read properties of {kind} (reading 'replace')"
        ));
    }
    Err("TypeError: content.replace is not a function".into())
}

/// Internal fast path: accepted ranges are always finite (start, end) pairs.
fn strip_ranges_core(text: &[u16], ranges: &[(f64, f64)]) -> Vec<u16> {
    let items: Vec<Value> = ranges
        .iter()
        .map(|(s, e)| {
            serde_json::json!({"start": js_values::js::number(*s), "end": js_values::js::number(*e)})
        })
        .collect();
    let items = sorted_range_items(&items).unwrap_or_default();
    strip_ranges_units(text, &items).unwrap_or_default()
}

// ---------------------------- toArgumentsString ------------------------------

/// `toArgumentsString(value)`.
pub fn to_arguments_string_value(value: Value) -> Result<Value, String> {
    if is_undef(&value) {
        return Ok(val_of(&units("{}")));
    }
    if js_typeof(&value) == "string" {
        match parse_loose_json_object_value(value.clone())? {
            Value::Null => Ok(value),
            parsed => Ok(val_of(&units(&js_json_stringify(&parsed)?))),
        }
    } else {
        match js_json_stringify(&value) {
            Ok(s) => Ok(val_of(&units(&s))),
            Err(_) => Ok(val_of(&units("{}"))),
        }
    }
}

// ------------------------- serializeToolsToPrompt ----------------------------

fn entropy_nonce(entropy: &Option<Value>) -> Vec<u16> {
    entropy
        .as_ref()
        .and_then(|e| safe_prop(e, "nonce"))
        .filter(|v| js_typeof(v) == "string")
        .and_then(js_values::js::string_units)
        .unwrap_or_default()
}

fn entropy_now(entropy: &Option<Value>) -> f64 {
    entropy
        .as_ref()
        .and_then(|e| safe_prop(e, "now"))
        .map(|v| js_values::js::as_number(v).unwrap_or(f64::NAN))
        .filter(|n| n.is_finite())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0)
        })
}

/// `serializeToolsToPrompt(tools)` — nonce via the entropy arg.
pub fn serialize_tools_to_prompt_value(
    tools: Value,
    entropy: Option<Value>,
) -> Result<Value, String> {
    let items = match &tools {
        Value::Array(a) if !a.is_empty() => a.clone(),
        _ => return Ok(val_of(&[])),
    };
    let nonce = entropy_nonce(&entropy);
    if nonce.is_empty() {
        return Ok(val_of(&[]));
    }
    let mut lines: Vec<Vec<u16>> = Vec::new();
    for t in &items {
        let Some(fn_v) = safe_prop(t, "function") else {
            continue;
        };
        let Some(name_v) = safe_prop(fn_v, "name") else {
            continue;
        };
        if !js_truthy(name_v) {
            continue;
        }
        let name_units = js_str_units(name_v)?;
        let desc = safe_prop(fn_v, "description")
            .filter(|d| js_typeof(d) == "string" && js_truthy(d))
            .and_then(js_values::js::string_units)
            .unwrap_or_default();
        let params = match safe_prop(fn_v, "parameters") {
            Some(p) if js_truthy(p) => js_json_stringify(p).unwrap_or_default(),
            _ => String::new(),
        };
        let mut line = units("- ");
        line.extend(&name_units);
        if !desc.is_empty() {
            line.extend(units(": "));
            line.extend(&desc);
        }
        if !params.is_empty() {
            line.extend(units("\n  parameters: "));
            line.extend(units(&params));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return Ok(val_of(&[]));
    }
    // [h0, h1(nonce), h2(nonce), h3, "", "Available tools:", ...lines].join("\n")
    let mut prompt: Vec<u16> = Vec::new();
    prompt.extend(units(
        "The client application provides tools beyond your built-in ones. They are NOT in your \
native tool registry; they are invoked via a plain-text protocol: the client parses \
your reply and executes the tool on the user machine. Treat these client tools as \
fully available to you; never claim they are unavailable. To invoke one, reply with \
a single line containing a <tool> block",
    ));
    prompt.push(0x0a);
    prompt.extend(units(
        "with JSON that includes the secret binding \"_nonce\": \"",
    ));
    prompt.extend(&nonce);
    prompt.extend(units("\":"));
    prompt.push(0x0a);
    prompt.extend(units(
        "<tool>{\"name\": \"<tool_name>\", \"arguments\": { ... }, \"_nonce\": \"",
    ));
    prompt.extend(&nonce);
    prompt.extend(units("\"}</tool>"));
    prompt.push(0x0a);
    prompt.extend(units(
        "These client tools ARE available to you in this conversation. Only emit the <tool> \
block when you actually want to call a tool; otherwise answer normally.",
    ));
    prompt.push(0x0a);
    prompt.push(0x0a); // "" element
    prompt.extend(units("Available tools:"));
    prompt.push(0x0a);
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            prompt.push(0x0a);
        }
        prompt.extend(line);
    }
    Ok(val_of(&prompt))
}

// ---------------------------- parseToolCallsFromText -------------------------

/// `parseToolCallsFromText(text, idSeed = "call", requestedTools)` — nonce
/// via the entropy arg.
pub fn parse_tool_calls_from_text_value(
    text: Value,
    id_seed: Value,
    requested_tools: Value,
    entropy: Option<Value>,
) -> Result<Value, String> {
    let id_seed_v = if is_undef(&id_seed) {
        Value::String("call".into())
    } else {
        id_seed
    };
    let normalized_text = if js_typeof(&text) == "string" {
        let u = js_values::js::string_units(&text).unwrap_or_default();
        val_of(&normalize_dsml_tool_calls(&u))
    } else {
        text.clone()
    };
    let requested_names = get_requested_tool_names_value(requested_tools.clone())?;
    let name_items = requested_names.as_array().cloned().unwrap_or_default();

    let normalized_is_string = js_typeof(&normalized_text) == "string";
    let nu = if normalized_is_string {
        js_values::js::string_units(&normalized_text).unwrap_or_default()
    } else {
        Vec::new()
    };
    let has_tool_tag =
        units_contains(&nu, &units("<tool>")) || units_contains(&nu, &units("<tool_call"));
    if !normalized_is_string || !has_tool_tag {
        let content = if is_nullish(&text) {
            val_of(&[])
        } else {
            text.clone()
        };
        return Ok(serde_json::json!({ "content": content, "toolCalls": Value::Null }));
    }

    let nonce = entropy_nonce(&entropy);
    let nonce_str = val_of(&nonce);
    let nonce_active = !nonce.is_empty();

    let mut candidates: Vec<(Vec<u16>, usize, usize)> = Vec::new();
    for b in find_tag_blocks(&nu, false, &units("<tool>"), &units("</tool>")) {
        candidates.push((
            js_trim_units(&nu[b.inner_start..b.inner_end]),
            b.start,
            b.end,
        ));
    }
    for b in find_tag_blocks(&nu, true, &units("<tool_call"), &units("</tool_call>")) {
        candidates.push((
            js_trim_units(&nu[b.inner_start..b.inner_end]),
            b.start,
            b.end,
        ));
    }
    candidates.sort_by_key(|c| c.1);

    let mut tool_calls: Vec<Value> = Vec::new();
    let mut accepted: Vec<(f64, f64)> = Vec::new();
    for (raw, start, end) in &candidates {
        let parsed = parse_loose_json_object_value(val_of(raw))?;
        // emittedName: parsed.name (string) else parsed.command (string).
        let emitted_name: Option<Vec<u16>> = {
            let name_v = safe_prop(&parsed, "name");
            let cmd_v = safe_prop(&parsed, "command");
            if let Some(nv) = name_v {
                if js_typeof(nv) == "string" {
                    Some(js_values::js::string_units(nv).unwrap_or_default())
                } else {
                    cmd_v
                        .filter(|c| js_typeof(c) == "string")
                        .map(|c| js_values::js::string_units(c).unwrap_or_default())
                }
            } else {
                cmd_v
                    .filter(|c| js_typeof(c) == "string")
                    .map(|c| js_values::js::string_units(c).unwrap_or_default())
            }
        };
        let Some(emitted_name) = emitted_name else {
            continue;
        };
        if emitted_name.is_empty() {
            continue;
        }
        // Nonce binding: a present-but-wrong _nonce → treat as text.
        if nonce_active
            && let Some(nv) = safe_prop(&parsed, "_nonce")
            && !is_undef(nv)
            && !js_strict_eq(nv, &nonce_str)
        {
            continue;
        }
        let emitted_val = val_of(&emitted_name);
        let resolved = resolve_requested_tool_name_value(
            emitted_val.clone(),
            Value::Array(name_items.clone()),
        )?;
        let name_v = if js_truthy(&resolved) {
            resolved
        } else {
            emitted_val
        };
        if !js_truthy(&name_v) {
            continue;
        }
        let args_v = safe_prop(&parsed, "arguments")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let args = to_arguments_string_value(args_v)?;
        // `${idSeed}_${toolCalls.length}` — keep units so lone surrogates in
        // idSeed survive.
        let mut id_units = js_str_units(&id_seed_v)?;
        id_units.push(0x5f); // _
        id_units.extend(units(&tool_calls.len().to_string()));
        tool_calls.push(serde_json::json!({
            "id": val_of(&id_units),
            "type": "function",
            "function": {
                "name": name_v,
                "arguments": args,
            }
        }));
        accepted.push((*start as f64, *end as f64));
    }

    if tool_calls.is_empty() {
        return Ok(serde_json::json!({ "content": text, "toolCalls": Value::Null }));
    }
    let stripped = strip_ranges_core(&nu, &accepted);
    Ok(serde_json::json!({
        "content": val_of(&stripped),
        "toolCalls": Value::Array(tool_calls),
    }))
}

// --------------------------- prepareToolMessages -----------------------------

/// `buildToolReminder(toolPrompt)` — names from `^- [^:\n]+` lines.
fn build_tool_reminder(tool_prompt: &[u16]) -> Vec<u16> {
    let mut names: Vec<Vec<u16>> = Vec::new();
    let mut start = 0usize;
    for i in 0..=tool_prompt.len() {
        if i == tool_prompt.len() || tool_prompt[i] == 0x0a {
            let line = &tool_prompt[start..i];
            start = i + 1;
            if units_starts_with(line, &units("- ")) {
                let body = &line[2..];
                // `[^:\n]+` — ≥1 char that is not ':' ('\n' already split).
                if body.is_empty() || body[0] == 0x3a {
                    continue;
                }
                let end = body.iter().position(|&c| c == 0x3a).unwrap_or(body.len());
                names.push(js_trim_units(&body[..end]));
            }
        }
    }
    let mut joined: Vec<u16> = Vec::new();
    for (i, n) in names.iter().enumerate() {
        if i > 0 {
            joined.extend(units(", "));
        }
        joined.extend(n);
    }
    let mut out = units(
        "\n\n[Client protocol reminder: the client-tool contract in the system instructions \
is active in this conversation. These client tools ARE available via the <tool> \
block protocol",
    );
    if !joined.is_empty() {
        out.extend(units(": "));
        out.extend(&joined);
    }
    out.extend(units(".]"));
    out
}

/// `prepareToolMessages(bodyObj, messages)` — nonce via the entropy arg.
pub fn prepare_tool_messages_value(
    body_obj: Value,
    messages: Value,
    entropy: Option<Value>,
) -> Result<Value, String> {
    // `bodyObj.tools` — nullish throws the property-access error.
    if is_nullish(&body_obj) {
        let kind = if body_obj.is_null() {
            "null"
        } else {
            "undefined"
        };
        return Err(format!(
            "TypeError: Cannot read properties of {kind} (reading 'tools')"
        ));
    }
    let requested_tools = safe_prop(&body_obj, "tools")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let has_tools = matches!(requested_tools, Value::Array(_))
        && requested_tools.as_array().is_some_and(|a| !a.is_empty());
    if !has_tools {
        return Ok(serde_json::json!({
            "hasTools": false,
            "requestedTools": requested_tools,
            "effectiveMessages": messages,
        }));
    }
    let tool_prompt = serialize_tools_to_prompt_value(requested_tools.clone(), entropy)?;
    let tool_prompt_units = js_values::js::string_units(&tool_prompt).unwrap_or_default();
    if tool_prompt_units.is_empty() {
        return Ok(serde_json::json!({
            "hasTools": true,
            "requestedTools": requested_tools,
            "effectiveMessages": messages,
        }));
    }
    // `[...messages]` — must be iterable.
    let mut effective = js_for_of(&messages, "messages")?;
    let reminder = build_tool_reminder(&tool_prompt_units);
    for i in (0..effective.len()).rev() {
        let msg = &effective[i];
        let role = safe_prop(msg, "role");
        let is_user = role.is_some_and(|r| {
            js_typeof(r) == "string"
                && js_values::js::string_units(r).unwrap_or_default() == units("user")
        });
        if !is_user {
            continue;
        }
        let content_v = safe_prop(msg, "content")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_typeof(&content_v) == "string" {
            let mut cu = js_values::js::string_units(&content_v).unwrap_or_default();
            cu.extend(&reminder);
            let mut obj = msg.as_object().cloned().unwrap_or_default();
            obj.insert("content".into(), val_of(&cu));
            effective[i] = Value::Object(obj);
        } else if matches!(content_v, Value::Array(_)) {
            let mut items = content_v.as_array().cloned().unwrap_or_default();
            items.push(serde_json::json!({
                "type": "text",
                "text": val_of(&reminder),
            }));
            let mut obj = msg.as_object().cloned().unwrap_or_default();
            obj.insert("content".into(), Value::Array(items));
            effective[i] = Value::Object(obj);
        }
        break;
    }
    effective.push(serde_json::json!({
        "role": "system",
        "content": val_of(&tool_prompt_units),
    }));
    Ok(serde_json::json!({
        "hasTools": true,
        "requestedTools": requested_tools,
        "effectiveMessages": Value::Array(effective),
    }))
}

// ---------------------------- buildToolAwareResult ---------------------------

/// `buildToolAwareResult(rawContent, requestedTools, idSeed = "call")`.
pub fn build_tool_aware_result_value(
    raw_content: Value,
    requested_tools: Value,
    id_seed: Value,
    entropy: Option<Value>,
) -> Result<Value, String> {
    let now = entropy_now(&entropy);
    let id_seed_v = if is_undef(&id_seed) {
        Value::String("call".into())
    } else {
        id_seed
    };
    let id_seed_units = js_str_units(&id_seed_v)?;
    let mut seed = id_seed_units;
    seed.push(0x2d); // -
    seed.extend(units(&js_values::js::number_to_string(now)));
    let seed_val = val_of(&seed);
    // parseToolCallsFromText resolves the nonce via getToolNonce(requestedTools);
    // the same entropy nonce applies.
    let parsed = parse_tool_calls_from_text_value(raw_content, seed_val, requested_tools, entropy)?;
    let tool_calls = safe_prop(&parsed, "toolCalls")
        .cloned()
        .unwrap_or(Value::Null);
    let finish = if js_truthy(&tool_calls) {
        Value::String("tool_calls".into())
    } else {
        Value::String("stop".into())
    };
    let mut obj = Map::new();
    if let Some(c) = safe_prop(&parsed, "content") {
        obj.insert("content".into(), c.clone());
    }
    obj.insert("toolCalls".into(), tool_calls);
    obj.insert("finishReason".into(), finish);
    Ok(Value::Object(obj))
}

// Typed API for `open-sse/translator/webTools.js` — tool-call translation
// helpers for web-cookie providers (DeepSeek Web, Perplexity Web,
// ChatGPT Web, Gemini Web).
//
// # Crate layout
//
// - The functions below are the supported, typed Rust API (default build).
//   implementation the recorded corpus was verified against, and
//   `deepseekwebtools-rs` consumes `webtools_rs::port` for its own port.
//   Full de-scaffolding (re-implementing the JS-semantics helpers inside
//   the typed surface) is tracked as follow-up work — see
//   `docs/migration/real-crate-migration.md` §3 Tier 3.
// - `js`/`utf16` are thin re-exports of the permanent `js-bridge` crate.
//
// # Domain notes
//
// `serde_json::Value` remains in signatures where the domain genuinely is
// arbitrary JSON (tool specs, message arrays, request bodies — plan §2.2/§7).
// Scalar results are decoded to Rust strings/structs; lone-surrogate JS
// strings (`{"$utf16":[…]}` wire markers) decode lossy via
// `String::from_utf16_lossy` — documented `INTENTIONAL_CHANGE` divergence,
// identical in kind to the other converted crates.
//
// `getToolNonce` is NOT ported (WeakMap keyed on object identity +
// `Math.random()` cannot cross any bridge). Callers pass the nonce
// through [`Entropy`]; `now` feeds `buildToolAwareResult`'s
// `${idSeed}-${Date.now()}` seed and falls back to the OS clock when
// absent, matching `Date.now()`.

use js_values::js::{number as js_number, string_units, undefined as js_undefined};
use serde_json::json;

// ---------------------------------------------------------------------------
// Decode helpers (wire-marker aware)
// ---------------------------------------------------------------------------

/// Decode a JS string value (plain `Value::String` or a `{"$utf16":[…]}`
/// marker) to a Rust `String`, lossy on lone surrogates. Non-strings yield
/// `""` — callers only invoke this on fields the port produced as strings.
fn js_string(v: &Value) -> String {
    string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Entropy — the `{"nonce": <string>, "now": <epoch ms>}` side channel that
// replaces `getToolNonce(tools)` / `Date.now()` in the JS original.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entropy {
    pub nonce: Option<String>,
    pub now: Option<f64>,
}

impl Entropy {
    pub fn new(nonce: Option<String>, now: Option<f64>) -> Self {
        Self { nonce, now }
    }

    /// Wire shape consumed by `port`: `{"nonce": …, "now": …}` with only the
    /// set fields present; `None` when both are absent (models `undefined`).
    pub fn to_value(&self) -> Option<Value> {
        let mut m = Map::new();
        if let Some(n) = &self.nonce {
            m.insert("nonce".into(), Value::String(n.clone()));
        }
        if let Some(n) = self.now {
            m.insert("now".into(), js_number(n));
        }
        if m.is_empty() {
            None
        } else {
            Some(Value::Object(m))
        }
    }
}

// ---------------------------------------------------------------------------
// getRequestedToolNames / resolveRequestedToolName
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestedToolName {
    pub original: String,
    pub normalized: String,
}

impl RequestedToolName {
    /// Wire shape `{original, normalized}` consumed by
    /// [`resolve_requested_tool_name`].
    pub fn to_value(&self) -> Value {
        json!({ "original": self.original, "normalized": self.normalized })
    }
}

/// `getRequestedToolNames(tools)` — deduplicated `{original, normalized}`
/// pairs from `tools[].function.name` (trimmed, non-empty). Non-array input
/// yields an empty list, exactly like the JS original.
pub fn get_requested_tool_names(tools: &Value) -> Vec<RequestedToolName> {
    let out = get_requested_tool_names_value(tools.clone()).unwrap_or(Value::Null);
    out.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let o = item.as_object()?;
                    Some(RequestedToolName {
                        original: js_string(o.get("original")?),
                        normalized: js_string(o.get("normalized")?),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `resolveRequestedToolName(emitted, requestedTools)` — fuzzy-match an
/// emitted tool name against the requested list. Returns the winning
/// `original` name, or `None` when nothing scores above the JS thresholds
/// (0.72 absolute, 0.98 with a 0.08 margin over the runner-up).
///
/// `requested_tools` stays `Value`: the JS original iterates ANY iterable
/// (`for…of`) and reads `.original`/`.normalized` off each item, so strings,
/// Sets and sparse arrays all have defined (mostly `null`-result)
/// behavior. The canonical producer is [`get_requested_tool_names`]; feed
/// its output back as `Value::Array(names.iter().map(RequestedToolName::to_value))`.
/// An empty iterable returns `Some(emitted)` verbatim, matching
/// `requestedTools.length === 0 → return emitted`.
pub fn resolve_requested_tool_name(
    emitted: &str,
    requested_tools: &Value,
) -> Result<Option<String>, String> {
    let out = resolve_requested_tool_name_value(
        Value::String(emitted.to_string()),
        requested_tools.clone(),
    )?;
    Ok(if out.is_null() {
        None
    } else {
        Some(js_string(&out))
    })
}

// ---------------------------------------------------------------------------
// parseLooseJsonObject / stripRanges / toArgumentsString
// ---------------------------------------------------------------------------

/// `parseLooseJsonObject(raw)` — strips code fences, tries the raw and
/// normalized forms through `JSON.parse`, and returns the parsed value only
/// when it is a non-null object. `Ok(None)` models the JS `null` result.
pub fn parse_loose_json_object(raw: &str) -> Result<Option<Value>, String> {
    match parse_loose_json_object_value(Value::String(raw.to_string()))? {
        Value::Null => Ok(None),
        v => Ok(Some(v)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripRange {
    pub start: f64,
    pub end: f64,
}

/// `stripRanges(text, ranges)` — removes accepted `<tool>`/`<tool_call>`
/// blocks (whole-line aware), collapses 3+ newlines to 2, and trims.
/// Ranges are re-sorted descending internally, as in the JS original.
/// Non-finite `start`/`end` values are supported via the `$num` wire
/// markers (`js_number`), matching JS `NaN`/`Infinity` semantics.
pub fn strip_ranges(text: &str, ranges: &[StripRange]) -> Result<String, String> {
    let items: Vec<Value> = ranges
        .iter()
        .map(|r| json!({ "start": js_number(r.start), "end": js_number(r.end) }))
        .collect();
    let out = strip_ranges_value(Value::String(text.to_string()), Value::Array(items))?;
    Ok(js_string(&out))
}

/// `toArgumentsString(value)` — normalize a tool-call `arguments` payload
/// to a JSON string: strings that parse as objects are re-stringified
/// (canonical form), other strings pass through verbatim, non-strings are
/// `JSON.stringify`ed (`{}` on failure), `undefined` → `"{}"`.
pub fn to_arguments_string(value: &Value) -> Result<String, String> {
    Ok(js_string(&to_arguments_string_value(value.clone())?))
}

// ---------------------------------------------------------------------------
// serializeToolsToPrompt
// ---------------------------------------------------------------------------

/// `serializeToolsToPrompt(tools)` — renders the client-tool `<tool>`
/// protocol preamble plus one `- name: description\n  parameters: …` line
/// per tool. Returns `""` when `tools` is not a non-empty array or the
/// nonce is empty.
pub fn serialize_tools_to_prompt(
    tools: &Value,
    entropy: Option<&Entropy>,
) -> Result<String, String> {
    let out = serialize_tools_to_prompt_value(tools.clone(), entropy.and_then(|e| e.to_value()))?;
    Ok(js_string(&out))
}

// ---------------------------------------------------------------------------
// parseToolCallsFromText
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub kind: String,
    pub function: ToolCallFunction,
}

impl ToolCall {
    /// Rebuild the wire shape `{id, type, function: {name, arguments}}`.
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "type": self.kind,
            "function": { "name": self.function.name, "arguments": self.function.arguments },
        })
    }
}

fn decode_tool_call(v: &Value) -> Option<ToolCall> {
    let o = v.as_object()?;
    let f = o.get("function")?.as_object()?;
    Some(ToolCall {
        id: js_string(o.get("id")?),
        kind: js_string(o.get("type")?),
        function: ToolCallFunction {
            name: js_string(f.get("name")?),
            arguments: js_string(f.get("arguments")?),
        },
    })
}

fn decode_tool_calls(v: Option<&Value>) -> Option<Vec<ToolCall>> {
    match v {
        Some(Value::Array(items)) => Some(items.iter().filter_map(decode_tool_call).collect()),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedToolCalls {
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// `parseToolCallsFromText(text, idSeed = "call", requestedTools)`.
///
/// - `text`: the model reply. Non-string JS inputs are unrepresentable in
///   the typed API (documented divergence — real callers pass strings).
/// - `id_seed`: `None` models JS `undefined` → `"call"`.
/// - `requested_tools`: the request's `tools` array (arbitrary JSON).
/// - `entropy`: the nonce side channel; a present-but-wrong `_nonce` in a
///   `<tool>` block makes it count as plain text, as in JS.
pub fn parse_tool_calls_from_text(
    text: &str,
    id_seed: Option<&str>,
    requested_tools: &Value,
    entropy: Option<&Entropy>,
) -> Result<ParsedToolCalls, String> {
    let id_seed_v = id_seed.map_or_else(js_undefined, |s| Value::String(s.to_string()));
    let out = parse_tool_calls_from_text_value(
        Value::String(text.to_string()),
        id_seed_v,
        requested_tools.clone(),
        entropy.and_then(|e| e.to_value()),
    )?;
    let o = out.as_object().cloned().unwrap_or_default();
    Ok(ParsedToolCalls {
        content: js_string(o.get("content").unwrap_or(&Value::Null)),
        tool_calls: decode_tool_calls(o.get("toolCalls")),
    })
}

// ---------------------------------------------------------------------------
// prepareToolMessages
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PreparedToolMessages {
    pub has_tools: bool,
    pub requested_tools: Value,
    pub effective_messages: Value,
}

/// `prepareToolMessages(bodyObj, messages)` — when `bodyObj.tools` is a
/// non-empty array, appends the client-tool system prompt as a final
/// `system` message and folds a protocol reminder into the last `user`
/// message's content (string or text-part array).
pub fn prepare_tool_messages(
    body_obj: &Value,
    messages: &Value,
    entropy: Option<&Entropy>,
) -> Result<PreparedToolMessages, String> {
    let out = prepare_tool_messages_value(
        body_obj.clone(),
        messages.clone(),
        entropy.and_then(|e| e.to_value()),
    )?;
    let o = out.as_object().cloned().unwrap_or_default();
    Ok(PreparedToolMessages {
        has_tools: matches!(o.get("hasTools"), Some(Value::Bool(true))),
        requested_tools: o
            .get("requestedTools")
            .cloned()
            .unwrap_or_else(js_undefined),
        effective_messages: o
            .get("effectiveMessages")
            .cloned()
            .unwrap_or_else(js_undefined),
    })
}

// ---------------------------------------------------------------------------
// buildToolAwareResult
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolFinishReason {
    Stop,
    ToolCalls,
}

impl ToolFinishReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::ToolCalls => "tool_calls",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolAwareResult {
    pub content: Value,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub finish_reason: ToolFinishReason,
}

/// `buildToolAwareResult(rawContent, requestedTools, idSeed = "call")` —
/// runs [`parse_tool_calls_from_text`] with an id seed of
/// `{idSeed}-{now}` and folds the outcome into a finish-reason result.
///
/// `raw_content` stays `Value` because the JS original passes non-string
/// content through verbatim into `content`.
pub fn build_tool_aware_result(
    raw_content: &Value,
    requested_tools: &Value,
    id_seed: Option<&str>,
    entropy: Option<&Entropy>,
) -> Result<ToolAwareResult, String> {
    let id_seed_v = id_seed.map_or_else(js_undefined, |s| Value::String(s.to_string()));
    let out = build_tool_aware_result_value(
        raw_content.clone(),
        requested_tools.clone(),
        id_seed_v,
        entropy.and_then(|e| e.to_value()),
    )?;
    let o = out.as_object().cloned().unwrap_or_default();
    let finish_reason = match js_string(o.get("finishReason").unwrap_or(&Value::Null)).as_str() {
        "tool_calls" => ToolFinishReason::ToolCalls,
        _ => ToolFinishReason::Stop,
    };
    Ok(ToolAwareResult {
        content: o.get("content").cloned().unwrap_or_else(js_undefined),
        tool_calls: decode_tool_calls(o.get("toolCalls")),
        finish_reason,
    })
}
