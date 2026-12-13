#![forbid(unsafe_code)]

/// ECMAScript `Number.prototype.toFixed(f)` — exact decimal expansion,
/// half away from zero on magnitude (copied from
/// `rust/provider-pricing/src/port.rs`).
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
        (m as u128) * scale * (1u128 << e as usize)
    } else {
        let num = (m as u128) * scale;
        let k = (-e) as u32;
        if k >= 128 {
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

/// JS falsy test for the JSON value domain: undefined/null/false/0/NaN/"".
fn js_falsy(v: &serde_json::Value) -> bool {
    use serde_json::Value;
    if js_values::js::is_undefined(v) {
        return true;
    }
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(_) => js_values::js::as_number(v).is_some_and(|n| n == 0.0 || n.is_nan()),
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

/// Port of `formatBytes` (`browserProfileCache.js:76`).
///
/// `if (!bytes) return "0 B"`, then `value >= 1024` walks B→KB→MB→GB and the
/// result is `` `${value.toFixed(value >= 10 || unit === 0 ? 0 : 1)} ${unit}` ``.
/// Only a JS `number` survives to `toFixed`; every other truthy value throws
/// `TypeError: value.toFixed is not a function` (strings/arrays/objects/bool).
pub fn format_bytes(bytes: serde_json::Value) -> Result<serde_json::Value, String> {
    if js_falsy(&bytes) {
        return Ok(serde_json::Value::String("0 B".into()));
    }
    let x = match &bytes {
        serde_json::Value::Number(_) => js_values::js::as_number(&bytes).unwrap_or(f64::NAN),
        // BigInt: `value >= 1024` throws "Cannot mix BigInt" before toFixed.
        serde_json::Value::Object(o) if o.len() == 1 && o.get("$bigint").is_some() => {
            return Err(
                "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
            );
        }
        _ => {
            return Err("TypeError: value.toFixed is not a function".into());
        }
    };
    let units = ["B", "KB", "MB", "GB"];
    let mut value = x;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let digits = if value >= 10.0 || unit == 0 { 0 } else { 1 };
    Ok(serde_json::Value::String(format!(
        "{} {}",
        js_to_fixed(value, digits),
        units[unit]
    )))
}
