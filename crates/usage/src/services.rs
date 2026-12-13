//! Provider usage parsing: weekly-quota summary, Claude reset grants, GLM/Grok billing, Grok credits frame decode, Kimi/Zed shaping, finite-number coercion. Network fetchers stay JS-side.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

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

/// A JS number inside a structured value (`$num` markers for
/// NaN/Infinity/-0, integers stay integers).
fn number(n: f64) -> Value {
    if n.is_nan() {
        serde_json::json!({ "$num": "NaN" })
    } else if n.is_infinite() {
        serde_json::json!({ "$num": if n > 0.0 { "Infinity" } else { "-Infinity" } })
    } else if n == 0.0 && n.is_sign_negative() {
        serde_json::json!({ "$num": "-0" })
    } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

/// JS `Math.round`: nearest integer, halves toward +∞, `-0` preserved.
fn math_round(x: f64) -> f64 {
    if !x.is_finite() || x == x.trunc() {
        return x;
    }
    let floor = x.floor();
    let r = if x - floor >= 0.5 { floor + 1.0 } else { floor };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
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

// ————————————————————————————————————————————————————————————————————
// JS value helpers (wire markers: $undefined, $num, $utf16, $date, $buffer…)
// ————————————————————————————————————————————————————————————————————

fn undef() -> Value {
    js_undefined()
}

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// JS `typeof` for wire values (markers carry their JS type).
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

/// JS truthiness.
fn truthy(v: &Value) -> bool {
    if is_undef(v) || v.is_null() {
        return false;
    }
    if let Value::Bool(b) = v {
        return *b;
    }
    if let Some(n) = as_number(v) {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(units) = string_units(v) {
        return !units.is_empty();
    }
    true
}

/// UTF-16 code units of a JS string value (plain or `$utf16` marker).
fn units_of(v: &Value) -> Option<Vec<u16>> {
    string_units(v)
}

/// JS `String(x)`/template-literal coercion → UTF-16 units.
fn to_string_units(v: &Value) -> Vec<u16> {
    match js_typeof(v) {
        "undefined" => "undefined".encode_utf16().collect(),
        "object" if v.is_null() => "null".encode_utf16().collect(),
        "boolean" => {
            if v.as_bool() == Some(true) {
                "true".encode_utf16().collect()
            } else {
                "false".encode_utf16().collect()
            }
        }
        "number" => {
            let n = as_number(v).unwrap_or(f64::NAN);
            number_to_string(n).encode_utf16().collect()
        }
        "string" => units_of(v).unwrap_or_default(),
        "bigint" => {
            let s = v
                .as_object()
                .and_then(|o| o.get("$bigint"))
                .and_then(Value::as_str)
                .unwrap_or("");
            s.encode_utf16().collect()
        }
        _ => {
            if let Value::Array(items) = v {
                // Array.prototype.toString: join(","), null/undefined → "".
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    if is_nullish(item) {
                        continue;
                    }
                    out.extend(to_string_units(item));
                }
                out
            } else {
                "[object Object]".encode_utf16().collect()
            }
        }
    }
}

fn to_string_value(v: &Value) -> Value {
    utf16_string(&to_string_units(v))
}

/// Strict `===` for primitive wire values (objects compare by identity, which
/// JSON inputs can never share — distinct objects are never `===`).
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => {
            if let (Some(x), Some(y)) = (as_number(a), as_number(b)) {
                // JS `===` on numbers: NaN !== NaN, -0 === +0.
                return x == y;
            }
            if let (Some(x), Some(y)) = (units_of(a), units_of(b))
                && js_typeof(a) == "string"
                && js_typeof(b) == "string"
            {
                return x == y;
            }
            if let (Value::String(x), Value::String(y)) = (a, b) {
                return x == y;
            }
            false
        }
    }
}

/// Property read with JS `?.`/`.` semantics on primitives (never throws for
/// the data shapes these parsers see; absent → `undefined` marker).
fn get_prop(v: &Value, key: &str) -> Value {
    match v {
        Value::Object(o) => o.get(key).cloned().unwrap_or_else(undef),
        Value::Array(items) => {
            if key == "length" {
                return number(items.len() as f64);
            }
            match array_index(key) {
                Some(i) => items.get(i).cloned().unwrap_or_else(undef),
                None => undef(),
            }
        }
        _ => undef(),
    }
}

/// Canonical JS array index: "0" or digits without leading zeros, < 2^32-1.
fn array_index(key: &str) -> Option<usize> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n >= 4_294_967_295 {
        return None;
    }
    Some(n as usize)
}

fn prop(v: &Value, key: &str) -> Value {
    get_prop(v, key)
}

/// `a?.b?.c` style chain helper: read `key` unless `v` is nullish.
fn opt_prop(v: &Value, key: &str) -> Value {
    if is_nullish(v) {
        undef()
    } else {
        get_prop(v, key)
    }
}

/// First truthy (`||`) value, else `fallback`.
fn or_else<'a>(primary: &'a Value, fallback: &'a Value) -> &'a Value {
    if truthy(primary) { primary } else { fallback }
}

// ————————————————————————————————————————————————————————————————————
// String / number coercion
// ————————————————————————————————————————————————————————————————————

/// JS whitespace (WhiteSpace + LineTerminator) as a UTF-16 unit check.
fn is_js_space(u: u16) -> bool {
    matches!(
        u,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029
            | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

/// `String.prototype.trim` on UTF-16 units.
fn js_trim(units: &[u16]) -> Vec<u16> {
    let mut start = 0;
    let mut end = units.len();
    while start < end && is_js_space(units[start]) {
        start += 1;
    }
    while end > start && is_js_space(units[end - 1]) {
        end -= 1;
    }
    units[start..end].to_vec()
}

/// Lowercase UTF-16 units (per-scalar `toLowerCase`, lone surrogates kept).
fn js_lower_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u) && i + 1 < units.len() && (0xDC00..0xE000).contains(&u) {
            // Valid surrogate pair → scalar char.
            if let Some(c) = char::decode_utf16([u, units[i + 1]])
                .next()
                .and_then(Result::ok)
            {
                for lc in c.to_lowercase() {
                    let mut buf = [0u16; 2];
                    out.extend(lc.encode_utf16(&mut buf).iter().copied());
                }
                i += 2;
                continue;
            }
        }
        if let Some(c) = char::from_u32(u as u32) {
            for lc in c.to_lowercase() {
                let mut buf = [0u16; 2];
                out.extend(lc.encode_utf16(&mut buf).iter().copied());
            }
        } else {
            out.push(u); // lone surrogate: JS toLowerCase is identity
        }
        i += 1;
    }
    out
}

fn js_lower_string(units: &[u16]) -> Vec<u16> {
    js_lower_units(units)
}

/// Case-insensitive substring test (regex `/needle/i` for ASCII needles,
/// approximated with Unicode-aware lowercase on both sides).
fn contains_ci(haystack: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = js_lower_units(haystack);
    let n = js_lower_units(needle);
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w == n.as_slice())
}

/// `/^\d+$/` on a JS string.
fn is_all_digits(units: &[u16]) -> bool {
    !units.is_empty()
        && units
            .iter()
            .all(|u| (b'0' as u16..=b'9' as u16).contains(u))
}

/// JS `Number(str)` for a string's UTF-16 units.
fn js_string_to_number(units: &[u16]) -> f64 {
    let t = js_trim(units);
    if t.is_empty() {
        return 0.0;
    }
    // Work on a best-effort UTF-8 view; non-ASCII digits are not JS digits.
    let s = String::from_utf16(&t).unwrap_or_default();
    if s.is_empty() && !t.is_empty() {
        return f64::NAN;
    }
    let s = s.as_str();
    // JS accepts exactly "Infinity"/"+Infinity"/"-Infinity" — no other case.
    if s == "Infinity" || s == "+Infinity" {
        return f64::INFINITY;
    }
    if s == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    let had_sign = s.starts_with('-') || s.starts_with('+');
    let rest = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    // Hex / binary / octal literals — a leading sign makes them NaN in JS
    // (StrNumericLiteral does not allow signed non-decimal forms).
    if had_sign
        && (rest.starts_with("0x")
            || rest.starts_with("0X")
            || rest.starts_with("0b")
            || rest.starts_with("0B")
            || rest.starts_with("0o")
            || rest.starts_with("0O"))
    {
        return f64::NAN;
    }
    if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u128::from_str_radix(hex, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::INFINITY);
        }
        return f64::NAN;
    }
    if let Some(bin) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
        if !bin.is_empty() && bin.bytes().all(|b| b == b'0' || b == b'1') {
            return u128::from_str_radix(bin, 2)
                .map(|v| v as f64)
                .unwrap_or(f64::INFINITY);
        }
        return f64::NAN;
    }
    if let Some(oct) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
        if !oct.is_empty() && oct.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return u128::from_str_radix(oct, 8)
                .map(|v| v as f64)
                .unwrap_or(f64::INFINITY);
        }
        return f64::NAN;
    }
    // Decimal: [+-]? ( digits [.digits*]? | .digits ) [eE [+-]? digits ]
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let fs = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - fs;
    }
    if int_digits == 0 && frac_digits == 0 {
        return f64::NAN;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        let mut esign = 1i64;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            if bytes[i] == b'-' {
                esign = -1;
            }
            i += 1;
        }
        let es = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == es {
            return f64::NAN;
        }
        // The exponent digits were validated above; Rust's `f64` parse handles
        // e-notation natively, so the exponent value is not needed separately.
        let _ = esign * s[es..i].parse::<i64>().unwrap_or(i64::MAX);
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    fix_decimal_for_rust(s).parse::<f64>().unwrap_or(f64::NAN)
}

/// Make a JS-valid decimal literal palatable to Rust `f64::from_str`
/// (Rust rejects "5." and possibly ".5"-with-exponent edge forms).
fn fix_decimal_for_rust(s: &str) -> String {
    // Insert a 0 after a trailing '.' in the mantissa, and before '.' if the
    // mantissa starts with '.'/'-.'/'+.'.'.
    let (mant, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    };
    let (sign, body) = match mant.strip_prefix('-') {
        Some(r) => ("-", r),
        None => match mant.strip_prefix('+') {
            Some(r) => ("+", r),
            None => ("", mant),
        },
    };
    let mut m = String::with_capacity(body.len() + 2);
    if body.starts_with('.') {
        m.push('0');
    }
    m.push_str(body);
    if m.ends_with('.') {
        m.push('0');
    }
    format!("{sign}{m}{exp}")
}

/// JS `ToNumber`.
fn to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" if v.is_null() => 0.0,
        "boolean" => {
            if v.as_bool() == Some(true) {
                1.0
            } else {
                0.0
            }
        }
        "number" => as_number(v).unwrap_or(f64::NAN),
        "string" => js_string_to_number(&units_of(v).unwrap_or_default()),
        "bigint" => {
            let s = v
                .as_object()
                .and_then(|o| o.get("$bigint"))
                .and_then(Value::as_str)
                .unwrap_or("");
            s.parse::<f64>().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// `Number(x) || fallbackNum` pattern helper: ToNumber then `|| 0`-style.
fn number_or(v: &Value, fallback: f64) -> f64 {
    let n = to_number(v);
    if truthy(&number(n)) { n } else { fallback }
}

/// `Math.max(0, x)` with JS `+0`/`-0` semantics (x already finite).
fn max_zero(x: f64) -> f64 {
    if x < 0.0 || (x == 0.0 && x.is_sign_negative()) {
        0.0
    } else {
        x
    }
}

fn js_max(a: f64, b: f64) -> f64 {
    // JS Math.max: NaN propagates; +0 beats -0.
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == b {
        if a == 0.0 {
            return if a.is_sign_positive() || b.is_sign_positive() {
                0.0
            } else {
                -0.0
            };
        }
        return a;
    }
    if a > b { a } else { b }
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == b {
        if a == 0.0 {
            return if a.is_sign_negative() || b.is_sign_negative() {
                -0.0
            } else {
                0.0
            };
        }
        return a;
    }
    if a < b { a } else { b }
}

fn num_out(n: f64) -> Value {
    number(n)
}

// ————————————————————————————————————————————————————————————————————
// Dates (private mirror of shared.js parseResetTime + Date→ISO)
// ————————————————————————————————————————————————————————————————————

/// `new Date(ms).toISOString()`; `None` where JS throws RangeError
/// (Invalid Date) — callers decide whether that is `null` or an `Err`.
fn date_ms_to_iso(ms: f64) -> Option<String> {
    if !ms.is_finite() {
        return None;
    }
    let t = ms.trunc(); // TimeClip: truncate toward zero
    if t.abs() > 8_640_000_000_000_000.0 {
        return None;
    }
    let days = (t / 86_400_000.0).floor() as i64;
    let rem = t - days as f64 * 86_400_000.0;
    let (y, m, d) = civil_from_days(days);
    let hh = (rem / 3_600_000.0).floor() as i64;
    let rem2 = rem - hh as f64 * 3_600_000.0;
    let mm = (rem2 / 60_000.0).floor() as i64;
    let rem3 = rem2 - mm as f64 * 60_000.0;
    let ss = (rem3 / 1000.0).floor() as i64;
    let milli = (rem3 - ss as f64 * 1000.0).round() as i64;
    let (ss, milli) = if milli == 1000 {
        // rounding carried into the next second — recompute via total ms
        let total = t as i64;
        let days2 = total.div_euclid(86_400_000);
        let rem4 = total.rem_euclid(86_400_000);
        let (y2, m2, d2) = civil_from_days(days2);
        let _ = (y, m, d);
        return Some(format_iso(y2, m2, d2, rem4));
    } else {
        (ss, milli)
    };
    Some(format_iso_parts(y, m, d, hh, mm, ss, milli))
}

fn format_iso(y: i64, m: i64, d: i64, rem_ms: i64) -> String {
    let hh = rem_ms / 3_600_000;
    let mm = (rem_ms % 3_600_000) / 60_000;
    let ss = (rem_ms % 60_000) / 1000;
    let ms = rem_ms % 1000;
    format_iso_parts(y, m, d, hh, mm, ss, ms)
}

fn format_iso_parts(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64, ms: i64) -> String {
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else {
        format!("{:+06}", y)
    };
    format!("{year}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

/// Howard Hinnant's `civil_from_days` (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

/// JS `Date.parse` approximation for the ISO-8601 shapes V8 accepts.
/// Zone-less date-times are treated as UTC (V8 uses local time; the
/// recording/diff environment is expected to be UTC — documented risk).
fn js_date_parse(units: &[u16]) -> Option<f64> {
    let t = js_trim(units);
    if t.is_empty() {
        return None;
    }
    let s = String::from_utf16(&t).ok()?;
    let b = s.as_bytes();
    // YYYY-MM-DD with optional time part.
    if b.len() < 10 {
        return None;
    }
    let _dig = |i: usize| -> Option<i64> {
        if i + 1 < b.len() && b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            Some(((b[i] - b'0') * 10 + (b[i + 1] - b'0')) as i64)
        } else {
            None
        }
    };
    let year: i64 = {
        // 4+ digit year
        let mut i = 0;
        let mut sign = 1i64;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            if b[i] == b'-' {
                sign = -1;
            }
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i - start < 4 {
            return None;
        }
        sign * s[start..i].parse::<i64>().ok()?
    };
    if b.get(4 + if s.starts_with('-') { 1 } else { 0 }) != Some(&b'-') {
        // year length may exceed 4; find the '-' after the digits instead.
    }
    // Locate the first '-' after the year digits.
    let year_end = s
        .char_indices()
        .find(|(_, c)| *c == '-')
        .map(|(i, _)| i)
        .unwrap_or(0);
    if year_end == 0 {
        return None;
    }
    let rest = &s[year_end..];
    // rest must start "-MM-DD" optionally followed by [T| ]time.
    let rb = rest.as_bytes();
    if rb.len() < 6 || rb[0] != b'-' || rb[3] != b'-' {
        return None;
    }
    let month = dig_at(rb, 1)?;
    let day = dig_at(rb, 4)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days-from-civil for validation + ms.
    let y2 = if month <= 2 { year - 1 } else { year };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut ms = days as f64 * 86_400_000.0;

    let time_part = &rest[6..];
    if time_part.is_empty() {
        // Date-only → UTC midnight.
        return Some(ms);
    }
    let sep = time_part.as_bytes()[0];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let tp = &time_part[1..];
    let tb = tp.as_bytes();
    // HH:mm[:ss[.fff]]
    let hh = parse_ndig(tb, 0, 2)?;
    if tb.get(2) != Some(&b':') {
        return None;
    }
    let mm = parse_ndig(tb, 3, 2)?;
    let mut pos = 5;
    let mut ss = 0i64;
    let mut frac_ms = 0i64;
    if tb.get(pos) == Some(&b':') {
        ss = parse_ndig(tb, pos + 1, 2)?;
        pos += 3;
        if tb.get(pos) == Some(&b'.') {
            pos += 1;
            let fs = pos;
            while pos < tb.len() && tb[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos == fs {
                return None;
            }
            let digits = &tp[fs..pos];
            let mut ms3 = digits[..digits.len().min(3)].to_string();
            while ms3.len() < 3 {
                ms3.push('0');
            }
            frac_ms = ms3.parse::<i64>().ok()?;
        }
    }
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    ms += (hh * 3_600_000 + mm * 60_000 + ss * 1000 + frac_ms) as f64;
    // Zone: Z | ±HH[:MM|MM]
    if pos < tb.len() {
        match tb[pos] {
            b'Z' | b'z' => {
                if pos + 1 != tb.len() {
                    return None;
                }
            }
            b'+' | b'-' => {
                let sign = if tb[pos] == b'-' { -1i64 } else { 1i64 };
                let mut p = pos + 1;
                let oh = parse_ndig(tb, p, 2)?;
                p += 2;
                let mut om = 0i64;
                if tb.get(p) == Some(&b':') {
                    p += 1;
                    om = parse_ndig(tb, p, 2)?;
                    p += 2;
                } else if p + 1 < tb.len() && tb[p].is_ascii_digit() && tb[p + 1].is_ascii_digit() {
                    om = parse_ndig(tb, p, 2)?;
                    p += 2;
                }
                if oh > 23 || om > 59 || p != tb.len() {
                    return None;
                }
                ms -= (sign * (oh * 3_600_000 + om * 60_000)) as f64;
            }
            _ => return None,
        }
    }
    Some(ms)
}

fn dig_at(b: &[u8], i: usize) -> Option<i64> {
    if i + 1 < b.len() && b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
        Some(((b[i] - b'0') * 10 + (b[i + 1] - b'0')) as i64)
    } else {
        None
    }
}

fn parse_ndig(b: &[u8], i: usize, n: usize) -> Option<i64> {
    if i + n > b.len() {
        return None;
    }
    let mut v = 0i64;
    for k in 0..n {
        if !b[i + k].is_ascii_digit() {
            return None;
        }
        v = v * 10 + (b[i + k] - b'0') as i64;
    }
    Some(v)
}

/// Marker check for single-key objects.
fn marker<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    v.as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get(key))
}

/// Private mirror of `shared.js parseResetTime` (console.warn dropped).
/// Returns `Value::Null` or a `Value::String` ISO timestamp.
fn parse_reset_time(v: &Value) -> Value {
    if !truthy(v) {
        return Value::Null;
    }
    // instanceof Date → $date marker ("Invalid" or ISO string).
    if let Some(d) = marker(v, "$date") {
        if let Some(s) = d.as_str() {
            if s == "Invalid" {
                return Value::Null; // toISOString threw → catch → null
            }
            return Value::String(s.to_string());
        }
        return Value::Null;
    }
    match js_typeof(v) {
        "number" => {
            let n = as_number(v).unwrap_or(f64::NAN);
            let ms = if n < 1e12 { n * 1000.0 } else { n };
            match date_ms_to_iso(ms) {
                Some(s) => Value::String(s),
                None => Value::Null,
            }
        }
        "string" => {
            let units = units_of(v).unwrap_or_default();
            if is_all_digits(&units) {
                let n = to_number(v);
                let ms = if n < 1e12 { n * 1000.0 } else { n };
                return match date_ms_to_iso(ms) {
                    Some(s) => Value::String(s),
                    None => Value::Null,
                };
            }
            match js_date_parse(&units).and_then(date_ms_to_iso) {
                Some(s) => Value::String(s),
                None => Value::Null,
            }
        }
        _ => Value::Null,
    }
}

/// `parseResetTime(...) || fallback` chains used across providers.
fn parse_reset_time_or(v: &Value, fallback: &Value) -> Value {
    let r = parse_reset_time(v);
    if truthy(&r) { r } else { fallback.clone() }
}

// ————————————————————————————————————————————————————————————————————
// Ported exports
// ————————————————————————————————————————————————————————————————————

/// `PROVIDERS[id]?.usage || {}` — snapshot of `transport.usage` per provider
/// id, taken from `open-sse/providers/index.js` at port time (the registry
/// `usage` blocks are static config; `buildTransport` passes them through).
static PROVIDER_USAGE_JSON: &str = r#"{
 "antigravity": {"quotaApiUrl":"https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels","quotaSummaryApiUrl":"https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary","loadProjectApiUrl":"https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist","tokenUrl":"https://oauth2.googleapis.com/token"},
 "claude": {"oauthUrl":"https://api.anthropic.com/api/oauth/usage","orgUrl":"https://api.anthropic.com/v1/organizations/{org_id}/usage","settingsUrl":"https://api.anthropic.com/v1/settings","profileUrl":"https://api.anthropic.com/api/oauth/profile","resetUrl":"https://api.anthropic.com/api/organizations/{org_id}/reset_rate_limits"},
 "clinepass": {"url":"https://api.cline.bot/api/v1/users/me/plan/usage-limits"},
 "codebuddy-cn": {"url":"https://copilot.tencent.com/v2/billing/meter/get-user-resource"},
 "codex": {"url":"https://chatgpt.com/backend-api/wham/usage","resetCreditsUrl":"https://chatgpt.com/backend-api/wham/rate-limit-reset-credits","resetCreditsConsumeUrl":"https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume"},
 "cursor": {"url":"https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage","planInfoUrl":"https://api2.cursor.sh/aiserver.v1.DashboardService/GetPlanInfo","authUsageUrl":"https://api2.cursor.sh/auth/usage"},
 "gemini-cli": {"quotaUrl":"https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota","loadCodeAssistUrl":"https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"},
 "github": {"url":"https://api.github.com/copilot_internal/user"},
 "glm-cn": {"url":"https://open.bigmodel.cn/api/monitor/usage/quota/limit"},
 "glm": {"url":"https://api.z.ai/api/monitor/usage/quota/limit"},
 "grok-cli": {"url":"https://cli-chat-proxy.grok.com/v1/billing?format=credits","userUrl":"https://cli-chat-proxy.grok.com/v1/user?include=subscription"},
 "groq": {"url":"https://api.groq.com/openai/v1/models"},
 "kiro": {"cwHost":"https://codewhisperer.us-east-1.amazonaws.com","qHost":"https://q.us-east-1.amazonaws.com","limitsPath":"/getUsageLimits"},
 "minimax-cn": {"urls":["https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains","https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains"]},
 "minimax": {"urls":["https://www.minimax.io/v1/token_plan/remains","https://api.minimax.io/v1/api/openplatform/coding_plan/remains"]},
 "qoder-cn": {"url":"https://openapi.qoder.com.cn/api/v2/quota/usage"},
 "opencode-go": {"url":"https://opencode.ai/inference/go/v1/usage"},
 "opencode-zen": {"url":"https://opencode.ai/zen/v1/usage"},
 "qoder": {"url":"https://openapi.qoder.sh/api/v2/quota/usage"},
 "vercel-ai-gateway": {"url":"https://ai-gateway.vercel.sh/v1/credits"},
 "codebuddy-intl": {"url":"https://www.codebuddy.ai/v2/billing/meter/get-user-resource"},
 "zed": {"url":"https://cloud.zed.dev/client/users/me"},
 "synthetic": {"url":"https://api.synthetic.new/v2/quotas"}
}"#;

fn provider_usage_table() -> &'static Value {
    static TABLE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| serde_json::from_str(PROVIDER_USAGE_JSON).unwrap_or(Value::Null))
}

/// Port of `parseWeeklyQuotaSummary` (`open-sse/services/usage/antigravity-weekly.js:56`).
pub fn parse_weekly_quota_summary(
    data: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let data = data.unwrap_or_else(undef);
    if !truthy(&data) || js_typeof(&data) != "object" {
        return Ok(json!({}));
    }
    let groups_v = prop(&data, "groups");
    let groups = if matches!(groups_v, Value::Array(_)) {
        groups_v
    } else {
        let qs = opt_prop(&data, "quotaSummary");
        let g2 = opt_prop(&qs, "groups");
        if matches!(g2, Value::Array(_)) {
            g2
        } else {
            return Ok(json!({}));
        }
    };
    let Value::Array(groups) = groups else {
        return Ok(json!({})); // INFALLIBLE: matched above
    };

    // GROUP_CONFIGS order matters (argon before gemini before claude|gpt).
    // Each entry: (weekly_key, weekly_name, session_key, session_name, pattern).
    // pattern 0 = /argon/i, 1 = /gemini/i, 2 = /claude|gpt/i.
    struct GroupConfig {
        weekly_key: &'static str,
        weekly_name: &'static str,
        session_key: &'static str,
        session_name: &'static str,
        pattern: u8,
    }
    const CONFIGS: &[GroupConfig] = &[
        GroupConfig {
            weekly_key: "gemini_argon_weekly",
            weekly_name: "Gemini 4 Argon (Weekly)",
            session_key: "gemini_argon_session",
            session_name: "Gemini 4 Argon (5h)",
            pattern: 0,
        },
        GroupConfig {
            weekly_key: "gemini_weekly",
            weekly_name: "Gemini (Weekly)",
            session_key: "gemini_session",
            session_name: "Gemini (5h)",
            pattern: 1,
        },
        GroupConfig {
            weekly_key: "claude_gpt_weekly",
            weekly_name: "Claude & GPT (Weekly)",
            session_key: "claude_gpt_session",
            session_name: "Claude & GPT (5h)",
            pattern: 2,
        },
    ];
    fn needle(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    let mut result = Map::new();
    for group in &groups {
        if !truthy(group) || js_typeof(group) != "object" {
            continue;
        }
        let display_name_v = prop(group, "displayName");
        let display_name = to_string_units(or_else(&display_name_v, &Value::String(String::new())));

        let buckets_v = prop(group, "buckets");
        let Value::Array(buckets) = buckets_v else {
            continue;
        };
        for bucket in &buckets {
            if !truthy(bucket) || js_typeof(bucket) != "object" {
                continue;
            }
            // String(bucket.window || "").toLowerCase()
            let window_raw = prop(bucket, "window");
            let window_str = to_string_units(or_else(&window_raw, &Value::String(String::new())));
            let window_type = js_lower_units(&window_str);
            // `${bucket.bucketId || ""} ${bucket.displayName || ""}`.toLowerCase()
            let bucket_text_v = {
                let b1 = prop(bucket, "bucketId");
                let b2 = prop(bucket, "displayName");
                let empty = Value::String(String::new());
                let s1 = to_string_units(or_else(&b1, &empty));
                let s2 = to_string_units(or_else(&b2, &empty));
                let mut u = s1;
                u.push(b' ' as u16);
                u.extend(s2);
                js_lower_units(&u)
            };
            let window_type_str = String::from_utf16_lossy(&window_type);
            let is_weekly = window_type_str == "weekly" || contains_units(&bucket_text_v, "weekly");
            let is_session = window_type_str == "5h"
                || contains_units(&bucket_text_v, "five hour")
                || contains_units(&bucket_text_v, "5h")
                || contains_units(&bucket_text_v, "daily")
                || window_type_str == "daily";
            if !is_weekly && !is_session {
                continue;
            }
            let disabled_v = prop(bucket, "disabled");
            let disabled_true = strict_eq(&disabled_v, &Value::Bool(true));
            if disabled_true && is_weekly {
                continue;
            }
            let rf_v = if disabled_true {
                num_out(0.0)
            } else {
                num_out(to_number(&prop(bucket, "remainingFraction")))
            };
            let remaining_fraction = as_number(&rf_v).unwrap_or(f64::NAN);
            if !remaining_fraction.is_finite() {
                continue;
            }

            // First GROUP_CONFIGS pattern matching displayName wins for this bucket.
            for cfg in CONFIGS {
                let matched = match cfg.pattern {
                    0 => contains_ci(&display_name, &needle("argon")),
                    1 => contains_ci(&display_name, &needle("gemini")),
                    _ => {
                        contains_ci(&display_name, &needle("claude"))
                            || contains_ci(&display_name, &needle("gpt"))
                    }
                };
                if !matched {
                    continue;
                }
                let (key, disp_name) = if is_weekly {
                    (cfg.weekly_key, cfg.weekly_name)
                } else {
                    (cfg.session_key, cfg.session_name)
                };
                if result.contains_key(key) {
                    break;
                }
                let total = 1000.0;
                let remaining = math_round(total * remaining_fraction);
                let used = js_max(0.0, total - remaining);
                let reset_at = parse_reset_time(&prop(bucket, "resetTime"));
                let mut entry = Map::new();
                entry.insert("used".into(), num_out(used));
                entry.insert("total".into(), num_out(total));
                entry.insert("resetAt".into(), reset_at);
                entry.insert(
                    "remainingPercentage".into(),
                    num_out(remaining_fraction * 100.0),
                );
                entry.insert("unlimited".into(), Value::Bool(false));
                entry.insert("displayName".into(), Value::String(disp_name.to_string()));
                result.insert(key.to_string(), Value::Object(entry));
                break;
            }
        }
    }
    Ok(Value::Object(result))
}

fn contains_units(haystack: &[u16], needle_ascii: &str) -> bool {
    let n: Vec<u16> = needle_ascii.encode_utf16().collect();
    haystack.windows(n.len()).any(|w| w == n.as_slice())
}

/// Port of `parseClaudeResetGrants` (`open-sse/services/usage/claude.js:158`).
pub fn parse_claude_reset_grants(block: serde_json::Value) -> Result<serde_json::Value, String> {
    let eligible = opt_prop(&block, "eligible");
    if !truthy(&eligible) {
        return Ok(Value::Null);
    }
    let grants_v = prop(&block, "grants");
    let Value::Array(all_grants) = grants_v else {
        return Ok(Value::Null);
    };

    let usable = |g: &Value| -> bool {
        let id = opt_prop(g, "id");
        if !truthy(&id) {
            return false;
        }
        let paused = prop(g, "paused");
        if truthy(&paused) {
            return false;
        }
        to_number(&prop(g, "resets_left")) > 0.0
    };
    let filtered: Vec<&Value> = all_grants.iter().filter(|g| usable(g)).collect();

    let next_grant_id = prop(&block, "next_grant_id");
    let mut next: Option<&Value> = filtered
        .iter()
        .find(|g| strict_eq(&prop(g, "id"), &next_grant_id))
        .copied();
    if next.is_none() {
        next = filtered.first().copied();
    }

    let mut available = 0.0f64;
    for g in &filtered {
        available += to_number(&prop(g, "resets_left"));
    }

    let empty = Value::Null;
    let next_id = next.map(|g| prop(g, "id")).unwrap_or_else(undef);
    let next_ends = next.map(|g| prop(g, "ends_at")).unwrap_or_else(undef);
    let next_clears = next.map(|g| prop(g, "clears")).unwrap_or_else(undef);
    let next_clears = or_else(&next_clears, &Value::Array(vec![])).clone();

    let mut grants_out = Vec::new();
    for g in &all_grants {
        let id = opt_prop(g, "id");
        if !truthy(&id) {
            continue;
        }
        let label_v = prop(g, "label");
        let label = or_else(&label_v, &Value::String(String::new())).clone();
        let clears_v = prop(g, "clears");
        let clears = if matches!(clears_v, Value::Array(_)) {
            clears_v
        } else {
            Value::Array(vec![])
        };
        let rl = number_or(&prop(g, "resets_left"), 0.0);
        let rt = number_or(&prop(g, "resets_total"), 0.0);
        let starts = prop(g, "starts_at");
        let ends = prop(g, "ends_at");
        let mut m = Map::new();
        m.insert("id".into(), prop(g, "id"));
        m.insert("label".into(), label.clone());
        m.insert("resetsLeft".into(), num_out(rl));
        m.insert("resetsTotal".into(), num_out(rt));
        m.insert(
            "startsAt".into(),
            if is_nullish(&starts) || !truthy(&starts) {
                Value::Null
            } else {
                starts
            },
        );
        m.insert(
            "endsAt".into(),
            if is_nullish(&ends) || !truthy(&ends) {
                Value::Null
            } else {
                ends
            },
        );
        m.insert("clears".into(), clears);
        m.insert(
            "paused".into(),
            Value::Bool(strict_eq(&prop(g, "paused"), &Value::Bool(true))),
        );
        m.insert(
            "usableNow".into(),
            Value::Bool(strict_eq(&prop(g, "usable_now"), &Value::Bool(true))),
        );
        m.insert(
            "useRequiresLimit".into(),
            Value::Bool(!strict_eq(
                &prop(g, "use_requires_limit"),
                &Value::Bool(false),
            )),
        );
        grants_out.push(Value::Object(m));
    }

    let mut out = Map::new();
    out.insert("availableCount".into(), num_out(available));
    out.insert(
        "nextGrantId".into(),
        if truthy(&next_id) {
            next_id
        } else {
            Value::Null
        },
    );
    out.insert(
        "expiresAt".into(),
        if truthy(&next_ends) {
            next_ends
        } else {
            Value::Null
        },
    );
    out.insert("clears".into(), next_clears.clone());
    let cd = prop(&block, "cooldown_until");
    out.insert(
        "cooldownUntil".into(),
        if truthy(&cd) { cd } else { Value::Null },
    );
    let wr = prop(&block, "weekly_resets_at");
    out.insert(
        "weeklyResetsAt".into(),
        if truthy(&wr) { wr } else { Value::Null },
    );
    out.insert("grants".into(), Value::Array(grants_out));
    let _ = empty;
    Ok(Value::Object(out))
}

/// Port of `parseGlmQuotaResponse` (`open-sse/services/usage/glm.js:19`).
pub fn parse_glm_quota_response(json_in: serde_json::Value) -> Result<serde_json::Value, String> {
    let data_v = opt_prop(&json_in, "data");
    let data = if truthy(&data_v) && js_typeof(&data_v) == "object" {
        data_v
    } else {
        json!({})
    };
    let limits_v = prop(&data, "limits");
    let limits = match limits_v {
        Value::Array(a) => a,
        _ => vec![],
    };

    let mut quotas = Map::new();
    for limit in &limits {
        if !truthy(limit) {
            continue;
        }
        let t = prop(limit, "type");
        let is_tokens = strict_eq(&t, &Value::String("TOKENS_LIMIT".into()));
        let is_credit = strict_eq(&t, &Value::String("CREDIT_LIMIT".into()));
        if !is_tokens && !is_credit {
            continue;
        }
        let used_percent = number_or(&prop(limit, "percentage"), 0.0);
        let reset_ms = number_or(&prop(limit, "nextResetTime"), 0.0);
        let remaining = js_max(0.0, 100.0 - used_percent);

        let key = {
            let unit_v = prop(limit, "unit");
            let unit_num = as_number(&unit_v);
            let number_v = prop(limit, "number");
            let num_str = to_string_value(&number_v);
            let num_units = units_of(&num_str).unwrap_or_default();
            let num_str = String::from_utf16_lossy(&num_units);
            if unit_num == Some(3.0) {
                format!("Session ({num_str}h)")
            } else if unit_num == Some(6.0) {
                "Weekly (7d)".to_string()
            } else if is_tokens {
                "Tokens".to_string()
            } else {
                format!("Limit ({num_str})")
            }
        };

        let reset_at = if reset_ms > 0.0 {
            // `new Date(resetMs).toISOString()` — throws RangeError when invalid.
            let ms = reset_ms.trunc();
            match date_ms_to_iso(ms) {
                Some(s) => Value::String(s),
                None => return Err("RangeError: Invalid time value".into()),
            }
        } else {
            Value::Null
        };

        let mut q = Map::new();
        q.insert("used".into(), num_out(used_percent));
        q.insert("total".into(), num_out(100.0));
        q.insert("remaining".into(), num_out(remaining));
        q.insert("remainingPercentage".into(), num_out(remaining));
        q.insert("resetAt".into(), reset_at);
        q.insert("unlimited".into(), Value::Bool(false));
        quotas.insert(key, Value::Object(q));
    }

    let level_v = prop(&data, "level");
    let level_raw = if js_typeof(&level_v) == "string" {
        units_of(&level_v).unwrap_or_default()
    } else {
        vec![]
    };
    let plan = if level_raw.is_empty() {
        "Unknown".to_string()
    } else {
        // charAt(0).toUpperCase() + slice(1).toLowerCase() on UTF-16 units.
        let mut out = Vec::new();
        // first unit uppercase
        let u0 = level_raw[0];
        if let Some(c) = char::from_u32(u0 as u32) {
            for cu in c.to_uppercase() {
                let mut buf = [0u16; 2];
                out.extend(cu.encode_utf16(&mut buf).iter().copied());
            }
        } else {
            out.push(u0);
        }
        out.extend(js_lower_units(&level_raw[1..]));
        String::from_utf16_lossy(&out)
    };

    let mut out = Map::new();
    out.insert("plan".into(), Value::String(plan));
    out.insert("quotas".into(), Value::Object(quotas));
    Ok(Value::Object(out))
}

/// `toFiniteNumber` core returning a raw f64 (used by internal helpers).
fn to_finite_f64(v: &Value, fallback: f64) -> f64 {
    if js_typeof(v) == "number" {
        let n = as_number(v).unwrap_or(f64::NAN);
        if n.is_finite() {
            return n;
        }
        return fallback;
    }
    if js_typeof(v) == "string" {
        let units = units_of(v).unwrap_or_default();
        if !js_trim(&units).is_empty() {
            let n = js_string_to_number(&units);
            if n.is_finite() {
                return n;
            }
        }
    }
    fallback
}

/// Port of `parseGrokCliBilling` (`open-sse/services/usage/grok-cli.js:141`).
pub fn parse_grok_cli_billing(
    billing: serde_json::Value,
    user: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let user = user.unwrap_or_else(|| Value::Null);
    let root = if truthy(&billing) && js_typeof(&billing) == "object" {
        billing
    } else {
        json!({})
    };
    let config_in = prop(&root, "config");
    let config = if truthy(&config_in)
        && js_typeof(&config_in) == "object"
        && !matches!(config_in, Value::Array(_))
    {
        config_in
    } else {
        root.clone()
    };

    // periodEnd: first truthy parseResetTime across the candidate chain.
    let null_v = Value::Null;
    let reset_candidates: Vec<Value> = vec![
        prop(&config, "billingPeriodEnd"),
        prop(&config, "billing_period_end"),
        opt_prop(&prop(&config, "currentPeriod"), "end"),
        {
            let a = prop(&config, "resetAt");
            let b = prop(&config, "resetsAt");
            let c = prop(&config, "periodEnd");
            let _e = Value::String(String::new());
            let first = or_else(&a, &b);
            or_else(first, &c).clone()
        },
        prop(&root, "billingPeriodEnd"),
        prop(&root, "billing_period_end"),
        {
            let a = prop(&root, "resetAt");
            let b = prop(&root, "resetsAt");
            let c = prop(&root, "periodEnd");
            let first = or_else(&a, &b);
            or_else(first, &c).clone()
        },
    ];
    let mut period_end = Value::Null;
    for cand in &reset_candidates {
        let r = parse_reset_time(cand);
        if truthy(&r) {
            period_end = r;
            break;
        }
    }
    let _ = null_v;
    let empty_str = Value::String(String::new());

    let mut quotas = Map::new();

    // unwrapVal helper: {val:n} unwrap, ?? fallback, ToNumber.
    fn unwrap_val(v: &Value, fallback: f64) -> f64 {
        if is_nullish(v) {
            return fallback;
        }
        if js_typeof(v) == "object"
            && !matches!(v, Value::Array(_))
            && v.as_object().is_some_and(|o| o.contains_key("val"))
        {
            return to_finite_f64(&prop(v, "val"), fallback);
        }
        to_finite_f64(v, fallback)
    }

    fn subscription_tier(user: &Value, config: &Value) -> String {
        let candidates = [
            opt_prop(user, "subscriptionTier"),
            opt_prop(user, "subscription_tier"),
            opt_prop(&opt_prop(user, "subscription"), "tier"),
            opt_prop(config, "subscriptionTier"),
            opt_prop(config, "subscription_tier"),
        ];
        let mut raw: Option<&Value> = None;
        for c in &candidates {
            if !is_nullish(c) {
                raw = Some(c);
                break;
            }
        }
        match raw {
            Some(r) if js_typeof(r) == "string" => {
                let t = js_trim(&units_of(r).unwrap_or_default());
                String::from_utf16_lossy(&t)
            }
            _ => String::new(),
        }
    }

    fn resolve_plan(user: &Value, config: &Value) -> Value {
        let tier = subscription_tier(user, config);
        if !tier.is_empty() {
            // tier.replace(/[_-]+/g," ").replace(/\b\w/g, c=>c.toUpperCase())
            // \w is ASCII-only, so word chars are single UTF-16 units and
            // toUpperCase is a single-unit ASCII fold.
            let mut units: Vec<u16> = Vec::with_capacity(tier.len() + 4);
            let mut i = 0;
            let src: Vec<u16> = tier.encode_utf16().collect();
            while i < src.len() {
                if src[i] == b'_' as u16 || src[i] == b'-' as u16 {
                    while i < src.len() && (src[i] == b'_' as u16 || src[i] == b'-' as u16) {
                        i += 1;
                    }
                    units.push(b' ' as u16);
                } else {
                    units.push(src[i]);
                    i += 1;
                }
            }
            let is_word =
                |u: u16| (u <= 0x7F && (u as u8).is_ascii_alphanumeric()) || u == b'_' as u16;
            for j in 0..units.len() {
                if is_word(units[j]) && (j == 0 || !is_word(units[j - 1])) {
                    units[j] = (units[j] as u8).to_ascii_uppercase() as u16;
                }
            }
            return utf16_string(&units);
        }
        if strict_eq(&prop(user, "hasGrokCodeAccess"), &Value::Bool(true)) {
            return Value::String("Grok Code".into());
        }
        if strict_eq(&prop(config, "isUnifiedBillingUser"), &Value::Bool(true)) {
            return Value::String("Grok Build".into());
        }
        Value::String("Grok Build".into())
    }

    fn make_quota_grok(used: f64, total: f64, reset_at: &Value, unlimited: bool) -> Value {
        // toFiniteNumber(f64, 0): non-finite → 0.
        let fin = |x: f64| if x.is_finite() { x } else { 0.0 };
        let safe_total = max_zero(fin(total));
        let safe_used = max_zero(fin(used));
        let reset = if truthy(reset_at) {
            reset_at.clone()
        } else {
            Value::Null
        };
        if unlimited || safe_total == 0.0 {
            let mut m = Map::new();
            m.insert("used".into(), num_out(safe_used));
            m.insert("total".into(), num_out(0.0));
            m.insert(
                "remainingPercentage".into(),
                num_out(if unlimited { 100.0 } else { 0.0 }),
            );
            m.insert("resetAt".into(), reset);
            m.insert("unlimited".into(), Value::Bool(true));
            return Value::Object(m);
        }
        let remaining = js_max(0.0, safe_total - safe_used);
        let remaining_percentage = (remaining / safe_total) * 100.0;
        let mut m = Map::new();
        m.insert("used".into(), num_out(safe_used));
        m.insert("total".into(), num_out(safe_total));
        m.insert("remainingPercentage".into(), num_out(remaining_percentage));
        m.insert("resetAt".into(), reset);
        m.insert("unlimited".into(), Value::Bool(false));
        Value::Object(m)
    }

    // — main body —
    let tier = subscription_tier(&user, &config);
    let tier_lower = js_lower_string(&tier.encode_utf16().collect::<Vec<_>>());
    let tier_lower_s = String::from_utf16_lossy(&tier_lower);
    let subscription_access = !tier.is_empty()
        && !(tier_lower_s == "free" || tier_lower_s == "none" || tier_lower_s == "null");

    fn nc<'a>(a: &'a Value, b: &'a Value, c: &'a Value, d: &'a Value) -> &'a Value {
        // `a ?? b ?? c ?? d` — first non-nullish; caller passes real values.
        for v in [a, b, c, d] {
            if !is_nullish(v) {
                return v;
            }
        }
        d
    }

    let monthly_limit = unwrap_val(
        nc(
            &opt_prop(&config, "monthlyLimit"),
            &opt_prop(&config, "monthly_limit"),
            &opt_prop(&root, "monthlyLimit"),
            &opt_prop(&root, "monthly_limit"),
        ),
        f64::NAN,
    );
    let included_used = unwrap_val(
        nc(
            &opt_prop(&config, "includedUsed"),
            &opt_prop(&config, "included_used"),
            &opt_prop(&root, "includedUsed"),
            &opt_prop(&root, "included_used"),
        ),
        f64::NAN,
    );
    let total_used = unwrap_val(
        nc(
            &opt_prop(&config, "totalUsed"),
            &opt_prop(&config, "total_used"),
            &opt_prop(&root, "totalUsed"),
            &opt_prop(&root, "total_used"),
        ),
        f64::NAN,
    );
    if monthly_limit.is_finite() && monthly_limit > 0.0 {
        let used = if included_used.is_finite() {
            included_used
        } else if total_used.is_finite() {
            total_used
        } else {
            0.0
        };
        quotas.insert(
            "Monthly included".into(),
            make_quota_grok(used, monthly_limit, &period_end, false),
        );
    }

    let on_demand_cap = unwrap_val(
        nc(
            &opt_prop(&config, "onDemandCap"),
            &opt_prop(&root, "onDemandCap"),
            &empty_str,
            &empty_str,
        ),
        f64::NAN,
    );
    let on_demand_used = unwrap_val(
        nc(
            &opt_prop(&config, "onDemandUsed"),
            &opt_prop(&root, "onDemandUsed"),
            &empty_str,
            &empty_str,
        ),
        f64::NAN,
    );
    if on_demand_cap.is_finite() && on_demand_cap > 0.0 {
        let used = if on_demand_used.is_finite() {
            js_max(0.0, on_demand_used)
        } else {
            0.0
        };
        quotas.insert(
            "On-demand".into(),
            make_quota_grok(used, on_demand_cap, &period_end, false),
        );
    } else if !subscription_access
        && on_demand_cap.is_finite()
        && on_demand_cap == 0.0
        && on_demand_used.is_finite()
    {
        let mut m = Map::new();
        m.insert("used".into(), num_out(1.0));
        m.insert("total".into(), num_out(1.0));
        m.insert("remainingPercentage".into(), num_out(0.0));
        m.insert("resetAt".into(), period_end.clone());
        m.insert("unlimited".into(), Value::Bool(false));
        quotas.insert("On-demand".into(), Value::Object(m));
    }

    let prepaid = unwrap_val(
        nc(
            &opt_prop(&config, "prepaidBalance"),
            &opt_prop(&root, "prepaidBalance"),
            &empty_str,
            &empty_str,
        ),
        f64::NAN,
    );
    if prepaid.is_finite() && prepaid > 0.0 {
        let mut m = Map::new();
        m.insert("used".into(), num_out(0.0));
        m.insert("total".into(), num_out(prepaid));
        m.insert("remainingPercentage".into(), num_out(100.0));
        m.insert("resetAt".into(), Value::Null);
        m.insert("unlimited".into(), Value::Bool(false));
        quotas.insert("Prepaid".into(), Value::Object(m));
    }

    let used_pct = unwrap_val(
        nc(
            &opt_prop(&config, "creditUsagePercent"),
            &opt_prop(&config, "credit_usage_percent"),
            &opt_prop(&root, "creditUsagePercent"),
            &empty_str,
        ),
        f64::NAN,
    );
    if used_pct.is_finite() && used_pct >= 0.0 {
        quotas.insert(
            "Weekly SuperGrok".into(),
            make_quota_grok(
                js_max(0.0, js_min(100.0, used_pct)),
                100.0,
                &period_end,
                false,
            ),
        );
    }

    // credit bags
    let bags_v = [
        prop(&root, "credits"),
        prop(&root, "creditBalance"),
        prop(&root, "usage"),
        prop(&config, "credits"),
        prop(&config, "includedCredits"),
        prop(&config, "subscriptionCredits"),
    ];
    for bag in &bags_v {
        if !truthy(bag) || js_typeof(bag) != "object" || matches!(bag, Value::Array(_)) {
            continue;
        }
        let total = unwrap_val(
            nc(
                &opt_prop(bag, "total"),
                &opt_prop(bag, "limit"),
                &opt_prop(bag, "cap"),
                &opt_prop(bag, "allocation"),
            ),
            f64::NAN,
        );
        // note: JS chain is total ?? limit ?? cap ?? allocation ?? amount
        let total = if [
            opt_prop(bag, "total"),
            opt_prop(bag, "limit"),
            opt_prop(bag, "cap"),
            opt_prop(bag, "allocation"),
        ]
        .iter()
        .all(is_nullish)
        {
            unwrap_val(&opt_prop(bag, "amount"), f64::NAN)
        } else {
            total
        };
        let used = unwrap_val(
            nc(
                &opt_prop(bag, "used"),
                &opt_prop(bag, "spent"),
                &opt_prop(bag, "consumed"),
                &empty_str,
            ),
            f64::NAN,
        );
        let remaining = unwrap_val(
            nc(
                &opt_prop(bag, "remaining"),
                &opt_prop(bag, "balance"),
                &opt_prop(bag, "left"),
                &empty_str,
            ),
            f64::NAN,
        );
        if total.is_finite() && total > 0.0 {
            let resolved_used = if used.is_finite() {
                used
            } else if remaining.is_finite() {
                js_max(0.0, total - remaining)
            } else {
                0.0
            };
            if !quotas.contains_key("Credits") {
                let reset_chain = {
                    let a = prop(bag, "resetAt");
                    let b = prop(bag, "resetsAt");
                    let c = prop(bag, "end");
                    let first = or_else(&a, &b);
                    or_else(first, &c).clone()
                };
                let reset_at = parse_reset_time_or(&reset_chain, &period_end);
                quotas.insert(
                    "Credits".into(),
                    make_quota_grok(resolved_used, total, &reset_at, false),
                );
            }
        } else if remaining.is_finite() && remaining >= 0.0 && !quotas.contains_key("Credits") {
            let mut m = Map::new();
            m.insert("used".into(), num_out(0.0));
            m.insert(
                "total".into(),
                num_out(if remaining > 0.0 { remaining } else { 1.0 }),
            );
            m.insert(
                "remainingPercentage".into(),
                num_out(if remaining > 0.0 { 100.0 } else { 0.0 }),
            );
            m.insert("resetAt".into(), period_end.clone());
            m.insert("unlimited".into(), Value::Bool(false));
            quotas.insert("Credits".into(), Value::Object(m));
        }
    }

    // exhausted
    let mut exhausted = false;
    if !quotas.is_empty() {
        exhausted = quotas.values().all(|q| {
            let unl = prop(q, "unlimited");
            let not_unlimited = !strict_eq(&unl, &Value::Bool(true));
            let rp = opt_prop(q, "remainingPercentage");
            let rp = if is_nullish(&rp) { num_out(100.0) } else { rp };
            let rp_num = as_number(&rp).unwrap_or(f64::NAN);
            not_unlimited && rp_num <= 0.0
        });
    }

    let mut out = Map::new();
    out.insert("plan".into(), resolve_plan(&user, &config));
    out.insert("quotas".into(), Value::Object(quotas));
    out.insert("periodEnd".into(), period_end);
    out.insert("exhausted".into(), Value::Bool(exhausted));
    out.insert(
        "subscriptionAccess".into(),
        Value::Bool(subscription_access),
    );
    out.insert("rawConfig".into(), config);
    Ok(Value::Object(out))
}

// ——— grokCliQuotaFrame.js — gRPC-web frame + protobuf decoder ———

const WIRE_VARINT: u8 = 0;
const WIRE_FIXED64: u8 = 1;
const WIRE_LEN: u8 = 2;
const WIRE_FIXED32: u8 = 5;
const TRAILER_FLAG: u8 = 0x80;

/// Extract `Buffer` bytes from a `$buffer` wire marker.
fn buffer_bytes(v: &Value) -> Option<Vec<u8>> {
    let arr = marker(v, "$buffer")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for b in arr {
        out.push(u8::try_from(b.as_u64()?).ok()?);
    }
    Some(out)
}

struct Field {
    wire_type: u8,
    value: f64,     // varint
    bytes: Vec<u8>, // fixed/len-delimited
}

fn read_varint(buf: &[u8], mut pos: usize) -> Option<(f64, usize)> {
    let mut result: u128 = 0;
    let mut shift: u32 = 0;
    loop {
        if pos >= buf.len() {
            return None;
        }
        let byte = buf[pos];
        result |= ((byte & 0x7f) as u128) << shift;
        pos += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 70 {
            return None;
        }
    }
    Some((result as f64, pos))
}

fn read_field(buf: &[u8], offset: usize) -> Option<(u32, Field, usize)> {
    let (tag, next) = read_varint(buf, offset)?;
    // JS: value >>> 3 and & 7 operate on ToUint32(f64).
    let u = tag.rem_euclid(4_294_967_296.0) as u64;
    let field_number = (u >> 3) as u32;
    let wire_type = (u & 7) as u8;
    if field_number == 0 {
        return None;
    }
    match wire_type {
        WIRE_VARINT => {
            let (value, next) = read_varint(buf, next)?;
            Some((
                field_number,
                Field {
                    wire_type,
                    value,
                    bytes: vec![],
                },
                next,
            ))
        }
        WIRE_LEN => {
            let (len_f, body) = read_varint(buf, next)?;
            let len = len_f as usize;
            if len_f < 0.0 || body + len > buf.len() {
                return None;
            }
            Some((
                field_number,
                Field {
                    wire_type,
                    value: 0.0,
                    bytes: buf[body..body + len].to_vec(),
                },
                body + len,
            ))
        }
        WIRE_FIXED64 => {
            if next + 8 > buf.len() {
                return None;
            }
            Some((
                field_number,
                Field {
                    wire_type,
                    value: 0.0,
                    bytes: buf[next..next + 8].to_vec(),
                },
                next + 8,
            ))
        }
        WIRE_FIXED32 => {
            if next + 4 > buf.len() {
                return None;
            }
            Some((
                field_number,
                Field {
                    wire_type,
                    value: 0.0,
                    bytes: buf[next..next + 4].to_vec(),
                },
                next + 4,
            ))
        }
        _ => None,
    }
}

fn decode_fields(buf: &[u8]) -> Option<HashMap<String, Field>> {
    let mut fields = HashMap::new();
    let mut offset = 0usize;
    while offset < buf.len() {
        let (num, field, next) = read_field(buf, offset)?;
        fields.insert(num.to_string(), field);
        offset = next;
    }
    Some(fields)
}

fn field_get(fields: &HashMap<String, Field>, n: u32) -> Option<&Field> {
    fields.get(&n.to_string())
}

fn probe_header(bytes: &[u8], offset: usize) -> Option<(u8, usize, usize)> {
    if bytes.len() - offset < 5 {
        return None;
    }
    let flag = bytes[offset];
    if flag != 0x00 && flag != 0x01 && flag != 0x80 && flag != 0x81 {
        return None;
    }
    let payload_start = offset + 5;
    let payload_length = u32::from_be_bytes([
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
    ]) as usize;
    if payload_length > bytes.len() - payload_start {
        return None;
    }
    Some((flag, payload_start, payload_length))
}

fn find_data_frame(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let (flag, start, len) = probe_header(bytes, offset)?;
        let end = start + len;
        if flag & TRAILER_FLAG == 0 {
            return Some(bytes[start..end].to_vec());
        }
        offset = end;
    }
    None
}

fn extract_usage_ratio(field: Option<&Field>) -> Option<f64> {
    let f = field?;
    match f.wire_type {
        WIRE_FIXED32 => {
            if f.bytes.len() < 4 {
                return None;
            }
            Some(f32::from_le_bytes([f.bytes[0], f.bytes[1], f.bytes[2], f.bytes[3]]) as f64)
        }
        WIRE_FIXED64 => {
            if f.bytes.len() < 8 {
                return None;
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&f.bytes[..8]);
            Some(f64::from_le_bytes(b))
        }
        _ => None,
    }
}

fn extract_reset_at(field: Option<&Field>) -> Value {
    let Some(f) = field else {
        return Value::Null;
    };
    if f.wire_type != WIRE_LEN {
        return Value::Null;
    }
    let Some(ts_fields) = decode_fields(&f.bytes) else {
        return Value::Null;
    };
    let seconds = field_get(&ts_fields, 1)
        .filter(|x| x.wire_type == WIRE_VARINT)
        .map(|x| x.value)
        .unwrap_or(0.0);
    let nanos = field_get(&ts_fields, 2)
        .filter(|x| x.wire_type == WIRE_VARINT)
        .map(|x| x.value)
        .unwrap_or(0.0);
    let millis = seconds * 1000.0 + math_round(nanos / 1_000_000.0);
    match date_ms_to_iso(millis) {
        Some(s) => Value::String(s),
        None => Value::Null,
    }
}

/// Port of `probeFrameHeader` (`open-sse/services/usage/grokCliQuotaFrame.js:31`).
pub fn probe_frame_header(
    buffer: serde_json::Value,
    offset: Option<f64>,
) -> Result<Option<serde_json::Value>, String> {
    let Some(bytes) = buffer_bytes(&buffer) else {
        return Ok(None);
    };
    let off = offset.unwrap_or(0.0);
    // JS guards: offset < 0 || buffer.length - offset < 5 → null.
    if off < 0.0 || bytes.len() as f64 - off < 5.0 {
        return Ok(None);
    }
    // buffer[offset] must be a canonical index → integer in range.
    if off.fract() != 0.0 || off < 0.0 || off >= bytes.len() as f64 {
        return Ok(None); // flag undefined → fails the flag check
    }
    let o = off as usize;
    let flag = bytes[o];
    if flag != 0x00 && flag != 0x01 && flag != 0x80 && flag != 0x81 {
        return Ok(None);
    }
    let payload_start = o + 5;
    let payload_length =
        u32::from_be_bytes([bytes[o + 1], bytes[o + 2], bytes[o + 3], bytes[o + 4]]) as f64;
    if payload_length > bytes.len() as f64 - payload_start as f64 {
        return Ok(None);
    }
    let mut m = Map::new();
    m.insert("flag".into(), num_out(flag as f64));
    m.insert("payloadStart".into(), num_out(payload_start as f64));
    m.insert("payloadLength".into(), num_out(payload_length));
    Ok(Some(Value::Object(m)))
}

/// Port of `decodeGrokCreditsFrame` (`open-sse/services/usage/grokCliQuotaFrame.js:167`).
pub fn decode_grok_credits_frame(
    buffer: serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let Some(bytes) = buffer_bytes(&buffer) else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    // framed iff a valid header sits at offset 0.
    let payload = if probe_header(&bytes, 0).is_some() {
        match find_data_frame(&bytes) {
            Some(p) => p,
            None => return Ok(None),
        }
    } else {
        bytes.clone()
    };
    let Some(top) = decode_fields(&payload) else {
        return Ok(None);
    };
    let credits_info_field = field_get(&top, 1);
    let credits_info = credits_info_field
        .filter(|f| f.wire_type == WIRE_LEN)
        .and_then(|f| decode_fields(&f.bytes));
    let Some(ci) = credits_info else {
        return Ok(None);
    };
    // usageRatio: missing field → 0; present wrong wire → null → fail.
    let ratio_field = field_get(&ci, 1);
    let usage_ratio = match ratio_field {
        None => 0.0,
        Some(f) => match extract_usage_ratio(Some(f)) {
            Some(r) => r,
            None => return Ok(None),
        },
    };
    if !usage_ratio.is_finite() || usage_ratio < 0.0 {
        return Ok(None);
    }
    let mut m = Map::new();
    m.insert(
        "percentUsed".into(),
        num_out(js_min(100.0, usage_ratio * 100.0)),
    );
    m.insert("resetAt".into(), extract_reset_at(field_get(&ci, 5)));
    Ok(Some(Value::Object(m)))
}

/// Port of `formatKimiUsageError` (`open-sse/services/usage/kimi.js:33`).
pub fn format_kimi_usage_error(
    status: serde_json::Value,
    response_text: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // JSON.parse(responseText || "") — ToString coercion then parse.
    let rt_empty = Value::String(String::new());
    let parsed = {
        let src = or_else(&response_text, &rt_empty);
        let units = to_string_units(src);
        let s = String::from_utf16(&units).unwrap_or_default();
        match serde_json::from_str::<Value>(&s) {
            Ok(v) => v,
            Err(_) => Value::Null,
        }
    };

    let details = opt_prop(&parsed, "details");
    let detail0 = if matches!(details, Value::Array(_)) {
        match &details {
            Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        }
    } else {
        Value::Null
    };
    let debug = {
        let a = opt_prop(&detail0, "debug");
        let b = opt_prop(&parsed, "debug");
        let e = Value::Null;
        if truthy(&a) {
            a
        } else if truthy(&b) {
            b
        } else {
            e
        }
    };
    let reason = {
        let a = opt_prop(&debug, "reason");
        let b = opt_prop(&parsed, "reason");
        let e = Value::String(String::new());
        or_else(&a, &b);
        if truthy(&a) {
            a
        } else if truthy(&b) {
            b
        } else {
            e
        }
    };
    let localized = {
        let lm_d = opt_prop(&opt_prop(&debug, "localizedMessage"), "message");
        let lm_0 = opt_prop(&opt_prop(&detail0, "localizedMessage"), "message");
        let pm = opt_prop(&parsed, "message");
        let e = Value::String(String::new());
        let first = or_else(&lm_d, &lm_0);
        let first = or_else(first, &pm);
        or_else(first, &e).clone()
    };

    let status_401 = as_number(&status) == Some(401.0) && js_typeof(&status) == "number";
    if status_401 {
        return Ok(Value::String(
            "Kimi authentication expired. Please re-authorize.".into(),
        ));
    }

    let reason_is_perm = js_typeof(&reason) == "string"
        && units_of(&reason)
            .map(|u| {
                u == "REASON_FEATURE_NO_PERMISSION"
                    .encode_utf16()
                    .collect::<Vec<_>>()
            })
            .unwrap_or(false);

    if as_number(&status) == Some(403.0) && js_typeof(&status) == "number" {
        // regex test on `${parsed?.code||""} ${localized} ${responseText||""}`
        let code_v = opt_prop(&parsed, "code");
        let empty_v = Value::String(String::new());
        let code_v = or_else(&code_v, &empty_v);
        let rt_v = or_else(&response_text, &empty_v);
        let mut combined = to_string_units(code_v);
        combined.push(b' ' as u16);
        combined.extend(to_string_units(&localized));
        combined.push(b' ' as u16);
        combined.extend(to_string_units(rt_v));
        let hay = js_lower_units(&combined);
        let hay_s = String::from_utf16_lossy(&hay);
        let regex_hit = hay_s.contains("permission_denied")
            || hay_s.contains("do not have permission")
            || hay_s.contains("subscribe");
        if reason_is_perm || regex_hit {
            if truthy(&localized) {
                return Ok(localized);
            }
            return Ok(Value::String(
                "Kimi connected, but this account has no permission to view usage. Subscribe to Kimi Code to access quota.".into(),
            ));
        }
    }

    // snippet = (localized || responseText || "").slice(0, 100)
    let empty_v = Value::String(String::new());
    let src = or_else(&localized, or_else(&response_text, &empty_v));
    // .slice exists on strings and arrays; other types throw TypeError.
    let snippet_units: Vec<u16> = match js_typeof(src) {
        "string" => {
            let u = units_of(src).unwrap_or_default();
            u.into_iter().take(100).collect()
        }
        "object" if matches!(src, Value::Array(_)) => {
            // Array.prototype.slice(0,100) then String() join — approximate by
            // joining the first 100 elements' ToString with ",".
            // INFALLIBLE: the match guard already established `src` is an array.
            let Value::Array(items) = src else {
                return Err("(localized || responseText || \"\").slice is not a function".into());
            };
            let mut out = Vec::new();
            for (i, it) in items.iter().take(100).enumerate() {
                if i > 0 {
                    out.push(b',' as u16);
                }
                if !is_nullish(it) {
                    out.extend(to_string_units(it));
                }
            }
            out
        }
        _ => {
            return Err("(localized || responseText || \"\").slice is not a function".into());
        }
    };
    let _snippet = utf16_string(&snippet_units);
    // `snippet ? ... : ...` tests the sliced VALUE: a string is truthy when
    // non-empty, but `Array.prototype.slice` always returns a truthy array —
    // even `[]` takes the `: ` branch and stringifies to "".
    let snippet_truthy = match js_typeof(src) {
        "object" if matches!(src, Value::Array(_)) => true,
        _ => !snippet_units.is_empty(),
    };
    let status_str = to_string_value(&status);
    let status_units = units_of(&status_str).unwrap_or_default();
    let status_lossy = String::from_utf16_lossy(&status_units);
    if snippet_truthy {
        // `Kimi Coding connected. API Error ${status}: ${snippet}`
        let mut u = "Kimi Coding connected. API Error "
            .encode_utf16()
            .collect::<Vec<_>>();
        u.extend(status_units.iter().copied());
        u.extend(": ".encode_utf16());
        u.extend(snippet_units.iter().copied());
        Ok(utf16_string(&u))
    } else {
        let _ = status_lossy;
        Ok(utf16_string(
            &format!("Kimi Coding connected. API Error {status_lossy}")
                .encode_utf16()
                .collect::<Vec<_>>(),
        ))
    }
}

/// Port of `U` (`open-sse/services/usage/shared.js:9`).
pub fn u(id: serde_json::Value) -> Result<serde_json::Value, String> {
    // PROVIDERS[id]?.usage || {} — property-key coercion then table lookup.
    let key_units = to_string_units(&id);
    let key = String::from_utf16_lossy(&key_units);
    let table = provider_usage_table();
    let found = table.get(key.as_str());
    Ok(match found {
        Some(v) if truthy(v) => v.clone(),
        _ => json!({}),
    })
}

/// Port of `toFiniteNumber` (`open-sse/services/usage/shared.js:45`).
pub fn to_finite_number(
    value: serde_json::Value,
    fallback: Option<f64>,
) -> Result<serde_json::Value, String> {
    let fb = fallback.unwrap_or(0.0);
    let out = if js_typeof(&value) == "number" {
        let n = as_number(&value).unwrap_or(f64::NAN);
        if n.is_finite() { n } else { fb }
    } else if js_typeof(&value) == "string" {
        let units = units_of(&value).unwrap_or_default();
        if !js_trim(&units).is_empty() {
            let n = js_string_to_number(&units);
            if n.is_finite() { n } else { fb }
        } else {
            fb
        }
    } else {
        fb
    };
    Ok(num_out(out))
}

/// Port of `normalizeCloudCodeProjectId` (`open-sse/services/usage/shared.js:54`).
pub fn normalize_cloud_code_project_id(
    project: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if js_typeof(&project) == "string" {
        let t = js_trim(&units_of(&project).unwrap_or_default());
        return Ok(if t.is_empty() {
            Value::Null
        } else {
            utf16_string(&t)
        });
    }
    if truthy(&project) && js_typeof(&project) == "object" {
        let id = prop(&project, "id");
        if js_typeof(&id) == "string" {
            let t = js_trim(&units_of(&id).unwrap_or_default());
            return Ok(if t.is_empty() {
                Value::Null
            } else {
                utf16_string(&t)
            });
        }
    }
    Ok(Value::Null)
}

/// Port of `formatZedPlanLabel` (`open-sse/services/usage/zed.js:13`).
pub fn format_zed_plan_label(raw_plan: serde_json::Value) -> Result<serde_json::Value, String> {
    let raw_v = if truthy(&raw_plan) {
        to_string_value(&raw_plan)
    } else {
        Value::String(String::new())
    };
    let raw_units = js_trim(&units_of(&raw_v).unwrap_or_default());
    if raw_units.is_empty() {
        return Ok(Value::String("Zed".into()));
    }
    let lowered = js_lower_units(&raw_units);
    let lowered_s = String::from_utf16_lossy(&lowered);
    let known = match lowered_s.as_str() {
        "zed_free" => Some("Zed Free"),
        "zed_pro" => Some("Zed Pro"),
        "zed_pro_trial" => Some("Zed Pro Trial"),
        "zed_student" => Some("Zed Student"),
        "zed_business" => Some("Zed Business"),
        _ => None,
    };
    if let Some(k) = known {
        return Ok(Value::String(k.into()));
    }
    // default: replace _ → " ", split /\s+/, capitalize each word, join " ".
    let spaced: Vec<u16> = raw_units
        .iter()
        .map(|u| if *u == b'_' as u16 { b' ' as u16 } else { *u })
        .collect();
    // JS split(/\s+/): runs of whitespace split; leading/trailing ws yield
    // empty edge elements.
    let is_ws = |u: u16| is_js_space(u);
    let mut words: Vec<Vec<u16>> = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    let mut in_ws = true; // treat start as boundary: leading ws → empty first word
    for &u in &spaced {
        if is_ws(u) {
            if !in_ws {
                words.push(std::mem::take(&mut cur));
                in_ws = true;
            } else if words.is_empty() && cur.is_empty() {
                // leading whitespace run → JS yields a leading "" element once
                // only when the string actually starts with whitespace.
                // "".split → [""]; " a".split(/\s+/) → ["", "a"].
                // We push the empty word at the first whitespace transition
                // from a virtual start — emulate: mark pending empty.
                if words.is_empty() {
                    words.push(Vec::new());
                }
            }
        } else {
            if in_ws && !cur.is_empty() {
                // unreachable
            }
            cur.push(u);
            in_ws = false;
        }
    }
    if !cur.is_empty() || !in_ws {
        words.push(cur);
    }
    // Trailing whitespace → JS appends a trailing "" element.
    if spaced.last().is_some_and(|u| is_ws(*u)) {
        words.push(Vec::new());
    }
    // Cap each word: first UTF-16 unit uppercase + rest lowercase.
    let mut out_words: Vec<Vec<u16>> = Vec::new();
    for w in &words {
        if w.is_empty() {
            out_words.push(vec![]);
            continue;
        }
        let mut o = Vec::new();
        let u0 = w[0];
        if let Some(c) = char::from_u32(u0 as u32) {
            for cu in c.to_uppercase() {
                let mut b2 = [0u16; 2];
                o.extend(cu.encode_utf16(&mut b2).iter().copied());
            }
        } else {
            o.push(u0);
        }
        o.extend(js_lower_units(&w[1..]));
        out_words.push(o);
    }
    let mut result = Vec::new();
    for (i, w) in out_words.iter().enumerate() {
        if i > 0 {
            result.push(b' ' as u16);
        }
        result.extend(w.iter().copied());
    }
    Ok(utf16_string(&result))
}

/// Port of `parseZedUsageLimit` (`open-sse/services/usage/zed.js:39`).
pub fn parse_zed_usage_limit(limit: serde_json::Value) -> Result<serde_json::Value, String> {
    fn unlimited_out() -> Value {
        let mut m = Map::new();
        m.insert("unlimited".into(), Value::Bool(true));
        m.insert("total".into(), num_out(0.0));
        Value::Object(m)
    }
    fn limited_out(total: f64) -> Value {
        let mut m = Map::new();
        m.insert("unlimited".into(), Value::Bool(false));
        m.insert("total".into(), num_out(total));
        Value::Object(m)
    }
    if is_nullish(&limit) {
        return Ok(limited_out(0.0));
    }
    // limit === "unlimited" || limit?.unlimited === true
    let is_unlim_str = js_typeof(&limit) == "string"
        && units_of(&limit)
            .map(|u| u == "unlimited".encode_utf16().collect::<Vec<_>>())
            .unwrap_or(false);
    if is_unlim_str || strict_eq(&prop(&limit, "unlimited"), &Value::Bool(true)) {
        return Ok(unlimited_out());
    }
    if js_typeof(&limit) == "number" {
        let n = as_number(&limit).unwrap_or(f64::NAN);
        if n.is_finite() {
            return Ok(limited_out(max_zero(n)));
        }
    }
    if js_typeof(&limit) == "string" {
        let t = js_trim(&units_of(&limit).unwrap_or_default());
        if t == "unlimited".encode_utf16().collect::<Vec<_>>() {
            return Ok(unlimited_out());
        }
        let n = js_string_to_number(&t);
        if n.is_finite() {
            return Ok(limited_out(max_zero(n)));
        }
    }
    let limited = {
        let a = prop(&limit, "limited");
        let b = prop(&limit, "Limited");
        if is_nullish(&a) { b } else { a }
    };
    if js_typeof(&limited) == "number" {
        let n = as_number(&limited).unwrap_or(f64::NAN);
        if n.is_finite() {
            return Ok(limited_out(max_zero(n)));
        }
    }
    Ok(limited_out(0.0))
}

/// Port of `isZedTokenBillingModelRequestsLimit` (`open-sse/services/usage/zed.js:66`).
pub fn is_zed_token_billing_model_requests_limit(
    limit_raw: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let info = parse_zed_usage_limit(limit_raw)?;
    let unl = prop(&info, "unlimited");
    let total = as_number(&prop(&info, "total")).unwrap_or(f64::NAN);
    Ok(Value::Bool(
        !strict_eq(&unl, &Value::Bool(true)) && total == 0.0,
    ))
}

/// Port of `parseZedAuthenticatedUserUsage` (`open-sse/services/usage/zed.js:116`).
pub fn parse_zed_authenticated_user_usage(
    user_info: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let plan_in = prop(&user_info, "plan");
    let plan = if truthy(&plan_in) { plan_in } else { json!({}) };
    let plan_v3 = prop(&plan, "plan_v3");
    let plan_v2 = prop(&plan, "plan_v2");
    let plan_p = prop(&plan, "plan");
    let user_v3 = prop(&user_info, "plan_v3");
    let plan_id = {
        // plan.plan_v3 || plan.plan_v2 || plan.plan || userInfo?.plan_v3 || null
        let empty = Value::Null;
        let c1 = or_else(&plan_v3, &plan_v2);
        let c2 = or_else(c1, &plan_p);
        let c3 = or_else(c2, &user_v3);
        if truthy(c3) { c3.clone() } else { empty }
    };
    let reset_at = {
        let a = parse_reset_time(&opt_prop(
            &opt_prop(&plan, "subscription_period"),
            "ended_at",
        ));
        let b = parse_reset_time(&opt_prop(&opt_prop(&plan, "subscriptionPeriod"), "endedAt"));
        if truthy(&a) {
            a
        } else if truthy(&b) {
            b
        } else {
            Value::Null
        }
    };

    let usage_in = prop(&plan, "usage");
    let usage = if truthy(&usage_in) {
        usage_in
    } else {
        json!({})
    };
    let mut quotas = Map::new();

    // makeZedQuotaRow
    fn make_zed_quota_row(used_raw: &Value, limit_raw: &Value, reset_at: &Value) -> Value {
        let used = max_zero(to_number(used_raw));
        let info = parse_zed_usage_limit(limit_raw.clone()).unwrap_or_else(|_| {
            let mut m = Map::new();
            m.insert("unlimited".into(), Value::Bool(false));
            m.insert("total".into(), num_out(0.0));
            Value::Object(m)
        });
        let unl = prop(&info, "unlimited");
        let total = as_number(&prop(&info, "total")).unwrap_or(0.0);
        let reset = if truthy(reset_at) {
            reset_at.clone()
        } else {
            Value::Null
        };
        if strict_eq(&unl, &Value::Bool(true)) {
            let mut m = Map::new();
            m.insert("used".into(), num_out(used));
            m.insert("total".into(), num_out(0.0));
            m.insert("remainingPercentage".into(), num_out(100.0));
            m.insert("resetAt".into(), reset);
            m.insert("unlimited".into(), Value::Bool(true));
            return Value::Object(m);
        }
        if total <= 0.0 {
            let mut m = Map::new();
            m.insert("used".into(), num_out(used));
            m.insert("total".into(), num_out(0.0));
            m.insert("remainingPercentage".into(), num_out(0.0));
            m.insert("resetAt".into(), reset);
            m.insert("unlimited".into(), Value::Bool(false));
            return Value::Object(m);
        }
        let clamped = js_min(used, total);
        let remaining = js_max(0.0, total - clamped);
        let mut m = Map::new();
        m.insert("used".into(), num_out(clamped));
        m.insert("total".into(), num_out(total));
        m.insert(
            "remainingPercentage".into(),
            num_out((remaining / total) * 100.0),
        );
        m.insert("resetAt".into(), reset);
        m.insert("unlimited".into(), Value::Bool(false));
        Value::Object(m)
    }

    fn usage_bucket_limit(bucket: &Value) -> Value {
        if !truthy(bucket) || js_typeof(bucket) != "object" {
            return Value::Null;
        }
        let l = prop(bucket, "limit");
        if !is_nullish(&l) {
            return l;
        }
        bucket.clone()
    }

    let ep = {
        let a = prop(&usage, "edit_predictions");
        let b = prop(&usage, "editPredictions");
        or_else(&a, &b).clone()
    };
    // `if (editPredictions)` — undefined stays falsy; do NOT default to {}.
    if truthy(&ep) {
        quotas.insert(
            "Edit Predictions".into(),
            make_zed_quota_row(&prop(&ep, "used"), &prop(&ep, "limit"), &reset_at),
        );
    }

    let mr = {
        let a = prop(&usage, "model_requests");
        let b = prop(&usage, "modelRequests");
        or_else(&a, &b).clone()
    };
    // `if (modelRequests)` — undefined stays falsy; do NOT default to {}.
    if truthy(&mr) {
        let mr_limit = prop(&mr, "limit");
        let limit_raw = if !is_nullish(&mr_limit) {
            mr_limit
        } else {
            let ubl = usage_bucket_limit(&mr);
            opt_prop(&ubl, "limit")
        };
        let info = parse_zed_usage_limit(limit_raw.clone()).unwrap_or_else(|_| {
            let mut m = Map::new();
            m.insert("unlimited".into(), Value::Bool(false));
            m.insert("total".into(), num_out(0.0));
            Value::Object(m)
        });
        let unl = prop(&info, "unlimited");
        let total = as_number(&prop(&info, "total")).unwrap_or(0.0);
        if strict_eq(&unl, &Value::Bool(true)) || total > 0.0 {
            quotas.insert(
                "Hosted Model Requests".into(),
                make_zed_quota_row(&prop(&mr, "used"), &limit_raw, &reset_at),
            );
        }
    }

    // tokenBillingNote
    let token_billing_note = {
        if truthy(&mr) {
            let mr_limit = prop(&mr, "limit");
            let limit2 = if !is_nullish(&mr_limit) {
                mr_limit
            } else {
                let ubl = usage_bucket_limit(&mr);
                opt_prop(&ubl, "limit")
            };
            let is_tok = is_zed_token_billing_model_requests_limit(limit2)?;
            if strict_eq(&is_tok, &Value::Bool(true)) {
                Value::String(
                    "Hosted AI models are billed per token (not request count). Edit Predictions are tracked below. Token spend is on dashboard.zed.dev.".into(),
                )
            } else {
                Value::Null
            }
        } else {
            Value::Null
        }
    };

    let plan_label_v = format_zed_plan_label(plan_id.clone())?;
    let plan_label_units = units_of(&plan_label_v).unwrap_or_default();
    let trial_a = prop(&plan, "trial_started_at");
    let trial_b = prop(&plan, "trialStartedAt");
    let trial_active = truthy(&trial_a) || truthy(&trial_b);
    let plan_label = if trial_active && !contains_units(&plan_label_units, "trial") {
        let mut u = plan_label_units.clone();
        u.extend(" (Trial active)".encode_utf16());
        utf16_string(&u)
    } else {
        plan_label_v
    };

    let overdue_a = prop(&plan, "has_overdue_invoices");
    let overdue_b = prop(&plan, "hasOverdueInvoices");
    let overdue = truthy(&overdue_a) || truthy(&overdue_b);
    let message = if overdue {
        Value::String(
            "This Zed account has overdue invoices. Usage may be blocked until billing is resolved.".into(),
        )
    } else {
        token_billing_note
    };

    let mut out = Map::new();
    out.insert("plan".into(), plan_label);
    out.insert("quotas".into(), Value::Object(quotas));
    out.insert("message".into(), message);
    out.insert("hasOverdueInvoices".into(), Value::Bool(overdue));
    out.insert("trialStarted".into(), Value::Bool(trial_active));
    out.insert(
        "planId".into(),
        if truthy(&plan_id) {
            plan_id
        } else {
            Value::Null
        },
    );
    out.insert("resetAt".into(), reset_at);
    Ok(Value::Object(out))
}
