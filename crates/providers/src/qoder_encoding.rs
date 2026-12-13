#![forbid(unsafe_code)]

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Standard base64 alphabet — index into [`QODER_CUSTOM_ALPHABET`].
const QODER_STD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Custom substitution alphabet, verbatim from the JS original.
pub const QODER_CUSTOM_ALPHABET: &[u8; 64] =
    b"_doRTgHZBKcGVjlvpC,@aFSx#DPuNJme&i*MzLOEn)sUrthbf%Y^w.(kIQyXqWA!";

/// std alphabet char -> custom alphabet char (`None` = keep as-is).
fn s2c(c: u8) -> Option<u8> {
    if c == b'=' {
        return Some(b'$');
    }
    QODER_STD_ALPHABET
        .iter()
        .position(|&x| x == c)
        .map(|i| QODER_CUSTOM_ALPHABET[i])
}

/// Encode plaintext bytes with Qoder's WAF-bypass scheme.
///
/// Port of `qoderEncodeBody` (`open-sse/shared/qoder/encoding.js:32`).
/// Infallible: every byte string produces a deterministic encoded
/// string (empty input → `""`).
pub fn qoder_encode_body(plaintext: &[u8]) -> String {
    let std = STANDARD.encode(plaintext);
    let n = std.len();
    let a = n / 3;
    // [tail][mid][head]
    let mut rearranged = String::with_capacity(n);
    rearranged.push_str(&std[n - a..]);
    rearranged.push_str(&std[a..n - a]);
    rearranged.push_str(&std[..a]);

    // Substitute via S2C; chars >= 128 pass through unchanged
    // (impossible for base64 output, kept for fidelity).
    let mut out = String::with_capacity(n);
    for ch in rearranged.chars() {
        let c = ch as u32;
        if c < 128 {
            let b = c as u8;
            match s2c(b) {
                Some(mapped) => out.push(mapped as char),
                None => out.push(ch),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

// ---- ported engine section ----
use serde_json::Value;

const QODER_STD_ALPHABET_ENGINE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const QODER_CUSTOM_ALPHABET_ENGINE: &[u8; 64] =
    b"_doRTgHZBKcGVjlvpC,@aFSx#DPuNJme&i*MzLOEn)sUrthbf%Y^w.(kIQyXqWA!";

/// std alphabet char -> custom alphabet char (JS Int16Array table, -1 = keep).
fn s2c_value(c: u8) -> Option<u8> {
    if c == b'=' {
        return Some(b'$');
    }
    QODER_STD_ALPHABET_ENGINE
        .iter()
        .position(|&x| x == c)
        .map(|i| QODER_CUSTOM_ALPHABET_ENGINE[i])
}

/// JS `Array.prototype.toString` (join(",")): null/undefined → "",
/// nested arrays recurse, objects → "[object Object]".
fn js_array_join(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_array_join(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS ToNumber for `Buffer.from(array)` element coercion.
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(_) => {
            let t = js_array_join(v).trim().to_string();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Object(_) => f64::NAN,
    }
}

/// Port of `qoderEncodeBody` (`open-sse/shared/qoder/encoding.js:32`).
pub fn qoder_encode_body_value(plaintext: Value) -> Result<String, String> {
    // `Buffer.isBuffer(x) ? x : typeof x === "string" ? utf8 : Buffer.from(x)`
    // A JSON value can never be a real Buffer, so the first branch is dead
    // on the wire; Buffer.from accepts arrays of byte values and throws on
    // everything else.
    // `Buffer.from(array)` applies ToUint8 to each entry:
    // ToNumber then truncate toward zero, mod 256; NaN/Infinity → 0.
    let bytes_of = |items: &[Value]| -> Vec<u8> {
        items
            .iter()
            .map(|item| {
                let n = js_to_number(item);
                if n.is_finite() {
                    n.trunc().rem_euclid(256.0) as u8
                } else {
                    0
                }
            })
            .collect()
    };
    let buf: Vec<u8> = match &plaintext {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Array(a) => bytes_of(a),
        // `{"$bytes":[...]}`; both are `Buffer.from` byte sources.
        Value::Object(o) if o.len() == 1 => {
            match o
                .get("$buffer")
                .or_else(|| o.get("$bytes"))
                .and_then(Value::as_array)
            {
                Some(items) => bytes_of(items),
                None => {
                    return Err(
                        "The first argument must be of type string or an instance of Buffer"
                            .to_string(),
                    );
                }
            }
        }
        _ => {
            return Err(
                "The first argument must be of type string or an instance of Buffer".to_string(),
            );
        }
    };

    let std = STANDARD.encode(&buf);
    let n = std.len();
    let a = n / 3;
    // [tail][mid][head]
    let mut rearranged = String::with_capacity(n);
    rearranged.push_str(&std[n - a..]);
    rearranged.push_str(&std[a..n - a]);
    rearranged.push_str(&std[..a]);

    // Substitute via S2C; chars >= 128 pass through unchanged (impossible
    // for base64 output, kept for fidelity).
    let mut out = String::with_capacity(n);
    for ch in rearranged.chars() {
        let c = ch as u32;
        if c < 128 {
            let b = c as u8;
            match s2c_value(b) {
                Some(mapped) => out.push(mapped as char),
                None => out.push(ch),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}
