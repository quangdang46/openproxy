//! JS values that JSON cannot express, and the JSON transport of the bindings.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const MARKER_KEYS: [&str; 10] = [
    "$undefined",
    "$utf16",
    "$num",
    "$bigint",
    "$date",
    "$bytes",
    "$buffer",
    "$map",
    "$set",
    "$object",
];

fn is_marker_object(o: &serde_json::Map<String, serde_json::Value>) -> bool {
    o.len() == 1
        && o.keys()
            .next()
            .is_some_and(|k| MARKER_KEYS.contains(&k.as_str()))
}

fn parse_json_value(text: &str) -> Result<serde_json::Value, String> {
    let mut de = serde_json::Deserializer::from_str(text);
    de.disable_recursion_limit();
    let value = <serde_json::Value as serde::Deserialize>::deserialize(&mut de)
        .map_err(|e| format!("TypeError: {e}"))?;
    de.end().map_err(|e| format!("TypeError: {e}"))?;
    Ok(value)
}

fn unwrap_object_markers(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(unwrap_object_markers).collect())
        }
        serde_json::Value::Object(mut o) => {
            if o.len() == 1
                && o.get("$object")
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(is_marker_object)
                && let Some(serde_json::Value::Object(inner)) = o.remove("$object")
            {
                return serde_json::Value::Object(
                    inner
                        .into_iter()
                        .map(|(k, v)| (k, unwrap_object_markers(v)))
                        .collect(),
                );
            }
            serde_json::Value::Object(
                o.into_iter()
                    .map(|(k, v)| (k, unwrap_object_markers(v)))
                    .collect(),
            )
        }
        other => other,
    }
}

fn is_json_marker_key_token(key_token: &str) -> bool {
    if let Some(inner) = key_token
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        && !inner.contains('\\')
    {
        return MARKER_KEYS.contains(&inner);
    }
    serde_json::from_str::<String>(key_token)
        .ok()
        .is_some_and(|k| MARKER_KEYS.contains(&k.as_str()))
}

struct JsonMarkerEscaper<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// Output offsets of the objects to wrap under `$object`, spliced in at the end.
    wraps: Vec<usize>,
}

impl<'a> JsonMarkerEscaper<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn scan_string(&mut self) -> &'a str {
        let start = self.pos;
        self.pos += 1;
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            if b == b'\\' {
                if self.pos < self.bytes.len() {
                    self.pos += 1;
                }
            } else if b == b'"' {
                break;
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("")
    }

    fn write_escaped(&mut self, out: &mut String) {
        self.skip_ws();
        match self.bytes.get(self.pos) {
            Some(b'{') => self.write_object(out),
            Some(b'[') => self.write_array(out),
            Some(b'"') => out.push_str(self.scan_string()),
            Some(_) => {
                let start = self.pos;
                while let Some(&b) = self.bytes.get(self.pos) {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                        break;
                    }
                    self.pos += 1;
                }
                if let Ok(tok) = std::str::from_utf8(&self.bytes[start..self.pos]) {
                    out.push_str(tok);
                }
            }
            None => {}
        }
    }

    fn write_array(&mut self, out: &mut String) {
        self.pos += 1;
        out.push('[');
        let mut first = true;
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b']') {
                self.pos += 1;
                break;
            }
            if !first {
                out.push(',');
            }
            first = false;
            self.write_escaped(out);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => break,
            }
        }
        out.push(']');
    }

    fn write_object(&mut self, out: &mut String) {
        self.pos += 1;
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            out.push_str("{}");
            return;
        }
        let obj_start = out.len();
        out.push('{');
        let mut entry_count = 0usize;
        let mut first_key: Option<&'a str> = None;
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                break;
            }
            if entry_count > 0 {
                out.push(',');
            }
            let key = self.scan_string();
            if entry_count == 0 {
                first_key = Some(key);
            }
            entry_count += 1;
            out.push_str(key);
            out.push(':');
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b':') {
                self.pos += 1;
            }
            self.write_escaped(out);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => break,
            }
        }
        out.push('}');
        if entry_count == 1 && first_key.is_some_and(is_json_marker_key_token) {
            self.wraps.push(obj_start);
            out.push('}');
        }
    }
}

fn escape_json_markers(text: &str) -> String {
    let mut escaper = JsonMarkerEscaper {
        bytes: text.as_bytes(),
        pos: 0,
        wraps: Vec::new(),
    };
    let mut out = String::with_capacity(text.len());
    escaper.write_escaped(&mut out);
    if escaper.wraps.is_empty() {
        return out;
    }
    escaper.wraps.sort_unstable();
    let prefix = "{\"$object\":";
    let mut wrapped = String::with_capacity(out.len() + escaper.wraps.len() * prefix.len());
    let mut done = 0;
    for at in escaper.wraps {
        wrapped.push_str(&out[done..at]);
        wrapped.push_str(prefix);
        done = at;
    }
    wrapped.push_str(&out[done..]);
    wrapped
}

pub fn from_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    if text == "{\"$undefined\":true}" {
        if let Ok(value) = serde_json::from_str::<T>(text) {
            return Ok(value);
        }
        return serde_json::from_str::<T>("null").map_err(|e| format!("TypeError: {e}"));
    }
    let mut de = serde_json::Deserializer::from_str(text);
    de.disable_recursion_limit();
    let value =
        <T as serde::Deserialize>::deserialize(&mut de).map_err(|e| format!("TypeError: {e}"))?;
    de.end().map_err(|e| format!("TypeError: {e}"))?;
    Ok(value)
}

pub fn from_plain_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    if text == "{\"$undefined\":true}" {
        return serde_json::from_str::<T>("null").map_err(|e| format!("TypeError: {e}"));
    }
    if !text.contains("\"$object\"") {
        return from_json(text);
    }
    let value = unwrap_object_markers(parse_json_value(text)?);
    serde_json::from_value(value).map_err(|e| format!("TypeError: {e}"))
}

pub fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

pub fn to_plain_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    let text = serde_json::to_string(value).map_err(|e| e.to_string())?;
    if !text.contains("\"$") && !text.contains("\\u0024") {
        return Ok(text);
    }
    Ok(escape_json_markers(&text))
}

/// JS `undefined` inside a structured value: `{ a: undefined }` is not `{ a: null }`.
pub fn undefined() -> serde_json::Value {
    serde_json::json!({ "$undefined": true })
}

/// Whether a structured value received from JS was `undefined`.
pub fn is_undefined(value: &serde_json::Value) -> bool {
    value.as_object().is_some_and(|o| {
        o.len() == 1 && o.get("$undefined") == Some(&serde_json::Value::Bool(true))
    })
}

/// A JS string from UTF-16 code units: a plain string when well-formed, else a marker that
pub fn utf16_string(units: &[u16]) -> serde_json::Value {
    match String::from_utf16(units) {
        Ok(s) => serde_json::Value::String(s),
        Err(_) => serde_json::json!({ "$utf16": units }),
    }
}

/// The UTF-16 code units of a string received from JS, plain or marked.
pub fn string_units(value: &serde_json::Value) -> Option<Vec<u16>> {
    match value {
        serde_json::Value::String(s) => Some(s.encode_utf16().collect()),
        serde_json::Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

/// A JS number inside a structured value. JSON has no NaN, Infinity or -0: those cross as
pub fn number(n: f64) -> serde_json::Value {
    if n.is_nan() {
        serde_json::json!({ "$num": "NaN" })
    } else if n.is_infinite() {
        serde_json::json!({ "$num": if n > 0.0 { "Infinity" } else { "-Infinity" } })
    } else if n == 0.0 && n.is_sign_negative() {
        serde_json::json!({ "$num": "-0" })
    } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        serde_json::Value::from(n as i64)
    } else {
        serde_json::Value::from(n)
    }
}

/// JS `Array.prototype.sort(compare)`, as V8 runs it.
///
/// With a consistent comparator any stable sort agrees with JS. With one that returns NaN or
/// contradicts itself, the order depends on the algorithm: under 64 elements this reproduces
/// V8's TimSort exactly (one run, then binary insertion); longer arrays use Rust's stable sort.
pub fn sort<T>(items: &mut [T], mut compare: impl FnMut(&T, &T) -> f64) {
    let n = items.len();
    if n < 2 {
        return;
    }
    if n >= 64 {
        items.sort_by(|a, b| {
            compare(a, b)
                .partial_cmp(&0.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        return;
    }
    // CountAndMakeRun: the leading ascending run, or strictly descending run (reversed).
    let mut run = 2;
    let descending = compare(&items[1], &items[0]) < 0.0;
    while run < n {
        let order = compare(&items[run], &items[run - 1]);
        if (descending && order >= 0.0) || (!descending && order < 0.0) {
            break;
        }
        run += 1;
    }
    if descending {
        items[..run].reverse();
    }
    // BinaryInsertionSort of the rest.
    for start in run..n {
        let (mut left, mut right) = (0, start);
        while left < right {
            let mid = left + ((right - left) >> 1);
            if compare(&items[start], &items[mid]) < 0.0 {
                right = mid;
            } else {
                left = mid + 1;
            }
        }
        items[left..=start].rotate_right(1);
    }
}

/// A number received from JS inside a structured value, plain or marked.
pub fn as_number(value: &serde_json::Value) -> Option<f64> {
    match value {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::Object(o) if o.len() == 1 => match o.get("$num")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}
/// JS `Number.prototype.toString()` (what `${n}` and `String(n)` print): `1e+21`, `5e-324`,
/// `0` for `-0`, `NaN`, `Infinity`, and the shortest digits that read back as the same number
/// (the closest of them on a tie, as V8 picks). The digits come from serde_json's printer, several
/// times faster than `format!`.
#[allow(dead_code)]
pub fn number_to_string(x: f64) -> String {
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

/// JS `Math.round`: the nearest integer, halves toward positive infinity (`-2.5` gives `-2`,
/// where Rust's `round` gives `-3`), and `-0` for negatives that round to zero.
#[allow(dead_code)]
pub fn math_round(x: f64) -> f64 {
    if !x.is_finite() || x == x.trunc() {
        return x;
    }
    let floor = x.floor();
    let r = if x - floor >= 0.5 { floor + 1.0 } else { floor };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}

static REFUSAL_OR_GUARDRAIL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?:content[^\n\r\u{2028}\u{2029}]*filter|guardrail|safety|policy|blocked)")
        .expect("valid regex")
});

// ---- Executor-variant helpers (merged from executors-kiro js.rs;
// used by executors-* crates' ports). ----

/// Marker unwrap: `{"$bytes": [u8…]}` / `{"$buffer": …}` → bytes.
pub fn as_bytes(v: &Value) -> Option<Vec<u8>> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let arr = o.get("$bytes").or_else(|| o.get("$buffer"))?.as_array()?;
    arr.iter()
        .map(|b| b.as_u64().and_then(|n| u8::try_from(n).ok()))
        .collect()
}

/// JS `String.prototype.replace(/([a-z])([A-Z])/g, "$1_$2")` then `.toLowerCase()`.
pub fn camel_to_snake_lower(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() && i > 0 && chars[i - 1].is_ascii_lowercase() {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// V8 `TypeError: Cannot create property 'content' on <type> '<value>'`.
pub fn cannot_create_content(v: &Value) -> String {
    let (kind, shown) = match v {
        Value::String(s) => ("string", s.clone()),
        Value::Number(n) => ("number", number_to_string(n.as_f64().unwrap_or(f64::NAN))),
        Value::Bool(b) => ("boolean", b.to_string()),
        Value::Object(o) if o.len() == 1 => {
            if let Some(units) = string_units(v) {
                ("string", String::from_utf16_lossy(&units))
            } else if let Some(num) = o.get("$num").and_then(|x| x.as_str()) {
                ("number", num.to_string())
            } else if let Some(big) = o.get("$bigint").and_then(|x| x.as_str()) {
                ("bigint", big.to_string())
            } else {
                ("object", js_to_string(v))
            }
        }
        _ => ("object", js_to_string(v)),
    };
    format!("Cannot create property 'content' on {kind} '{shown}'")
}

/// `stopDisposition` returning the disposition string (shared by mergeStopReason).
pub fn disposition_of(stop_reason: &Value, has_tool_calls: &Value) -> &'static str {
    if list_includes(
        &["malformed_model_output", "invalid_model_output"],
        stop_reason,
    ) {
        return "retryable_protocol_failure";
    }
    if list_includes(
        &["cancelled", "pause_turn", "model_context_window_exceeded"],
        stop_reason,
    ) {
        return "terminal_incomplete";
    }
    if eq_str(stop_reason, "refusal") || REFUSAL_OR_GUARDRAIL.is_match(&js_to_string(stop_reason)) {
        return "terminal_refusal";
    }
    if eq_str(stop_reason, "max_tokens") {
        return if js_truthy(has_tool_calls) {
            "terminal_incomplete"
        } else {
            "length"
        };
    }
    if js_truthy(stop_reason) && !list_includes(&["end_turn", "tool_use"], stop_reason) {
        return "unknown_failure";
    }
    if js_truthy(has_tool_calls) || eq_str(stop_reason, "tool_use") {
        return "tool_use";
    }
    if !js_truthy(stop_reason) || eq_str(stop_reason, "end_turn") {
        return "complete";
    }
    "unknown_failure"
}

/// Strict `v === s` for JS strings (plain or `$utf16`).
pub fn eq_str(v: &Value, s: &str) -> bool {
    js_is_string(v) && string_text(v).as_deref() == Some(s)
}

/// Whether an object key is a canonical JS array index (`"0"`, `"42"`, …).
pub fn is_array_index_key(key: &str) -> Option<u64> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n < 4_294_967_295 { Some(n) } else { None }
}

/// True for `$utf16`/`$num`/`$bigint` markers — JS primitives, not objects.
pub fn is_primitive_marker(v: &Value) -> bool {
    match v {
        Value::Object(o) if o.len() == 1 => {
            o.contains_key("$utf16") || o.contains_key("$num") || o.contains_key("$bigint")
        }
        _ => false,
    }
}

/// Marker tags a single-key object may carry for JS-value coercion.
/// `$object` is a transport wrapper handled by `unwrap_object_markers`,
/// not a coercion marker, so it is deliberately absent here. This is
/// the tag set the per-crate `KNOWN_MARKERS` copies in
/// `openproxy-gateway` (`chat_core.rs`) and `openproxy-translate`
/// (`claude_to_openai_request.rs`) used before they were deduped here.
pub const MARKER_TAGS: [&str; 9] = [
    "$undefined",
    "$utf16",
    "$num",
    "$bigint",
    "$date",
    "$bytes",
    "$buffer",
    "$map",
    "$set",
];

/// Single-key marker object → `(tag, payload)`; `None` for anything
/// else (plain objects, including `$object` wrappers, are not markers).
pub fn marker_tag(v: &Value) -> Option<(&str, &Value)> {
    if let Value::Object(m) = v
        && m.len() == 1
    {
        let (k, val) = m.iter().next().unwrap();
        if MARKER_TAGS.contains(&k.as_str()) {
            return Some((k.as_str(), val));
        }
    }
    None
}

pub fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

/// JS `typeof v === "string"` — plain strings and `$utf16` markers both count.
pub fn js_is_string(v: &Value) -> bool {
    matches!(v, Value::String(_)) || string_units(v).is_some()
}

pub fn js_iterate(v: &Value) -> Result<Vec<Value>, String> {
    js_iterate_named(v, "messages")
}

/// JS `for (const x of v)` materialized — strings iterate code points.
pub fn js_iterate_named(v: &Value, name: &str) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(items) => Ok(items.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) if o.len() == 1 => {
            if let Some(units) = string_units(v) {
                let s = String::from_utf16_lossy(&units);
                return Ok(s.chars().map(|c| Value::String(c.to_string())).collect());
            }
            if let Some(entries) = o.get("$map").and_then(|x| x.as_array()) {
                return Ok(entries
                    .iter()
                    .map(|e| match e {
                        Value::Array(pair) => Value::Array(pair.clone()),
                        other => Value::Array(vec![other.clone(), Value::Null]),
                    })
                    .collect());
            }
            if let Some(items) = o.get("$set").and_then(|x| x.as_array()) {
                return Ok(items.clone());
            }
            Err(format!("{name} is not iterable"))
        }
        _ => Err(format!("{name} is not iterable")),
    }
}

/// JSON text of one value. `Ok(None)` = JS `undefined` (key dropped / array → null).
pub fn js_stringify(v: &Value) -> Result<Option<String>, String> {
    match v {
        Value::Null => Ok(Some("null".into())),
        Value::Bool(b) => Ok(Some(b.to_string())),
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    Ok(Some("null".into()))
                } else {
                    Ok(Some(number_to_string(f)))
                }
            } else {
                Ok(Some(n.to_string()))
            }
        }
        Value::String(s) => Ok(Some(quote_utf16(&crate::utf16::units(s)))),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(js_stringify(item)?.unwrap_or_else(|| "null".into()));
            }
            Ok(Some(format!("[{}]", parts.join(","))))
        }
        Value::Object(o) => {
            // Transport markers stand in for real JS values after revive.
            if o.len() == 1 {
                if let Some(units) = string_units(v) {
                    return Ok(Some(quote_utf16(&units)));
                }
                if is_undef(v) {
                    return Ok(None);
                }
                if let Some(num) = o.get("$num").and_then(|x| x.as_str()) {
                    return Ok(Some(match num {
                        "NaN" | "Infinity" | "-Infinity" => "null".into(),
                        "-0" => "0".into(),
                        _ => num
                            .parse::<f64>()
                            .map(number_to_string)
                            .unwrap_or_else(|_| "null".into()),
                    }));
                }
                if let Some(big) = o.get("$bigint").and_then(|x| x.as_str()) {
                    let _ = big;
                    return Err("Do not know how to serialize a BigInt".into());
                }
                if let Some(date) = o.get("$date") {
                    return Ok(Some(match date {
                        Value::String(s) if s == "Invalid" => "null".into(),
                        Value::String(s) => quote_utf16(&crate::utf16::units(s)),
                        _ => "null".into(),
                    }));
                }
                if o.contains_key("$map") || o.contains_key("$set") {
                    return Ok(Some("{}".into()));
                }
                if let Some(bytes) = o.get("$bytes").and_then(|x| x.as_array()) {
                    // Uint8Array → {"0":b0,"1":b1,...}
                    let mut m = Map::new();
                    for (i, b) in bytes.iter().enumerate() {
                        m.insert(i.to_string(), b.clone());
                    }
                    return js_stringify(&Value::Object(m));
                }
                if let Some(buf) = o.get("$buffer").and_then(|x| x.as_array()) {
                    // Buffer → {"type":"Buffer","data":[...]}
                    let mut m = Map::new();
                    m.insert("type".into(), json!("Buffer"));
                    m.insert("data".into(), Value::Array(buf.clone()));
                    return js_stringify(&Value::Object(m));
                }
            }
            // Plain object: canonical array-index keys first (numeric order),
            // then insertion order; undefined-valued props are dropped.
            let mut indexed: Vec<(u64, &String, &Value)> = Vec::new();
            let mut rest: Vec<(&String, &Value)> = Vec::new();
            for (k, val) in o {
                match is_array_index_key(k) {
                    Some(n) => indexed.push((n, k, val)),
                    None => rest.push((k, val)),
                }
            }
            indexed.sort_by_key(|(n, _, _)| *n);
            let mut parts = Vec::new();
            for (_, k, val) in indexed
                .into_iter()
                .chain(rest.into_iter().map(|(k, v)| (u64::MAX, k, v)))
            {
                if let Some(s) = js_stringify(val)? {
                    parts.push(format!("{}:{}", quote_utf16(&crate::utf16::units(k)), s));
                }
            }
            Ok(Some(format!("{{{}}}", parts.join(","))))
        }
    }
}

/// JS `ToString(v)` for the `String(x)` / template / join coercions used here.
pub fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(_) => string_text(v).unwrap_or_default(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$num") {
                    let n = o
                        .get("$num")
                        .and_then(|x| x.as_str())
                        .map(|s| match s {
                            "NaN" => f64::NAN,
                            "Infinity" => f64::INFINITY,
                            "-Infinity" => f64::NEG_INFINITY,
                            "-0" => -0.0,
                            _ => s.parse::<f64>().unwrap_or(f64::NAN),
                        })
                        .unwrap_or(f64::NAN);
                    return number_to_string(n);
                }
                if let Some(units) = string_units(v) {
                    return String::from_utf16_lossy(&units);
                }
                for (k, tag) in [
                    ("$map", "[object Map]"),
                    ("$set", "[object Set]"),
                    ("$date", "[object Date]"),
                    ("$bytes", "[object Uint8Array]"),
                    ("$buffer", "[object Uint8Array]"),
                ] {
                    if o.contains_key(k) {
                        return tag.to_string();
                    }
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `String(v)` where a missing/`undefined` property yields `"undefined"`.
pub fn js_to_string_opt(v: Option<&Value>) -> String {
    match v {
        Some(x) if !is_undef(x) => js_to_string(x),
        _ => "undefined".to_string(),
    }
}

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator + U+FEFF.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$num") {
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .map(|s| match s {
                        "NaN" => f64::NAN,
                        "Infinity" => f64::INFINITY,
                        "-Infinity" => f64::NEG_INFINITY,
                        "-0" => -0.0,
                        _ => s.parse::<f64>().unwrap_or(f64::NAN),
                    })
                    .unwrap_or(f64::NAN);
                n != 0.0 && !n.is_nan()
            } else {
                true
            }
        }
    }
}

/// `[…].includes(v)` for string lists — SameValueZero on strings.
pub fn list_includes(list: &[&str], v: &Value) -> bool {
    js_is_string(v) && list.iter().any(|s| string_text(v).as_deref() == Some(*s))
}

/// `v ?? fallback` — null or undefined (incl. `$undefined`) yields fallback.
pub fn nullish<'a>(v: Option<&'a Value>, fallback: &'a Value) -> &'a Value {
    match v {
        Some(x) if !matches!(x, Value::Null) && !is_undef(x) => x,
        _ => fallback,
    }
}

/// `obj[key]` on a plain JSON object; `undefined` for non-objects/missing.
pub fn prop<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(o) if !is_undef(obj) => o.get(key),
        _ => None,
    }
}

/// `obj[key]` mutable access on a plain JSON object.
pub fn prop_mut<'a>(obj: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    if is_undefined(obj) {
        return None;
    }
    match obj {
        Value::Object(o) => o.get_mut(key),
        _ => None,
    }
}

/// JS `JSON.stringify` of a string's UTF-16 units, quotes included.
pub fn quote_utf16(units: &[u16]) -> String {
    let mut out = String::with_capacity(units.len() + 2);
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0a => out.push_str("\\n"),
            0x0c => out.push_str("\\f"),
            0x0d => out.push_str("\\r"),
            0x00..=0x1f => out.push_str(&format!("\\u{:04x}", u)),
            0xd800..=0xdbff if i + 1 < units.len() && (0xdc00..=0xdfff).contains(&units[i + 1]) => {
                let c = 0x10000 + (((u as u32 - 0xd800) << 10) | (units[i + 1] as u32 - 0xdc00));
                // INFALLIBLE: c is in U+10000..=U+10FFFF, always a valid char.
                out.push(char::from_u32(c).unwrap());
                i += 1;
            }
            0xd800..=0xdfff => out.push_str(&format!("\\u{:04x}", u)),
            _ => {
                // BMP unit → char (never a surrogate here).
                out.push(char::from_u32(u as u32).unwrap_or('\u{fffd}'));
            }
        }
        i += 1;
    }
    out.push('"');
    out
}

/// SameValueZero-ish equality for Map keys (objects compare by JSON shape —
/// JS would compare by identity; recorded inputs never key on objects).
pub fn same_key(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            x.as_f64() == y.as_f64()
                || (x.as_f64().is_some_and(|f| f.is_nan())
                    && y.as_f64().is_some_and(|f| f.is_nan()))
        }
        (Value::String(_), Value::String(_)) => {
            js_is_string(a) && js_is_string(b) && string_text(a) == string_text(b)
        }
        (Value::Object(_), Value::Object(_)) => {
            js_is_string(a) && js_is_string(b) && string_text(a) == string_text(b)
        }
        _ => false,
    }
}

/// Strict `v === "literal"` for JS string comparison (plain or `$utf16`).
pub fn strict_eq_str(v: Option<&Value>, s: &str) -> bool {
    match v {
        Some(v) if js_is_string(v) => string_text(v).as_deref() == Some(s),
        _ => false,
    }
}

/// `String(v || "")`.
pub fn string_or_empty(v: &Value) -> String {
    if js_truthy(v) {
        js_to_string(v)
    } else {
        String::new()
    }
}

/// String content of a JS string value (plain or `$utf16` marker), lossy.
pub fn string_text(v: &Value) -> Option<String> {
    if let Some(units) = string_units(v) {
        return Some(String::from_utf16_lossy(&units));
    }
    if let Value::String(s) = v {
        return Some(s.clone());
    }
    None
}

/// `chunk.byteLength` as a JS number added to `offset` — NaN when the property
/// is absent. Real typed arrays (`$bytes`/`$buffer`) report their length;
/// plain objects/arrays do a property lookup; everything else → undefined → NaN.
pub fn ta_byte_length(v: &Value) -> f64 {
    if let Some(b) = as_bytes(v) {
        return b.len() as f64;
    }
    if let Value::Object(o) = v {
        // Single-key `$` markers are primitives/typed collections → no
        // `byteLength` own property lookup beyond what we model.
        if !(o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$'))) {
            return match prop(v, "byteLength") {
                Some(x) => to_number(x),
                None => f64::NAN,
            };
        }
    }
    f64::NAN
}

/// `new Uint8Array(v)` element bytes for the argument shapes used here.
/// Arrays/iterables → per-element ToUint8; array-like objects → indexed;
/// primitives → ToIndex length of zeros.
pub fn ta_from_value(v: &Value) -> Result<Vec<u8>, String> {
    match v {
        Value::Array(items) => Ok(items.iter().map(to_uint8).collect()),
        Value::Object(o) => {
            if let Some(bytes) = as_bytes(v) {
                return Ok(bytes);
            }
            if let Some(units) = string_units(v) {
                // $utf16 marker is a string primitive → ToIndex(text)
                let n = js_string_to_number(&String::from_utf16_lossy(&units));
                let len = if n.is_nan() {
                    0
                } else {
                    n.trunc().clamp(0.0, 9_007_199_254_740_991.0) as usize
                };
                return Ok(vec![0u8; len]);
            }
            if o.contains_key("$map") {
                // Map iterates [k,v] entries → each ToUint8'd (NaN → 0)
                if let Some(entries) = o.get("$map").and_then(|x| x.as_array()) {
                    return Ok(entries.iter().map(|_| 0u8).collect());
                }
            }
            if let Some(items) = o.get("$set").and_then(|x| x.as_array()) {
                return Ok(items.iter().map(to_uint8).collect());
            }
            // Plain object → array-like: length = ToLength(obj.length)
            let len = to_length(prop(v, "length"));
            let mut out = Vec::with_capacity(len.min(1 << 20));
            for i in 0..len {
                let idx = i.to_string();
                out.push(to_uint8(prop(v, &idx).unwrap_or(&Value::Null)));
            }
            Ok(out)
        }
        // Primitives (string, number, bool, null, undefined) → ToIndex length.
        _ => {
            let idx = to_index(v)?;
            Ok(vec![0u8; idx])
        }
    }
}

/// `output.set(source, offset)` — bounds check then copy.
pub fn ta_set(output: &mut [u8], source: &Value, offset: f64) -> Result<(), String> {
    let off = to_index(&number(offset))?;
    let bytes = ta_set_source(source)?;
    if off + bytes.len() > output.len() {
        return Err("offset is out of bounds".into());
    }
    output[off..off + bytes.len()].copy_from_slice(&bytes);
    Ok(())
}

/// JS `ToIndex(v)`: integer in 0..=2^53-1, NaN → 0.
pub fn to_index(v: &Value) -> Result<usize, String> {
    let n = to_number(v);
    if n.is_nan() {
        return Ok(0);
    }
    let i = n.trunc();
    if i < 0.0 || i > 9_007_199_254_740_991.0 {
        return Err("Invalid typed array length".into());
    }
    Ok(i as usize)
}

/// JS `ToLength(v)`: clamp ToInteger to 0..=2^53-1 (undefined/NaN → 0).
pub fn to_length(v: Option<&Value>) -> usize {
    match v {
        None => 0,
        Some(x) => {
            let n = to_number(x);
            if n.is_nan() {
                0
            } else {
                n.trunc().clamp(0.0, 9_007_199_254_740_991.0) as usize
            }
        }
    }
}

/// JS `ToNumber(v)` for the coercions used here.
pub fn to_number(v: &Value) -> f64 {
    if is_undef(v) {
        return f64::NAN;
    }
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
        Value::String(s) => js_string_to_number(s),
        Value::Array(items) => {
            // ToNumber(array) = ToNumber(ToString(array)) = join(",")
            let joined = items
                .iter()
                .map(|x| {
                    if is_undef(x) || matches!(x, Value::Null) {
                        String::new()
                    } else {
                        js_to_string(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            js_string_to_number(&joined)
        }
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(num) = o.get("$num").and_then(|x| x.as_str()) {
                    return match num {
                        "NaN" => f64::NAN,
                        "Infinity" => f64::INFINITY,
                        "-Infinity" => f64::NEG_INFINITY,
                        "-0" => -0.0,
                        _ => num.parse::<f64>().unwrap_or(f64::NAN),
                    };
                }
                if let Some(units) = string_units(v) {
                    return js_string_to_number(&String::from_utf16_lossy(&units));
                }
                if let Some(big) = marker_str(v, "$bigint") {
                    return big.parse::<f64>().unwrap_or(f64::NAN);
                }
            }
            f64::NAN
        }
    }
}

/// JS `ToUint8(v)`: ToNumber → truncate → modulo 256 (NaN → 0).
pub fn to_uint8(v: &Value) -> u8 {
    let n = to_number(v);
    if n.is_nan() {
        return 0;
    }
    let i = n.trunc();
    let m = i.rem_euclid(256.0);
    // INFALLIBLE: m is in 0.0..=255.0 after rem_euclid.
    m as u8
}

/// JS `.replace(/[\s-]+/g, "_")` — runs of JS-whitespace or `-` collapse to `_`.
pub fn whitespace_hyphen_to_underscore(s: &str) -> String {
    let is_sep = |c: char| c.is_whitespace() || c == '\u{feff}' || c == '-';
    let mut out = String::with_capacity(s.len());
    let mut in_sep = false;
    for c in s.chars() {
        if is_sep(c) {
            if !in_sep {
                out.push('_');
                in_sep = true;
            }
        } else {
            out.push(c);
            in_sep = false;
        }
    }
    out
}

/// JS string → number (`Number(str)` / ToNumber on a string primitive).
fn js_string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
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
    let (sign, rest) = match lower.strip_prefix('-') {
        Some(r) => (-1.0f64, r),
        None => (1.0f64, lower.strip_prefix('+').unwrap_or(&lower)),
    };
    let _ = sign;
    // hex / binary / octal literals
    if let Some(hex) = rest.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(bin) = rest.strip_prefix("0b") {
        return u64::from_str_radix(bin, 2)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(oct) = rest.strip_prefix("0o") {
        return u64::from_str_radix(oct, 8)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

fn marker_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    let o = v.as_object()?;
    if o.len() == 1 {
        o.get(key)?.as_str()
    } else {
        None
    }
}

/// Element count + bytes of a `TypedArray.prototype.set` source.
/// Returns Err for null/undefined source (RequireObjectCoercible).
fn ta_set_source(v: &Value) -> Result<Vec<u8>, String> {
    if is_undef(v) {
        return Err("Cannot convert undefined or null to object".into());
    }
    if let Value::Null = v {
        return Err("Cannot convert undefined or null to object".into());
    }
    if let Some(bytes) = as_bytes(v) {
        return Ok(bytes);
    }
    if let Some(units) = string_units(v) {
        // String source: indexed by UTF-16 code unit.
        return Ok(units
            .iter()
            .map(|&u| {
                // ToNumber of the single-unit string; digits parse, else NaN→0.
                if (u as u8).is_ascii_digit() {
                    (u - u16::from(b'0')) as u8
                } else {
                    to_uint8(&Value::String(
                        char::from_u32(u as u32).unwrap_or('\u{fffd}').to_string(),
                    ))
                }
            })
            .collect());
    }
    match v {
        Value::String(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            Ok(units
                .iter()
                .map(|&u| {
                    if (u as u8).is_ascii_digit() {
                        (u - u16::from(b'0')) as u8
                    } else {
                        to_uint8(&Value::String(
                            char::from_u32(u as u32).unwrap_or('\u{fffd}').to_string(),
                        ))
                    }
                })
                .collect())
        }
        Value::Array(items) => Ok(items.iter().map(to_uint8).collect()),
        Value::Object(o) => {
            if o.contains_key("$map") || o.contains_key("$set") {
                // No .length property → LengthOfArrayLike → 0 copies.
                return Ok(Vec::new());
            }
            let len = to_length(prop(v, "length"));
            let mut out = Vec::with_capacity(len.min(1 << 20));
            for i in 0..len {
                let idx = i.to_string();
                out.push(to_uint8(prop(v, &idx).unwrap_or(&Value::Null)));
            }
            Ok(out)
        }
        // Numbers, bools: boxed primitive → .length undefined → 0 copies.
        _ => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod js_number_tests {
    use super::*;

    #[test]
    fn prints_numbers_as_js_does() {
        for (x, js) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-7.5, "-7.5"),
            (0.1, "0.1"),
            (0.30000000000000004, "0.30000000000000004"),
            (1e21, "1e+21"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e-7, "1e-7"),
            (0.000001, "0.000001"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (2.5e-7, "2.5e-7"),
            (9007199254740993.0, "9007199254740992"),
            (-123456789.0, "-123456789"),
            (1e300, "1e+300"),
            (153596401214599.62, "153596401214599.62"),
            (-25.728225708007812, "-25.728225708007812"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(number_to_string(x), js, "{x:?}");
        }
    }

    #[test]
    fn rounds_as_math_round() {
        for (x, js) in [
            (2.5, 3.0),
            (-2.5, -2.0),
            (-2.6, -3.0),
            (0.49999999999999994, 0.0),
            (1.5, 2.0),
            (-0.4, -0.0),
            (4503599627370495.5, 4503599627370496.0),
            (-7.0, -7.0),
        ] {
            let r = math_round(x);
            assert_eq!(r.to_bits(), f64::to_bits(js), "{x}: {r}");
        }
    }
}
