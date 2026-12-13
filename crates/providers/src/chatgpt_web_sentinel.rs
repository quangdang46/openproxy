#![forbid(unsafe_code)]

use serde_json::Value;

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
            } else {
                "object"
            }
        }
    }
}

/// JS `ToNumber` for the relational `<` comparison — covers the JSON subset
/// (strings parse like `Number()`, booleans/null coerce, arrays join then
/// parse, plain objects -> NaN).
fn to_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_string_to_number(s),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(items) => {
            // ToPrimitive(array) -> join(",") then ToNumber.
            let joined = items
                .iter()
                .map(|x| match x {
                    Value::Null => "null".to_string(),
                    Value::String(s) => s.clone(),
                    Value::Number(n) => {
                        js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
                    }
                    Value::Bool(b) => b.to_string(),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
                .join(",");
            js_string_to_number(&joined)
        }
        Value::Object(o) if o.len() == 1 => match o.get("$num").and_then(|m| m.as_str()) {
            Some("NaN") => f64::NAN,
            Some("Infinity") => f64::INFINITY,
            Some("-Infinity") => f64::NEG_INFINITY,
            Some("-0") => -0.0,
            _ => f64::NAN,
        },
        _ => f64::NAN,
    }
}

/// `Number(str)` — trimmed; "" -> 0; decimal/exponent via f64 parse; hex via
/// `0x`; "Infinity"/"-Infinity" literals. Anything else -> NaN.
fn js_string_to_number(s: &str) -> f64 {
    let t = s.trim();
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
        Some(r) => (-1.0, r),
        None => (1.0, lower.strip_prefix('+').unwrap_or(lower.as_str())),
    };
    if let Some(hex) = rest.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16)
            .map(|v| sign * v as f64)
            .unwrap_or(f64::NAN);
    }
    // Rust's f64 parse accepts "1e5", ".5", "5." like JS Number does.
    rest.parse::<f64>().map(|v| sign * v).unwrap_or(f64::NAN)
}

/// JS `Math.imul(a, b) >>> 0` — low 32 bits of the 64-bit product.
fn imul(a: u32, b: u32) -> u32 {
    ((a as u64).wrapping_mul(b as u64) & 0xffff_ffff) as u32
}

/// Port of `sentinelHash` (`open-sse/executors/chatgpt-web/sentinel.js:28`).
///
/// `input.length` / `input.charCodeAt(i)` over UTF-16 code units. Non-string
/// inputs with no usable `length` skip the loop entirely (V8: `i < undefined`
/// is false); arrays/objects exposing a numeric `length` reach
/// `charCodeAt` and raise `TypeError: input.charCodeAt is not a function`.
pub fn sentinel_hash(input: serde_json::Value) -> Result<serde_json::Value, String> {
    // `input.length` — property read. null/undefined throw before the loop.
    if input.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".to_string());
    }
    if js_values::js::is_undefined(&input) {
        return Err(
            "TypeError: Cannot read properties of undefined (reading 'length')".to_string(),
        );
    }

    // Resolve the UTF-16 units when `input` is a string (plain or $utf16).
    let units: Option<Vec<u16>> = if js_typeof(&input) == "string" {
        js_values::js::string_units(&input)
    } else {
        None
    };

    // `input.length`: strings use their own length; arrays expose `.length`
    // implicitly; plain objects read the `length` property (usually absent).
    let length: Option<f64> = if units.is_some() {
        Some(units.as_ref().map(|u| u.len()).unwrap_or(0) as f64)
    } else if let Value::Array(items) = &input {
        Some(items.len() as f64)
    } else {
        // `i < input.length` applies ToNumber to the property value; an
        // absent property yields undefined -> NaN -> zero iterations.
        input.get("length").map(to_number)
    };

    let mut h: u32 = 0x811c9dc5;
    if let Some(len) = length {
        // `for (let i = 0; i < input.length; i++)` — i is an integer, the
        // comparison is numeric. NaN length -> no iterations.
        let mut i = 0u64;
        while (i as f64) < len {
            let code = match &units {
                Some(u) => {
                    // charCodeAt(i) — always in bounds: i < length == units.len()
                    // for strings. Guard anyway for exotic length coercions.
                    u.get(i as usize).copied().unwrap_or(u16::MAX)
                }
                None => return Err("TypeError: input.charCodeAt is not a function".to_string()),
            };
            h ^= code as u32;
            h = imul(h, 0x1000193);
            i += 1;
            // Defensive bound: JS would loop forever only if length is
            // Infinity — `i < Infinity` never ends, matching JS hang is not
            // desirable; real inputs can't produce it through JSON anyway
            // (1e309 parses to inf). Cap at u32::MAX iterations.
            if i > u32::MAX as u64 {
                break;
            }
        }
    }

    h ^= h >> 16;
    h = imul(h, 0x85ebca6b);
    h ^= h >> 13;
    h = imul(h, 0xc2b2ae35);
    h ^= h >> 16;

    // `(h >>> 0).toString(16).padStart(8, "0")`
    Ok(Value::String(format!("{:08x}", h)))
}
