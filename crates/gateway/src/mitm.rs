//! MITM helpers — `rewriteAntigravityUserAgent`,
//! `applyAntigravityIdeVersionOverride`, `getToolForHost`,
//! `isChatRequest`, `extractModel`, `quotePs`.
//!
//! Real-Rust port of the pure/sync exports of `src/mitm/`
//! (`antigravityIdeVersion.js`, `config.js`, `winElevated.js`),
//! `paths.js`/`config.js` constants are env/fs-derived at module
//! load; `MODEL_PATTERNS`/`MODEL_NO_MAP` are RegExp objects;
//! `logger.js`, `dbReader.js`, `manager.js` and the rest of
//! `winElevated.js` are fs/process-bound; `server.js` routing is
//! ported at the bottom of this file (round 3, no Node).
//!
//! API boundary: arguments are `serde_json::Value` — the parsed JS
//! arguments — because JS coerces them (`ToPropertyKey`, `ToString`,
//! `?.`, `||`). Return values are `Value` for the same reason.
//!
//! API.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Error strings are `err.message`-only** (no `TypeError:`
//!   prefix), matching the recorded oracle.
//! - **`&Value`/`Value` args keep wire markers** (`$utf16`, `$num`,
//!   `$undefined`, `$bigint`, `$date`, `$bytes`, `$buffer`) so the
//!   recorded corpus replays verbatim; real callers pass plain JSON.
//! - **`bodyBuffer` crosses as `$buffer`/`$bytes`** markers exactly
//!
//! ## Transition artifacts
//!
//! during the JS→Rust transition. Slated for deletion — see
//! `Cargo.toml`.

use serde::Deserialize;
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

/// JSON.parse with JS semantics: every number becomes an IEEE-754
/// double; recursion limit disabled like `src/js.rs::from_json`.
fn from_json_value(text: &str) -> Result<Value, String> {
    let mut de = serde_json::Deserializer::from_str(text);
    de.disable_recursion_limit();
    let value = Value::deserialize(&mut de).map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(value)
}

// ── JS semantics helpers ─────────────────────────────────────────────

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

/// `typeof v` for the wire domain. `$utf16` is a string, `$num` a number,
/// `$bigint` a bigint; every other marker object is an object.
fn js_typeof(v: &Value) -> &'static str {
    if is_undef(v) {
        return "undefined";
    }
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$utf16") {
                    return "string";
                }
                if o.contains_key("$num") {
                    return "number";
                }
                if o.contains_key("$bigint") {
                    return "bigint";
                }
            }
            "object"
        }
    }
}

/// UTF-16 code units of a JS string value (plain or `$utf16` marker).
fn str_units(v: &Value) -> Option<Vec<u16>> {
    string_units(v)
}

/// JS truthiness (`!v`, `v || …`, `v ? … : …`).
fn js_truthy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "object" => {
            // null is falsy; arrays and plain objects are always truthy
            // (an empty array is truthy in JS).
            v != &Value::Null
        }
        "boolean" => v.as_bool().unwrap_or(false),
        "number" => {
            let n = as_number(v).unwrap_or(f64::NAN);
            n != 0.0 && !n.is_nan()
        }
        "string" => str_units(v).map(|u| !u.is_empty()).unwrap_or(false),
        "bigint" => {
            // $bigint carries its decimal digits; only 0n is falsy
            v.as_object()
                .and_then(|o| o.get("$bigint"))
                .and_then(|x| x.as_str())
                .map(|s| s != "0")
                .unwrap_or(true)
        }
        _ => true,
    }
}

/// `String(v)` as UTF-16 code units (template literals, `String(x)`).
fn js_to_string_units(v: &Value) -> Vec<u16> {
    match js_typeof(v) {
        "undefined" => "undefined".encode_utf16().collect(),
        "object" => {
            if v == &Value::Null {
                return "null".encode_utf16().collect();
            }
            if let Value::Array(items) = v {
                // Array.prototype.toString → join(","); null/undefined → ""
                let mut out: Vec<u16> = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    if is_undef(item) || item == &Value::Null {
                        continue;
                    }
                    out.extend(js_to_string_units(item));
                }
                return out;
            }
            if let Value::Object(o) = v
                && o.len() == 1
            {
                if let Some(b) = o.get("$num").and_then(|x| x.as_str()) {
                    return js_num_str_to_units(b);
                }
                if let Some(b) = o.get("$bigint").and_then(|x| x.as_str()) {
                    return b.encode_utf16().collect();
                }
                if let Some(bytes) = o.get("$bytes").and_then(|x| x.as_array()) {
                    // Uint8Array.prototype.toString → Array join(",")
                    let mut out: Vec<u16> = Vec::new();
                    for (i, b) in bytes.iter().enumerate() {
                        if i > 0 {
                            out.push(b',' as u16);
                        }
                        if let Some(n) = b.as_u64() {
                            out.extend(n.to_string().encode_utf16());
                        }
                    }
                    return out;
                }
                if let Some(bytes) = o.get("$buffer").and_then(|x| x.as_array()) {
                    // Buffer.prototype.toString() → utf8, U+FFFD on bad bytes
                    let raw: Vec<u8> = bytes
                        .iter()
                        .filter_map(|x| x.as_u64().map(|n| n as u8))
                        .collect();
                    return String::from_utf8_lossy(&raw).encode_utf16().collect();
                }
                if o.contains_key("$date") {
                    // Date.prototype.toString is locale/TZ-bound; unreachable
                    // for JSON-parse-produced values. Best effort only.
                    return "[object Date]".encode_utf16().collect();
                }
            }
            "[object Object]".encode_utf16().collect()
        }
        "boolean" => {
            if v.as_bool().unwrap_or(false) {
                "true".encode_utf16().collect()
            } else {
                "false".encode_utf16().collect()
            }
        }
        "number" => {
            let n = as_number(v).unwrap_or(f64::NAN);
            number_to_string(n).encode_utf16().collect()
        }
        "bigint" => {
            if let Some(s) = v
                .as_object()
                .and_then(|o| o.get("$bigint"))
                .and_then(|x| x.as_str())
            {
                s.encode_utf16().collect()
            } else {
                "0".encode_utf16().collect()
            }
        }
        _ => str_units(v).unwrap_or_default(), // "string"
    }
}

fn js_num_str_to_units(s: &str) -> Vec<u16> {
    let n = match s {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        "-0" => -0.0,
        _ => s.parse::<f64>().unwrap_or(f64::NAN),
    };
    number_to_string(n).encode_utf16().collect()
}

/// `Number(string)` — ECMAScript string→number (trim, Infinity, radix
/// literals, decimal/exponent). NaN on failure.
fn js_number_from_string(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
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
    if lower == "nan" {
        return f64::NAN;
    }
    let (neg, body) = if let Some(rest) = t.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = t.strip_prefix('+') {
        (false, rest)
    } else {
        (false, t)
    };
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok().map(|v| v as f64)
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(bin, 2).ok().map(|v| v as f64)
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        u64::from_str_radix(oct, 8).ok().map(|v| v as f64)
    } else {
        body.parse::<f64>().ok()
    };
    match parsed {
        Some(v) => {
            if neg {
                -v
            } else {
                v
            }
        }
        None => f64::NAN,
    }
}

/// Abstract `ToNumber` for the relational comparisons in `isBinaryData`.
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "number" => as_number(v).unwrap_or(f64::NAN),
        "string" => {
            let units = str_units(v).unwrap_or_default();
            let s = String::from_utf16_lossy(&units);
            js_number_from_string(&s)
        }
        "boolean" => {
            if v.as_bool().unwrap_or(false) {
                1.0
            } else {
                0.0
            }
        }
        "undefined" => f64::NAN,
        "object" => {
            if v == &Value::Null {
                0.0
            } else if let Value::Array(a) = v {
                if a.is_empty() {
                    0.0
                } else if a.len() == 1 {
                    js_to_number(&a[0])
                } else {
                    f64::NAN
                }
            } else {
                f64::NAN // plain objects/typed arrays: valueOf → NaN here
            }
        }
        _ => f64::NAN,
    }
}

/// `a < b` / `a > b` numeric comparison for `isBinaryData`'s byte checks.
/// JS relational: ToPrimitive both sides; string-vs-number → ToNumber.
fn js_num_lt(a: &Value, b: f64) -> bool {
    js_to_number(a) < b
}
fn js_num_gt(a: &Value, b: f64) -> bool {
    js_to_number(a) > b
}

/// Strict `!==` against a number literal (JS strict equality: no coercion).
fn strict_ne_number(v: &Value, n: f64) -> bool {
    match v {
        Value::Number(x) => x.as_f64() != Some(n),
        _ => true, // strings/bools/objects/markers are never === a number
    }
}

/// Property read with JS `?.` semantics: null/undefined → None, primitives
/// box to no own prop → None, objects/arrays → own prop.
fn opt_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Null => None,
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$utf16") {
                return None; // a string has no such named prop
            }
            o.get(key)
        }
        _ => None,
    }
}

/// Property read that throws on null/undefined (`a.b` without `?.`).
fn req_prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if is_undef(v) {
        return Err(format!(
            "Cannot read properties of undefined (reading '{key}')"
        ));
    }
    if v == &Value::Null {
        return Err(format!("Cannot read properties of null (reading '{key}')"));
    }
    Ok(opt_prop(v, key))
}

/// `String.prototype.includes` on UTF-16 units.
fn units_include(haystack: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn units_to_value(units: Vec<u16>) -> Value {
    utf16_string(&units)
}

// ── antigravityIdeVersion.js ─────────────────────────────────────────

const ANTIGRAVITY_IDE_VERSION: &str = "2.24.0";

/// JS `\s` whitespace set (WhiteSpace + LineTerminator, incl. FEFF).
fn is_js_space_unit(u: u16) -> bool {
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

fn units_starts_with(units: &[u16], prefix: &str) -> bool {
    let p: Vec<u16> = prefix.encode_utf16().collect();
    units.len() >= p.len() && units[..p.len()] == p[..]
}

/// Port of `rewriteAntigravityUserAgent`
/// (`src/mitm/antigravityIdeVersion.js:17`).
pub fn rewrite_antigravity_user_agent(
    user_agent: serde_json::Value,
    version: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // if (typeof userAgent !== "string" || !userAgent.includes("antigravity/"))
    //   return userAgent;
    let ua_units = match str_units(&user_agent) {
        Some(u) => u,
        None => return Ok(user_agent),
    };
    let needle: Vec<u16> = "antigravity/".encode_utf16().collect();
    if !units_include(&ua_units, &needle) {
        return Ok(user_agent);
    }
    // userAgent.replace(/antigravity\/[^\s]+/, `antigravity/${version}`)
    // Leftmost match: "antigravity/" followed by a run of >=1 non-\s units.
    let mut i = 0usize;
    while i + needle.len() <= ua_units.len() {
        if ua_units[i..].starts_with(&needle) {
            let run_start = i + needle.len();
            let mut run_end = run_start;
            while run_end < ua_units.len() && !is_js_space_unit(ua_units[run_end]) {
                run_end += 1;
            }
            if run_end > run_start {
                // Match found: replace units[i..run_end].
                let version_units = js_to_string_units(&version);
                let mut out: Vec<u16> = Vec::with_capacity(
                    ua_units.len() - (run_end - i) + needle.len() + version_units.len(),
                );
                out.extend_from_slice(&ua_units[..i]);
                out.extend_from_slice(&needle);
                out.extend_from_slice(&version_units);
                out.extend_from_slice(&ua_units[run_end..]);
                return Ok(units_to_value(out));
            }
        }
        i += 1;
    }
    // "antigravity/" present but never followed by a non-space run → no match.
    Ok(user_agent)
}

/// `shouldRewriteMetadata` (`antigravityIdeVersion.js:9`) — not exported,
/// inlined here.
fn should_rewrite_metadata(metadata: &Value) -> bool {
    // if (!metadata || typeof metadata !== "object" || Array.isArray(metadata))
    //   return false;
    match metadata {
        Value::Object(o) => {
            // strings/markers are typeof string/object — a $utf16 marker is a
            // string and must be rejected; other marker objects count as objects.
            if o.len() == 1 && (o.contains_key("$utf16") || o.contains_key("$num")) {
                return false;
            }
            // String(metadata.ideName || "").toLowerCase() === "antigravity"
            let ide_name = opt_prop(metadata, "ideName")
                .filter(|v| js_truthy(v))
                .map(|v| String::from_utf16_lossy(&js_to_string_units(v)).to_lowercase())
                .unwrap_or_default();
            if ide_name == "antigravity" {
                return true;
            }
            // String(metadata.ideType || "").toUpperCase() === "ANTIGRAVITY"
            let ide_type = opt_prop(metadata, "ideType")
                .filter(|v| js_truthy(v))
                .map(|v| String::from_utf16_lossy(&js_to_string_units(v)).to_uppercase())
                .unwrap_or_default();
            if ide_type == "ANTIGRAVITY" {
                return true;
            }
            // Object.prototype.hasOwnProperty.call(metadata, "ideVersion")
            o.contains_key("ideVersion")
        }
        _ => false,
    }
}

/// `bodyBuffer.toString()` for the wire domain (inside the JS `try`, so
/// callers map Err → the catch path).
fn buffer_to_string(v: &Value) -> Result<String, String> {
    let units = js_to_string_units(v);
    Ok(String::from_utf16_lossy(&units))
}

/// JSON.parse with JS semantics: every number becomes an IEEE-754 double,
/// so integers beyond 2^53 lose precision exactly like V8.
fn js_json_parse(text: &str) -> Result<Value, String> {
    let v = from_json_value(text)?;
    Ok(normalize_json_numbers(v))
}

/// Recursively rewrite integer Values that exceed the f64-safe range the
/// way `JSON.parse` would have produced them.
fn normalize_json_numbers(v: Value) -> Value {
    match v {
        Value::Array(items) => {
            Value::Array(items.into_iter().map(normalize_json_numbers).collect())
        }
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, x)| (k, normalize_json_numbers(x)))
                .collect(),
        ),
        Value::Number(n) => {
            if let Some(i) = n.as_i64()
                && i.unsigned_abs() > 9_007_199_254_740_992
            {
                return Value::from(i as f64);
            }
            if let Some(u) = n.as_u64()
                && u > 9_007_199_254_740_992
            {
                return Value::from(u as f64);
            }
            Value::Number(n)
        }
        other => other,
    }
}

/// JSON.stringify with JS semantics: integer-like keys first (numeric
/// order), then insertion order; numbers via JS Number→String; undefined
/// object props dropped / array slots → null.
fn js_json_stringify(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_json(&mut out, v)?;
    Ok(out)
}

fn write_json(out: &mut String, v: &Value) -> Result<(), String> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            out.push_str(&number_to_string(f));
        }
        Value::String(s) => write_json_string(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if is_undef(item) {
                    out.push_str("null"); // JSON.stringify: undefined → null in arrays
                } else {
                    write_json(out, item)?;
                }
            }
            out.push(']');
        }
        Value::Object(o) => {
            // $-markers that came from JSON.parse can't occur; treat as objects.
            let keys = js_ordered_keys(o);
            out.push('{');
            let mut first = true;
            for k in keys {
                let val = o.get(&k).cloned().unwrap_or(Value::Null);
                if is_undef(&val) {
                    continue; // undefined props are dropped
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_json_string(out, &k);
                out.push(':');
                write_json(out, &val)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_json_string(out: &mut String, s: &str) {
    // serde_json's string escaping matches JSON.stringify for well-formed
    // strings (", \, \b \t \n \f \r, \u00XX for other C0 controls).
    let esc = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    out.push_str(&esc);
}

/// JS own-property ordering: canonical array-index keys ("0".."2^32-2",
/// no leading zeros) numerically first, then remaining keys in insertion
/// order.
fn js_ordered_keys(o: &Map<String, Value>) -> Vec<String> {
    let mut index_keys: Vec<(u64, &String)> = Vec::new();
    let mut rest: Vec<&String> = Vec::new();
    for k in o.keys() {
        if let Some(n) = canonical_index(k) {
            index_keys.push((n, k));
        } else {
            rest.push(k);
        }
    }
    index_keys.sort_by_key(|(n, _)| *n);
    index_keys
        .into_iter()
        .map(|(_, k)| k.clone())
        .chain(rest.into_iter().cloned())
        .collect()
}

fn canonical_index(k: &str) -> Option<u64> {
    if k.is_empty() || k.len() > 10 || !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if k.len() > 1 && k.starts_with('0') {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    if n < u32::MAX as u64 { Some(n) } else { None }
}

/// Object spread `{ ...headers }` for the wire domain. Primitives spread
/// to `{}`; strings spread to indexed code-unit props; arrays to indexed
/// props; plain objects copy own enumerable props.
fn js_spread(v: &Value) -> Value {
    let mut out = Map::new();
    let spread_string_indices = |out: &mut Map<String, Value>, units: &[u16]| {
        for (i, u) in units.iter().enumerate() {
            // String iterator yields code points; object spread of a string
            // yields UTF-16 code-unit keys — lone surrogates included.
            let ch = char::from_u32(*u as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("\\u{:04x}", u));
            out.insert(i.to_string(), Value::String(ch));
        }
    };
    match js_typeof(v) {
        "string" => {
            if let Some(units) = str_units(v) {
                spread_string_indices(&mut out, &units);
            }
        }
        "object" => match v {
            Value::Null => {}
            Value::Array(items) => {
                for (i, val) in items.iter().enumerate() {
                    out.insert(i.to_string(), val.clone());
                }
            }
            Value::Object(o) => {
                // Wire markers are not plain objects: numbers/strings were
                // handled above; remaining markers (Date/Map/Set/bytes) have
                // no own enumerable string-keyed props worth copying.
                if o.len() == 1
                    && o.keys().next().is_some_and(|k| {
                        matches!(
                            k.as_str(),
                            "$num"
                                | "$bigint"
                                | "$date"
                                | "$bytes"
                                | "$buffer"
                                | "$map"
                                | "$set"
                                | "$undefined"
                                | "$object"
                        )
                    })
                    && !o.contains_key("$utf16")
                {
                    // revive step; here treat inner props as the spread source.
                    if let Some(inner) = o.get("$object") {
                        return js_spread(inner);
                    }
                } else {
                    for (k, val) in o {
                        out.insert(k.clone(), val.clone());
                    }
                }
            }
            _ => {}
        },
        _ => {} // undefined, boolean, number, bigint: no own enumerable props
    }
    // JS orders integer-index keys numerically first.
    let ordered = js_ordered_keys(&out);
    let mut final_map = Map::new();
    for k in ordered {
        if let Some(val) = out.get(&k) {
            final_map.insert(k, val.clone());
        }
    }
    Value::Object(final_map)
}

/// `nextHeaders["user-agent"] = nextUserAgent` on the spread object.
fn set_prop(obj: &mut Value, key: &str, val: Value) {
    if let Value::Object(o) = obj {
        o.insert(key.to_string(), val);
    }
}

/// Port of `applyAntigravityIdeVersionOverride`
/// (`src/mitm/antigravityIdeVersion.js:22`).
pub fn apply_antigravity_ide_version_override(
    body_buffer: serde_json::Value,
    headers: serde_json::Value,
    request_url: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // requestUrl?.includes(":generateContent") || requestUrl?.includes(":streamGenerateContent")
    let is_generation_endpoint = {
        let first = request_url_includes(&request_url, ":generateContent")?;
        if first {
            true
        } else {
            request_url_includes(&request_url, ":streamGenerateContent")?
        }
    };
    if !is_generation_endpoint {
        // !ANTIGRAVITY_IDE_VERSION_OVERRIDE_ENABLED is const false → skip.
        return Ok(serde_json::json!({
            "bodyBuffer": body_buffer,
            "headers": headers,
            "applied": false,
            "version": ANTIGRAVITY_IDE_VERSION,
        }));
    }

    // const nextHeaders = { ...headers };
    let mut next_headers = js_spread(&headers);

    // const nextUserAgent = rewriteAntigravityUserAgent(nextHeaders["user-agent"], VER)
    let ua_prop = opt_prop(&next_headers, "user-agent")
        .cloned()
        .unwrap_or_else(js_undefined);
    let next_ua = rewrite_antigravity_user_agent(
        ua_prop.clone(),
        serde_json::json!(ANTIGRAVITY_IDE_VERSION),
    )?;
    // nextUserAgent !== nextHeaders["user-agent"] — strict inequality. For
    // strings JS compares content; rewrite returns the identical reference
    // when unchanged, so equality of wire values is the right check.
    let user_agent_changed = js_strict_ne(&next_ua, &ua_prop);
    if user_agent_changed {
        set_prop(&mut next_headers, "user-agent", next_ua);
    }

    // try { JSON.parse(bodyBuffer.toString()) … } catch { fallback }
    let parsed = buffer_to_string(&body_buffer)
        .ok()
        .and_then(|text| js_json_parse(&text).ok());

    let result = match parsed {
        Some(parsed) => {
            // parsed?.metadata — optional chain
            let metadata = if is_undef(&parsed) || parsed == Value::Null {
                None
            } else {
                opt_prop(&parsed, "metadata")
            };
            let metadata = metadata.cloned().unwrap_or_else(js_undefined);
            if !should_rewrite_metadata(&metadata) {
                serde_json::json!({
                    "bodyBuffer": body_buffer,
                    "headers": next_headers,
                    "applied": user_agent_changed,
                    "version": ANTIGRAVITY_IDE_VERSION,
                })
            } else {
                // parsed.metadata.ideVersion = VER; re-serialize.
                let mut parsed = parsed;
                if let Value::Object(root) = &mut parsed
                    && let Some(Value::Object(meta)) = root.get_mut("metadata")
                {
                    meta.insert(
                        "ideVersion".to_string(),
                        Value::String(ANTIGRAVITY_IDE_VERSION.to_string()),
                    );
                }
                let text = js_json_stringify(&parsed)?;
                let bytes: Vec<u64> = text.bytes().map(|b| b as u64).collect();
                serde_json::json!({
                    "bodyBuffer": { "$buffer": bytes },
                    "headers": next_headers,
                    "applied": true,
                    "version": ANTIGRAVITY_IDE_VERSION,
                })
            }
        }
        None => serde_json::json!({
            "bodyBuffer": body_buffer,
            "headers": next_headers,
            "applied": user_agent_changed,
            "version": ANTIGRAVITY_IDE_VERSION,
        }),
    };
    Ok(result)
}

/// `requestUrl?.includes(needle)` — nullish → false; non-string → TypeError
/// with the `?.` spelling V8 uses.
fn request_url_includes(v: &Value, needle: &str) -> Result<bool, String> {
    if is_undef(v) || v == &Value::Null {
        return Ok(false);
    }
    js_includes(v, needle, "requestUrl?.includes")
}

/// `.includes(needle)` where `needle` is always a string literal.
/// `recv_desc` is the source expression V8 names in the TypeError.
fn js_includes(v: &Value, needle: &str, recv_desc: &str) -> Result<bool, String> {
    if let Some(units) = str_units(v) {
        return Ok(units_include(
            &units,
            &needle.encode_utf16().collect::<Vec<_>>(),
        ));
    }
    match v {
        Value::Array(items) => {
            // Array.prototype.includes — strict equality against elements.
            let n_units: Vec<u16> = needle.encode_utf16().collect();
            for item in items {
                if let Some(u) = str_units(item)
                    && u == n_units
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Value::Object(o)
            if o.len() == 1 && (o.contains_key("$bytes") || o.contains_key("$buffer")) =>
        {
            // TypedArray.prototype.includes — a string needle never equals
            // a number element.
            Ok(false)
        }
        _ => Err(format!("{recv_desc} is not a function")),
    }
}

/// JS `!==` for the values this port produces: identical wire values are
/// equal (strings compare by content, objects by reference — the port can
/// only produce fresh objects, and rewrite returns the input clone when
/// unchanged, which serializes identically anyway).
fn js_strict_ne(a: &Value, b: &Value) -> bool {
    a != b
}

// ── config.js ────────────────────────────────────────────────────────

/// `URL_PATTERNS` own keys (config.js:30-35). Values are the pattern lists
/// used by `isChatRequest`; order/content copied verbatim.
fn url_patterns_for(tool_key: &str) -> Option<&'static [&'static str]> {
    match tool_key {
        "antigravity" => Some(&[":generateContent", ":streamGenerateContent"]),
        "copilot" => Some(&["/chat/completions", "/v1/messages", "/responses"]),
        "kiro" => Some(&["/generateAssistantResponse"]),
        "cursor" => Some(&["/BidiAppend", "/RunSSE", "/RunPoll", "/Run"]),
        _ => None,
    }
}

/// `Object.prototype` member names that make `URL_PATTERNS[tool]` resolve
/// to a truthy non-array → `patterns.some` throws TypeError.
fn is_object_prototype_member(key: &str) -> bool {
    matches!(
        key,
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

/// Property-key coercion for `URL_PATTERNS[tool]` (`ToPropertyKey`).
fn prop_key_units(v: &Value) -> Vec<u16> {
    js_to_string_units(v)
}

/// Port of `getToolForHost` (`src/mitm/config.js:140`).
pub fn get_tool_for_host(host: serde_json::Value) -> Result<serde_json::Value, String> {
    // const h = (host || "").split(":")[0];
    let host_or_empty = if js_truthy(&host) {
        host
    } else {
        Value::String(String::new())
    };
    let units = match str_units(&host_or_empty) {
        Some(u) => u,
        None => {
            return Err("(host || \"\").split is not a function".to_string());
        }
    };
    // split(":")[0] — first segment before the first ':' code unit.
    let colon = units
        .iter()
        .position(|&u| u == b':' as u16)
        .unwrap_or(units.len());
    let h_units = &units[..colon];
    let h = String::from_utf16_lossy(h_units);
    let result = if h == "api.individual.githubcopilot.com" {
        "copilot"
    } else if h == "daily-cloudcode-pa.googleapis.com" || h == "cloudcode-pa.googleapis.com" {
        "antigravity"
    } else if h == "q.us-east-1.amazonaws.com"
        || h == "codewhisperer.us-east-1.amazonaws.com"
        || h == "runtime.us-east-1.kiro.dev"
    {
        "kiro"
    } else if h == "api2.cursor.sh" {
        "cursor"
    } else {
        return Ok(Value::Null);
    };
    Ok(Value::String(result.to_string()))
}

/// Port of `isChatRequest` (`src/mitm/config.js:41`).
pub fn is_chat_request(
    tool: serde_json::Value,
    req: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // const patterns = URL_PATTERNS[tool] || [];
    let key_units = prop_key_units(&tool);
    let key = String::from_utf16_lossy(&key_units);
    let patterns: Option<Vec<String>> = if let Some(list) = url_patterns_for(&key) {
        Some(list.iter().map(|s| s.to_string()).collect())
    } else if is_object_prototype_member(&key) {
        // URL_PATTERNS[key] resolves through Object.prototype to a truthy
        // non-array → `.some` is not a function.
        return Err("patterns.some is not a function".to_string());
    } else {
        None // undefined → []
    };
    if let Some(patterns) = patterns {
        // patterns.some((p) => (req.url || "").includes(p))
        for p in &patterns {
            // (req.url || "") — req null/undefined throws on `.url`.
            let url_val = req_prop(&req, "url")?.cloned().unwrap_or_else(js_undefined);
            let url_or_empty = if js_truthy(&url_val) {
                url_val
            } else {
                Value::String(String::new())
            };
            if js_includes(&url_or_empty, p, "(intermediate value).includes")? {
                return Ok(Value::Bool(true));
            }
        }
    }
    // if (tool === "kiro") — strict equality on string content.
    let is_kiro = str_units(&tool)
        .map(|u| u == "kiro".encode_utf16().collect::<Vec<u16>>())
        .unwrap_or(false);
    if is_kiro {
        // String(req.headers?.["x-amz-target"] || "").includes("GenerateAssistantResponse")
        let headers = opt_prop(&req, "headers");
        let target = headers
            .and_then(|h| opt_prop(h, "x-amz-target"))
            .cloned()
            .unwrap_or_else(js_undefined);
        let coerced = if js_truthy(&target) {
            target
        } else {
            Value::String(String::new())
        };
        let s_units = js_to_string_units(&coerced);
        if units_include(
            &s_units,
            &"GenerateAssistantResponse"
                .encode_utf16()
                .collect::<Vec<_>>(),
        ) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

/// `isBinaryData(buffer)` (`config.js:148`) — internal, inlined.
fn is_binary_data(body: &Value) -> Result<bool, String> {
    // if (!buffer || buffer.length === 0) return false;
    if !js_truthy(body) {
        return Ok(false);
    }
    // length + slice(0, min(100, length)) — only strings, Buffers/Uint8Arrays
    // and arrays have both; everything else truthy throws on `.slice`.
    enum Sample {
        Bytes(Vec<u8>),
        Chars(Vec<u16>), // one unit per element
        Items(Vec<Value>),
    }
    let (len, sample) = match body {
        Value::String(_) => {
            // INFALLIBLE-adjacent: a $utf16 marker always yields units; a
            // malformed one behaves like the empty string → not binary.
            let units = str_units(body).unwrap_or_default();
            let n = units.len();
            if n == 0 {
                return Ok(false);
            }
            let take = n.min(100);
            (n, Sample::Chars(units[..take].to_vec()))
        }
        Value::Object(o) if o.len() == 1 && o.contains_key("$utf16") => {
            // INFALLIBLE-adjacent: a $utf16 marker always yields units; a
            // malformed one behaves like the empty string → not binary.
            let units = str_units(body).unwrap_or_default();
            let n = units.len();
            if n == 0 {
                return Ok(false);
            }
            let take = n.min(100);
            (n, Sample::Chars(units[..take].to_vec()))
        }
        Value::Object(o)
            if o.len() == 1 && (o.contains_key("$buffer") || o.contains_key("$bytes")) =>
        {
            let arr = o
                .get("$buffer")
                .or_else(|| o.get("$bytes"))
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            let n = arr.len();
            if n == 0 {
                return Ok(false);
            }
            let take = n.min(100);
            let bytes: Vec<u8> = arr[..take]
                .iter()
                .map(|x| x.as_u64().unwrap_or(0) as u8)
                .collect();
            (n, Sample::Bytes(bytes))
        }
        Value::Array(items) => {
            let n = items.len();
            if n == 0 {
                return Ok(false);
            }
            let take = n.min(100);
            (n, Sample::Items(items[..take].to_vec()))
        }
        _ => {
            return Err("buffer.slice is not a function".to_string());
        }
    };
    let _ = len;
    let sample_len = match &sample {
        Sample::Bytes(b) => b.len(),
        Sample::Chars(c) => c.len(),
        Sample::Items(i) => i.len(),
    };
    if sample_len == 0 {
        return Ok(false); // unreachable given length>0, but JS-safe
    }
    let mut non_printable = 0usize;
    match sample {
        Sample::Bytes(bytes) => {
            for byte in bytes {
                let v = Value::from(byte);
                if js_num_lt(&v, 32.0)
                    && strict_ne_number(&v, 9.0)
                    && strict_ne_number(&v, 10.0)
                    && strict_ne_number(&v, 13.0)
                {
                    non_printable += 1;
                }
                if js_num_gt(&v, 126.0) {
                    non_printable += 1;
                }
            }
        }
        Sample::Chars(units) => {
            for u in units {
                // sample[i] is a one-code-unit string
                let ch = char::from_u32(u as u32)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| {
                        // lone surrogate → $utf16 marker string
                        String::from_utf16(&[u]).unwrap_or_default()
                    });
                let v = if ch.is_empty() {
                    utf16_string(&[u])
                } else {
                    Value::String(ch)
                };
                if js_num_lt(&v, 32.0)
                    && strict_ne_number(&v, 9.0)
                    && strict_ne_number(&v, 10.0)
                    && strict_ne_number(&v, 13.0)
                {
                    non_printable += 1;
                }
                if js_num_gt(&v, 126.0) {
                    non_printable += 1;
                }
            }
        }
        Sample::Items(items) => {
            for v in &items {
                if js_num_lt(v, 32.0)
                    && strict_ne_number(v, 9.0)
                    && strict_ne_number(v, 10.0)
                    && strict_ne_number(v, 13.0)
                {
                    non_printable += 1;
                }
                if js_num_gt(v, 126.0) {
                    non_printable += 1;
                }
            }
        }
    }
    Ok((non_printable as f64 / sample_len as f64) > 0.3)
}

/// `/\/models\/([^/:]+)/` on UTF-16 units — leftmost match, capture of one
/// or more units that are not '/' or ':'.
fn match_models_url(url_units: &[u16]) -> Option<Vec<u16>> {
    let pat: Vec<u16> = "/models/".encode_utf16().collect();
    let mut i = 0usize;
    while i + pat.len() <= url_units.len() {
        if url_units[i..].starts_with(&pat) {
            let start = i + pat.len();
            let mut end = start;
            while end < url_units.len()
                && url_units[end] != b'/' as u16
                && url_units[end] != b':' as u16
            {
                end += 1;
            }
            if end > start {
                return Some(url_units[start..end].to_vec());
            }
        }
        i += 1;
    }
    None
}

/// Port of `extractModel` (`src/mitm/config.js:164`).
pub fn extract_model(
    url: serde_json::Value,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // const urlMatch = url.match(/\/models\/([^/:]+)/);
    let url_units = match str_units(&url) {
        Some(u) => u,
        None => {
            return match url {
                Value::Null => Err("Cannot read properties of null (reading 'match')".to_string()),
                _ if is_undef(&url) => {
                    Err("Cannot read properties of undefined (reading 'match')".to_string())
                }
                _ => Err("url.match is not a function".to_string()),
            };
        }
    };
    // const urlModel = urlMatch?.[1] || null;
    let url_model = match match_models_url(&url_units) {
        Some(cap) => units_to_value(cap),
        None => Value::Null,
    };

    // if (isBinaryData(body)) return urlModel;   (throws propagate)
    if is_binary_data(&body)? {
        return Ok(url_model);
    }

    // try { … } catch { return urlModel; }
    let inner = (|| -> Result<Value, String> {
        let text = buffer_to_string(&body)?;
        let parsed = js_json_parse(&text)?;

        // if (parsed.conversationState) — truthy check; `.conversationState`
        // on null/undefined throws (caught → urlModel).
        let conv_state = req_prop(&parsed, "conversationState")?
            .cloned()
            .unwrap_or_else(js_undefined);
        if js_truthy(&conv_state) {
            // parsed.conversationState.currentMessage?.userInputMessage?.modelId || null
            let current = opt_prop(&conv_state, "currentMessage")
                .cloned()
                .unwrap_or_else(js_undefined);
            let user_input = opt_prop(&current, "userInputMessage")
                .cloned()
                .unwrap_or_else(js_undefined);
            let model_id = opt_prop(&user_input, "modelId")
                .cloned()
                .unwrap_or_else(js_undefined);
            return Ok(if js_truthy(&model_id) {
                model_id
            } else {
                Value::Null
            });
        }

        // const model = urlModel || parsed.model || null;
        let parsed_model = opt_prop(&parsed, "model")
            .cloned()
            .unwrap_or_else(js_undefined);
        let model = if js_truthy(&url_model) {
            url_model.clone()
        } else if js_truthy(&parsed_model) {
            parsed_model
        } else {
            Value::Null
        };

        // const cleanModelName = String(model).replace(/^models\//, "");
        let mut clean_units = js_to_string_units(&model);
        let prefix: Vec<u16> = "models/".encode_utf16().collect();
        if units_starts_with(&clean_units, "models/") {
            clean_units.drain(..prefix.len());
        }
        let clean_name = String::from_utf16_lossy(&clean_units);

        if clean_name == "gemini-3.6-flash-tiered"
            || clean_name == "gemini-3.7-flash-tiered"
            || clean_name == "gemini-3.8-flash-tiered"
        {
            let ver = if clean_name.contains("3.8") {
                "3.8"
            } else if clean_name.contains("3.7") {
                "3.7"
            } else {
                "3.6"
            };
            // parsed.request?.generationConfig?.thinkingConfig?.thinkingLevel
            //   || parsed.generationConfig?.thinkingConfig?.thinkingLevel
            let raw_level = {
                let req = opt_prop(&parsed, "request")
                    .cloned()
                    .unwrap_or_else(js_undefined);
                let gen1 = opt_prop(&req, "generationConfig")
                    .cloned()
                    .unwrap_or_else(js_undefined);
                let think1 = opt_prop(&gen1, "thinkingConfig")
                    .cloned()
                    .unwrap_or_else(js_undefined);
                let lvl1 = opt_prop(&think1, "thinkingLevel")
                    .cloned()
                    .unwrap_or_else(js_undefined);
                if js_truthy(&lvl1) {
                    lvl1
                } else {
                    let gen2 = opt_prop(&parsed, "generationConfig")
                        .cloned()
                        .unwrap_or_else(js_undefined);
                    let think2 = opt_prop(&gen2, "thinkingConfig")
                        .cloned()
                        .unwrap_or_else(js_undefined);
                    opt_prop(&think2, "thinkingLevel")
                        .cloned()
                        .unwrap_or_else(js_undefined)
                }
            };
            // ["high","medium","low"].includes(String(rawLevel).toLowerCase())
            let level_str =
                String::from_utf16_lossy(&js_to_string_units(&raw_level)).to_lowercase();
            let level = if matches!(level_str.as_str(), "high" | "medium" | "low") {
                level_str
            } else {
                "medium".to_string()
            };
            return Ok(Value::String(format!("gemini-{ver}-flash-{level}")));
        }
        Ok(model)
    })();
    match inner {
        Ok(v) => Ok(v),
        Err(_) => Ok(url_model), // catch { return urlModel; }
    }
}

// ── winElevated.js ───────────────────────────────────────────────────

/// Port of `quotePs` (`src/mitm/winElevated.js:24`).
pub fn quote_ps(value: serde_json::Value) -> Result<serde_json::Value, String> {
    // `'${String(value).replace(/'/g, "''")}'`
    let units = js_to_string_units(&value);
    let mut out: Vec<u16> = Vec::with_capacity(units.len() + 4);
    out.push(b'\'' as u16);
    for u in units {
        if u == b'\'' as u16 {
            out.push(b'\'' as u16);
            out.push(b'\'' as u16);
        } else {
            out.push(u);
        }
    }
    out.push(b'\'' as u16);
    Ok(units_to_value(out))
}

// ---------------------------------------------------------------------------
// Round 3: Rust MITM proxy core (oracle `src/mitm/server.js` request
// routing + `config.js` model mapping). Transport (TLS termination)
// lives in the server (`missing_api_routes`, feature `mitm-tls`);
// this module is the transport-agnostic decision + DNS + HTTP/1.1
// head helpers, unit-tested without sockets to the internet.
// Intercept parity: antigravity/copilot = model swap + forward JSON
// to the router (oracle handlers); cursor = oracle 501; kiro =
// CodeWhisperer→OpenAI rewrite to the router + OpenAI-SSE→AWS
// EventStream re-encode (`mitm_kiro`, oracle `handlers/kiro.js`),
// executed by the server's MITM connection handler.
// ---------------------------------------------------------------------------

/// What the proxy should do with one decrypted request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MitmDecision {
    Health,
    Passthrough {
        reason: String,
    },
    Intercept {
        tool: String,
        mapped_model: String,
        router_path: String,
    },
    /// Oracle cursor handler: 501 not_implemented.
    CursorNotImplemented,
}

/// Antigravity model synonyms (`config.js` MODEL_SYNONYMS, verbatim).
fn antigravity_synonym(model: &str) -> Option<&'static str> {
    Some(match model {
        "gemini-default" => "gemini-3.8-flash-medium",
        "gemini-3.5-flash-high" => "gemini-3.8-flash-high",
        "gemini-3.5-flash-medium" => "gemini-3.8-flash-medium",
        "gemini-3.5-flash-low" => "gemini-3.8-flash-low",
        "gemini-3.5-flash-extra-low" => "gemini-3.8-flash-low",
        "gemini-3.8-flash" => "gemini-3.8-flash-medium",
        "gemini-3.8-flash-high" => "gemini-3.8-flash-high",
        "gemini-3.8-flash-medium" => "gemini-3.8-flash-medium",
        "gemini-3.8-flash-low" => "gemini-3.8-flash-low",
        "gemini-3.7-flash-high" => "gemini-3.7-flash-high",
        "gemini-3.7-flash-medium" => "gemini-3.7-flash-medium",
        "gemini-3.7-flash-low" => "gemini-3.7-flash-low",
        "gemini-3.6-flash-high" => "gemini-3.6-flash-high",
        "gemini-3.6-flash-medium" => "gemini-3.6-flash-medium",
        "gemini-3.6-flash-low" => "gemini-3.6-flash-low",
        "gemini-3.1-pro-high" => "gemini-pro-agent",
        "gemini-3-pro-high" => "gemini-pro-agent",
        "gemini-3-pro-low" => "gemini-3.1-pro-low",
        "claude-sonnet-5-5-high" => "claude-sonnet-5-5-high",
        "claude-sonnet-5-5-medium" => "claude-sonnet-5-5-medium",
        "claude-sonnet-5-5-low" => "claude-sonnet-5-5-low",
        "claude-sonnet-5-5" => "claude-sonnet-5-5",
        "claude-sonnet-5.5" => "claude-sonnet-5-5",
        "claude-sonnet-5.5-high" => "claude-sonnet-5-5-high",
        "claude-sonnet-5.5-medium" => "claude-sonnet-5-5-medium",
        "claude-sonnet-5.5-low" => "claude-sonnet-5-5-low",
        "claude-sonnet-5-5-thinking" => "claude-sonnet-5-5",
        "claude-sonnet-5.5-thinking" => "claude-sonnet-5-5",
        "claude-opus-5-5-high" => "claude-opus-5-5-high",
        "claude-opus-5-5-medium" => "claude-opus-5-5-medium",
        "claude-opus-5-5-low" => "claude-opus-5-5-low",
        "claude-opus-5-5" => "claude-opus-5-5",
        "claude-opus-5.5" => "claude-opus-5-5",
        "claude-opus-5.5-high" => "claude-opus-5-5-high",
        "claude-opus-5.5-medium" => "claude-opus-5-5-medium",
        "claude-opus-5.5-low" => "claude-opus-5-5-low",
        "claude-opus-5-5-thinking" => "claude-opus-5-5",
        "claude-opus-5.5-thinking" => "claude-opus-5-5",
        "claude-sonnet-4.6" => "claude-sonnet-4-6",
        "claude-opus-4.6" => "claude-opus-4-6-thinking",
        "claude-opus-4.6-thinking" => "claude-opus-4-6-thinking",
        _ => return None,
    })
}

/// `getMappedModel` (`server.js:111`): synonym-normalize, exact
/// alias, prefix alias, then antigravity pattern fallback.
pub fn mapped_model(
    tool: &str,
    model: Option<&str>,
    aliases: Option<&Map<String, Value>>,
) -> Option<String> {
    let model = model?;
    let aliases = aliases?;
    let normalized = model.strip_prefix("models/").unwrap_or(model);
    let lookup = if tool == "antigravity" {
        antigravity_synonym(normalized).unwrap_or(normalized)
    } else {
        normalized
    };
    let alias_str = |k: &str| {
        aliases
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if let Some(m) = alias_str(lookup) {
        return Some(m);
    }
    for (k, v) in aliases {
        if !k.is_empty()
            && v.as_str().is_some_and(|s| !s.is_empty())
            && (lookup.starts_with(k.as_str()) || k.starts_with(lookup))
        {
            return v.as_str().map(str::to_string);
        }
    }
    if tool == "antigravity" {
        // MODEL_PATTERNS (config.js), order preserved.
        const PATTERNS: &[(&str, &str)] = &[
            (
                r"(?i)flash.*extra.*low|extra.*low.*flash|flash.*low|low.*flash",
                "gemini-3.8-flash-low",
            ),
            (
                r"(?i)flash.*medium|medium.*flash",
                "gemini-3.8-flash-medium",
            ),
            (
                r"(?i)flash.*agent|agent.*flash|flash",
                "gemini-3.8-flash-high",
            ),
            (r"(?i)pro.*low|low.*pro", "gemini-3.1-pro-low"),
            (r"(?i)gemini.*pro|pro.*gemini", "gemini-pro-agent"),
            (
                r"(?i)opus.*5[.-]5.*high|5[.-]5.*opus.*high",
                "claude-opus-5-5-high",
            ),
            (
                r"(?i)opus.*5[.-]5.*medium|5[.-]5.*opus.*medium",
                "claude-opus-5-5-medium",
            ),
            (
                r"(?i)opus.*5[.-]5.*low|5[.-]5.*opus.*low",
                "claude-opus-5-5-low",
            ),
            (
                r"(?i)sonnet.*5[.-]5.*high|5[.-]5.*sonnet.*high",
                "claude-sonnet-5-5-high",
            ),
            (
                r"(?i)sonnet.*5[.-]5.*medium|5[.-]5.*sonnet.*medium",
                "claude-sonnet-5-5-medium",
            ),
            (
                r"(?i)sonnet.*5[.-]5.*low|5[.-]5.*sonnet.*low",
                "claude-sonnet-5-5-low",
            ),
            (r"(?i)opus.*5[.-]5|5[.-]5.*opus", "claude-opus-5-5"),
            (r"(?i)sonnet.*5[.-]5|5[.-]5.*sonnet", "claude-sonnet-5-5"),
            (r"(?i)opus", "claude-opus-4-6-thinking"),
            (r"(?i)sonnet|claude", "claude-sonnet-4-6"),
            (r"(?i)gpt.*oss|oss", "gpt-oss-120b-medium"),
        ];
        for (pat, alias) in PATTERNS {
            if regex::Regex::new(pat).is_ok_and(|re| re.is_match(lookup))
                && let Some(m) = alias_str(alias)
            {
                return Some(m);
            }
        }
    }
    None
}

/// Model named by a request: URL `/models/<id>` (Gemini), else JSON
/// `model`, else kiro `conversationState...modelId` (`extractModel`).
pub fn request_model(url: &str, body: &[u8]) -> Option<String> {
    if let Some(idx) = url.find("/models/") {
        let rest = &url[idx + "/models/".len()..];
        let end = rest.find(['/', ':']).unwrap_or(rest.len());
        if end > 0 {
            return Some(rest[..end].to_string());
        }
    }
    let parsed: Value = serde_json::from_slice(body).ok()?;
    if let Some(m) = parsed.get("model").and_then(Value::as_str)
        && !m.is_empty()
    {
        return Some(m.to_string());
    }
    parsed
        .pointer("/conversationState/currentMessage/userInputMessage/modelId")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Router path for an intercepted request (copilot URL_MAP;
/// antigravity always `/v1/chat/completions`).
pub fn router_path_for(tool: &str, url: &str) -> &'static str {
    if tool == "copilot" {
        if url.contains("/v1/messages") {
            return "/v1/messages";
        }
        if url.contains("/responses") {
            return "/v1/responses";
        }
    }
    "/v1/chat/completions"
}

/// Full routing decision (`server.js` request handler).
/// `aliases_for_tool` reads the persisted `mitmAlias` KV for a tool.
pub fn mitm_decision(
    host: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    aliases_for_tool: &dyn Fn(&str) -> Option<Map<String, Value>>,
) -> MitmDecision {
    if url == "/_mitm_health" {
        return MitmDecision::Health;
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    // Anti-loop: requests from the router itself pass through.
    if header("x-request-source") == Some("local") {
        return MitmDecision::Passthrough {
            reason: "internal request".into(),
        };
    }
    let tool = match get_tool_for_host(Value::String(host.to_string())) {
        Ok(Value::String(t)) => t,
        _ => {
            return MitmDecision::Passthrough {
                reason: "unknown host".into(),
            };
        }
    };
    let mut header_map = Map::new();
    for (k, v) in headers {
        header_map.insert(k.to_ascii_lowercase(), Value::String(v.clone()));
    }
    let req = serde_json::json!({"url": url, "headers": Value::Object(header_map)});
    let is_chat = matches!(
        is_chat_request(Value::String(tool.clone()), req),
        Ok(Value::Bool(true))
    );
    if !is_chat {
        return MitmDecision::Passthrough {
            reason: "not a chat request".into(),
        };
    }
    if tool == "cursor" {
        return MitmDecision::CursorNotImplemented;
    }
    let model = request_model(url, body);
    // MODEL_NO_MAP: antigravity tab-autocomplete stays native.
    if tool == "antigravity"
        && let Some(m) = &model
    {
        let lower = m.to_ascii_lowercase();
        if lower.starts_with("tab_") || lower.starts_with("tab-") {
            return MitmDecision::Passthrough {
                reason: "no-map model".into(),
            };
        }
    }
    let aliases = aliases_for_tool(&tool);
    match mapped_model(&tool, model.as_deref(), aliases.as_ref()) {
        Some(mapped) => MitmDecision::Intercept {
            router_path: router_path_for(&tool, url).to_string(),
            tool,
            mapped_model: mapped,
        },
        None => MitmDecision::Passthrough {
            reason: "no mapped model".into(),
        },
    }
}

/// Passthrough target host (`server.js` HOST_REWRITE): prod
/// cloudcode-pa chat endpoints go to the daily endpoint.
pub fn passthrough_target_host(host: &str, url: &str) -> String {
    let host = host.split(':').next().unwrap_or(host);
    let is_chat_endpoint =
        url.contains(":generateContent") || url.contains(":streamGenerateContent");
    if is_chat_endpoint && host == "cloudcode-pa.googleapis.com" {
        "daily-cloudcode-pa.googleapis.com".to_string()
    } else {
        host.to_string()
    }
}

// --- Minimal DNS A resolver (oracle `resolveTargetIP`: query 8.8.8.8
// directly so /etc/hosts MITM entries cannot loop). ---

pub fn build_dns_query(host: &str, id: u16) -> Vec<u8> {
    let mut q = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // RD
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    for label in host.trim_end_matches('.').split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // A, IN
    q
}

/// First A record in a DNS response, following compression pointers.
pub fn parse_dns_a_response(resp: &[u8]) -> Option<std::net::Ipv4Addr> {
    if resp.len() < 12 {
        return None;
    }
    let qd = u16::from_be_bytes([resp[4], resp[5]]) as usize;
    let an = u16::from_be_bytes([resp[6], resp[7]]) as usize;
    let mut off = 12usize;
    let skip_name = |mut off: usize| -> Option<usize> {
        loop {
            let len = *resp.get(off)? as usize;
            if len == 0 {
                return Some(off + 1);
            }
            if len & 0xc0 == 0xc0 {
                return Some(off + 2);
            }
            off += 1 + len;
        }
    };
    for _ in 0..qd {
        off = skip_name(off)? + 4;
    }
    for _ in 0..an {
        off = skip_name(off)?;
        let rtype = u16::from_be_bytes([*resp.get(off)?, *resp.get(off + 1)?]);
        let rdlen = u16::from_be_bytes([*resp.get(off + 8)?, *resp.get(off + 9)?]) as usize;
        let rdata = off + 10;
        if rtype == 1 && rdlen == 4 {
            return Some(std::net::Ipv4Addr::new(
                *resp.get(rdata)?,
                *resp.get(rdata + 1)?,
                *resp.get(rdata + 2)?,
                *resp.get(rdata + 3)?,
            ));
        }
        off = rdata + rdlen;
    }
    None
}

/// Resolve `host` via a specific UDP DNS server (no /etc/hosts).
pub fn resolve_via_udp(
    host: &str,
    server: std::net::SocketAddr,
    timeout: std::time::Duration,
) -> Result<std::net::Ipv4Addr, String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    socket.connect(server).map_err(|e| e.to_string())?;
    let id = (std::process::id() & 0xffff) as u16;
    socket
        .send(&build_dns_query(host, id))
        .map_err(|e| format!("DNS query to {server}: {e}"))?;
    let mut buf = [0u8; 2048];
    let n = socket
        .recv(&mut buf)
        .map_err(|e| format!("DNS response from {server}: {e}"))?;
    parse_dns_a_response(&buf[..n]).ok_or_else(|| format!("no A record for {host} via {server}"))
}

/// Oracle resolver: 8.8.8.8:53, overridable via `MITM_DNS_SERVER`
/// (`ip:port`, for tests / private resolvers).
pub fn resolve_upstream_ip(host: &str) -> Result<std::net::Ipv4Addr, String> {
    let server: std::net::SocketAddr = std::env::var("MITM_DNS_SERVER")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| "8.8.8.8:53".parse().expect("static addr"));
    resolve_via_udp(host, server, std::time::Duration::from_secs(5))
}

// --- HTTP/1.1 head helpers for the TLS loop. ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpHead {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub content_length: usize,
    pub chunked: bool,
}

/// Parse a request head (up to and including the blank line).
/// Returns (head, head_len) or None if incomplete/invalid.
pub fn parse_http_head(buf: &[u8]) -> Option<(HttpHead, usize)> {
    let text = std::str::from_utf8(buf).ok()?;
    let end = text.find("\r\n\r\n")?;
    let head_len = end + 4;
    let mut lines = text[..end].split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let (k, v) = (k.trim().to_string(), v.trim().to_string());
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().unwrap_or(0);
            }
            if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
            headers.push((k, v));
        }
    }
    Some((
        HttpHead {
            method,
            target,
            headers,
            content_length,
            chunked,
        },
        head_len,
    ))
}

/// Decode a chunked body; None if incomplete.
pub fn decode_chunked(buf: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut off = 0usize;
    loop {
        let line_end = buf[off..].windows(2).position(|w| w == b"\r\n")? + off;
        let size_str = std::str::from_utf8(&buf[off..line_end]).ok()?;
        let size = usize::from_str_radix(size_str.split(';').next()?.trim(), 16).ok()?;
        let data_start = line_end + 2;
        if size == 0 {
            return Some(out);
        }
        if buf.len() < data_start + size + 2 {
            return None;
        }
        out.extend_from_slice(&buf[data_start..data_start + size]);
        off = data_start + size + 2;
    }
}

#[cfg(test)]
mod mitm_proxy_core_tests {
    use super::*;

    fn aliases(pairs: &[(&str, &str)]) -> Option<Map<String, Value>> {
        let mut m = Map::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), Value::String(v.to_string()));
        }
        Some(m)
    }

    #[test]
    fn decision_health_antiloop_unknown() {
        let none = |_: &str| None;
        assert_eq!(
            mitm_decision("x", "/_mitm_health", &[], b"", &none),
            MitmDecision::Health
        );
        assert!(matches!(
            mitm_decision(
                "daily-cloudcode-pa.googleapis.com",
                "/v1:generateContent",
                &[("x-request-source".into(), "local".into())],
                b"{}",
                &none
            ),
            MitmDecision::Passthrough { .. }
        ));
        assert!(matches!(
            mitm_decision("example.com", "/", &[], b"", &none),
            MitmDecision::Passthrough { .. }
        ));
    }

    #[test]
    fn decision_intercept_copilot_and_antigravity() {
        let get = |tool: &str| match tool {
            "copilot" => aliases(&[("gpt-5", "provider/gpt-5")]),
            "antigravity" => aliases(&[("gemini-pro-agent", "provider/pro")]),
            _ => None,
        };
        let d = mitm_decision(
            "api.individual.githubcopilot.com",
            "/chat/completions",
            &[],
            br#"{"model":"gpt-5","messages":[]}"#,
            &get,
        );
        assert_eq!(
            d,
            MitmDecision::Intercept {
                tool: "copilot".into(),
                mapped_model: "provider/gpt-5".into(),
                router_path: "/v1/chat/completions".into(),
            }
        );
        // Synonym + pattern fallback: gemini-3.1-pro-high -> gemini-pro-agent.
        let d = mitm_decision(
            "daily-cloudcode-pa.googleapis.com",
            "/v1/models/gemini-3.1-pro-high:streamGenerateContent",
            &[],
            br#"{"request":{"contents":[]}}"#,
            &get,
        );
        assert!(matches!(
            d,
            MitmDecision::Intercept { ref mapped_model, .. } if mapped_model == "provider/pro"
        ));
        // No-map tab model passes through even with aliases.
        let d = mitm_decision(
            "daily-cloudcode-pa.googleapis.com",
            "/v1/models/tab_flash_lite_preview:generateContent",
            &[],
            b"{}",
            &get,
        );
        assert!(matches!(d, MitmDecision::Passthrough { .. }));
        // Cursor oracle 501.
        assert_eq!(
            mitm_decision("api2.cursor.sh", "/RunSSE", &[], b"", &get),
            MitmDecision::CursorNotImplemented
        );
    }

    #[test]
    fn decision_kiro_intercept_and_passthrough() {
        let get = |tool: &str| match tool {
            "kiro" => aliases(&[("claude-sonnet-4.5", "provider/sonnet")]),
            _ => None,
        };
        let body = br#"{"conversationState":{"currentMessage":{"userInputMessage":{"content":"hi","modelId":"claude-sonnet-4.5"}}}}"#;
        // Kiro IDE 1.0.228+: POST / + x-amz-target, on each kiro host.
        for host in [
            "runtime.us-east-1.kiro.dev",
            "q.us-east-1.amazonaws.com",
            "codewhisperer.us-east-1.amazonaws.com",
        ] {
            let d = mitm_decision(
                host,
                "/",
                &[(
                    "x-amz-target".into(),
                    "KiroRuntimeService.GenerateAssistantResponse".into(),
                )],
                body,
                &get,
            );
            assert_eq!(
                d,
                MitmDecision::Intercept {
                    tool: "kiro".into(),
                    mapped_model: "provider/sonnet".into(),
                    router_path: "/v1/chat/completions".into(),
                },
                "host {host}"
            );
        }
        // Legacy path form intercepts without the header.
        let d = mitm_decision(
            "runtime.us-east-1.kiro.dev:443",
            "/generateAssistantResponse",
            &[],
            body,
            &get,
        );
        assert!(matches!(d, MitmDecision::Intercept { ref tool, .. } if tool == "kiro"));
        // Non-chat kiro request passes through untouched.
        let d = mitm_decision(
            "runtime.us-east-1.kiro.dev",
            "/ListAvailableModels",
            &[],
            body,
            &get,
        );
        assert!(matches!(d, MitmDecision::Passthrough { .. }));
        // Unmapped kiro model passes through (oracle getMappedModel null).
        let unmapped = br#"{"conversationState":{"currentMessage":{"userInputMessage":{"content":"hi","modelId":"auto"}}}}"#;
        let d = mitm_decision(
            "runtime.us-east-1.kiro.dev",
            "/",
            &[(
                "x-amz-target".into(),
                "KiroRuntimeService.GenerateAssistantResponse".into(),
            )],
            unmapped,
            &get,
        );
        assert!(matches!(d, MitmDecision::Passthrough { .. }));
        // Binary EventStream body: no model extractable → passthrough.
        let frame = crate::mitm_kiro::build_initial_response_frame("");
        let d = mitm_decision(
            "runtime.us-east-1.kiro.dev",
            "/",
            &[(
                "x-amz-target".into(),
                "KiroRuntimeService.GenerateAssistantResponse".into(),
            )],
            &frame,
            &get,
        );
        assert!(matches!(d, MitmDecision::Passthrough { .. }));
        // Non-kiro host with kiro shape/headers is not intercepted.
        let d = mitm_decision(
            "example.com",
            "/generateAssistantResponse",
            &[(
                "x-amz-target".into(),
                "KiroRuntimeService.GenerateAssistantResponse".into(),
            )],
            body,
            &get,
        );
        assert!(matches!(d, MitmDecision::Passthrough { .. }));
    }

    #[test]
    fn dns_query_and_response_parse() {
        let q = build_dns_query("api2.cursor.sh", 0x1234);
        assert_eq!(&q[0..2], &[0x12, 0x34]);
        // Craft a response: echo question, one A answer via pointer.
        let mut resp = q.clone();
        resp[2] = 0x81;
        resp[3] = 0x80;
        resp[6] = 0;
        resp[7] = 1; // ANCOUNT=1
        resp.extend_from_slice(&[
            0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x04, 1, 2, 3, 4,
        ]);
        assert_eq!(
            parse_dns_a_response(&resp),
            Some(std::net::Ipv4Addr::new(1, 2, 3, 4))
        );
    }

    #[test]
    fn dns_resolve_via_mock_udp() {
        let server = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, peer) = server.recv_from(&mut buf).unwrap();
            let mut resp = buf[..n].to_vec();
            resp[2] = 0x81;
            resp[3] = 0x80;
            resp[7] = 1;
            resp.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
            // Connected send: sandbox blocks unconnected UDP send_to.
            let _ = server.connect(peer);
            let _ = server.send(&resp);
        });
        let ip = resolve_via_udp("example.com", addr, std::time::Duration::from_secs(15)).unwrap();
        assert_eq!(ip, std::net::Ipv4Addr::new(93, 184, 216, 34));
    }

    #[test]
    fn http_head_and_chunked() {
        let raw =
            b"POST /v1/chat HTTP/1.1\r\nHost: api2.cursor.sh\r\nContent-Length: 5\r\n\r\nhello";
        let (head, len) = parse_http_head(raw).unwrap();
        assert_eq!(head.method, "POST");
        assert_eq!(head.content_length, 5);
        assert_eq!(&raw[len..], b"hello");
        assert_eq!(
            decode_chunked(b"5\r\nhello\r\n0\r\n\r\n").unwrap(),
            b"hello"
        );
        assert!(decode_chunked(b"5\r\nhel").is_none());
        assert_eq!(
            passthrough_target_host("cloudcode-pa.googleapis.com", "/x:generateContent"),
            "daily-cloudcode-pa.googleapis.com"
        );
        assert_eq!(
            passthrough_target_host("cloudcode-pa.googleapis.com", "/auth"),
            "cloudcode-pa.googleapis.com"
        );
    }
}
