#![forbid(unsafe_code)]

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

/// Maximum accepted signature length, in UTF-16 code units (JS
/// `sig.length` semantics — astral characters count as 2).
pub const MAX_CLAUDE_SIGNATURE_LEN: usize = 32 * 1024 * 1024;

/// First decoded byte marking a genuine Claude signature payload.
pub const CLAUDE_SIGNATURE_MARKER: u8 = 0x12;

/// `(rawSignature || "").trim()` + `#`-cache-prefix strip, on plain
/// strings. Everything before and including the first `#` is discarded,
/// then the remainder is trimmed — matching the JS original.
fn strip_cache_prefix(sig: &str) -> &str {
    let sig = sig.trim();
    if sig.is_empty() {
        return "";
    }
    match sig.find('#') {
        Some(i) => sig[i + '#'.len_utf8()..].trim(),
        None => sig,
    }
}

/// One base64 digit value, accepting both the `+/` and `-_` alphabets
/// (Node `Buffer` leniency).
fn b64_val(c: char) -> Option<u32> {
    match c {
        'A'..='Z' => Some(c as u32 - 'A' as u32),
        'a'..='z' => Some(c as u32 - 'a' as u32 + 26),
        '0'..='9' => Some(c as u32 - '0' as u32 + 52),
        '+' | '-' => Some(62),
        '/' | '_' => Some(63),
        _ => None,
    }
}

/// Node `Buffer.from(s, "base64")` decode (lenient): non-alphabet chars
/// skipped, `=` terminates, unpadded tails still emit bytes.
fn node_b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0u32;
    for c in s.chars() {
        if c == '=' {
            break;
        }
        let Some(v) = b64_val(c) else { continue };
        acc = (acc << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push(((acc >> nbits) & 0xFF) as u8);
            acc &= (1u32 << nbits) - 1;
        }
    }
    out
}

/// Whether the signature carries a Claude `E`/`R` form prefix.
///
/// Port of `hasClaudeSignaturePrefix`
/// (`open-sse/utils/claudeSignature.js:16`): after trimming and
/// stripping any `#` cache prefix, the signature must be non-empty and
/// start with `E` or `R`.
pub fn has_claude_signature_prefix(raw_signature: &str) -> bool {
    let sig = strip_cache_prefix(raw_signature);
    !sig.is_empty() && matches!(sig.chars().next(), Some('E' | 'R'))
}

/// Whether the signature fully validates as a Claude thinking signature.
///
/// Port of `isValidClaudeSignature`
/// (`open-sse/utils/claudeSignature.js:22`): empty or over-length
/// signatures are invalid; `E`-form requires the first decoded byte to
/// be [`CLAUDE_SIGNATURE_MARKER`]; `R`-form requires the outer decode to
/// start with `E` and the inner decode to start with the marker; any
/// other prefix is invalid.
pub fn is_valid_claude_signature(raw_signature: &str) -> bool {
    let sig = strip_cache_prefix(raw_signature);
    if sig.is_empty() || sig.encode_utf16().count() > MAX_CLAUDE_SIGNATURE_LEN {
        return false;
    }
    match sig.chars().next() {
        Some('E') => {
            let decoded = node_b64_decode(sig);
            !decoded.is_empty() && decoded[0] == CLAUDE_SIGNATURE_MARKER
        }
        Some('R') => {
            let outer = node_b64_decode(sig);
            if outer.is_empty() || outer[0] != b'E' {
                return false;
            }
            // Buffer.toString() = UTF-8 with U+FFFD replacement.
            let inner_str = String::from_utf8_lossy(&outer);
            let inner = node_b64_decode(&inner_str);
            !inner.is_empty() && inner[0] == CLAUDE_SIGNATURE_MARKER
        }
        _ => false,
    }
}

// ---- ported engine section ----
use serde_json::Value;

const MAX_CLAUDE_SIGNATURE_LEN_ENGINE: usize = 32 * 1024 * 1024;
const CLAUDE_SIGNATURE_MARKER_ENGINE: u8 = 0x12;

fn js_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => {
            js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u).to_string())
        }
        _ => None,
    }
}

/// `(rawSignature || "").trim()` + `#`-cache-prefix strip.
/// JS throws TypeError when a truthy non-string reaches `.trim()`.
fn strip_cache_prefix_value(v: &Value) -> Result<String, String> {
    // `rawSignature || ""`: falsy → ""
    let falsy = match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().map(|x| x == 0.0 || x.is_nan()).unwrap_or(false),
        Value::String(s) => s.is_empty(),
        Value::Array(_) => false, // arrays are always truthy in JS
        Value::Object(o) => {
            js_values::js::is_undefined(v)
                || (o.len() == 1
                    && o.contains_key("$num")
                    && o.get("$num")
                        .and_then(|x| x.as_str())
                        .map(|s| {
                            let n = js_num(s);
                            n == 0.0 || n.is_nan()
                        })
                        .unwrap_or(false))
        }
    };
    if falsy {
        return Ok(String::new());
    }
    let s = js_string(v)
        .ok_or_else(|| "TypeError: (rawSignature || \"\").trim is not a function".to_string())?;
    let sig = s.trim().to_string();
    if sig.is_empty() {
        return Ok(String::new());
    }
    // JS indexOf('#') returns a UTF-16 code-unit index
    let hash_u16 = sig.encode_utf16().position(|u| u == 0x23);
    match hash_u16 {
        Some(unit_idx) => {
            let after = u16_slice(&sig, unit_idx + 1);
            Ok(after.trim().to_string())
        }
        None => Ok(sig),
    }
}

fn u16_slice(s: &str, start: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    if start >= units.len() {
        return String::new();
    }
    String::from_utf16_lossy(&units[start..]).to_string()
}

fn js_num(s: &str) -> f64 {
    let t = s.trim();
    match t.to_ascii_lowercase().as_str() {
        "nan" => f64::NAN,
        "infinity" | "+infinity" => f64::INFINITY,
        "-infinity" => f64::NEG_INFINITY,
        _ => t.parse::<f64>().unwrap_or(f64::NAN),
    }
}

fn b64_val_value(c: char) -> Option<u32> {
    match c {
        'A'..='Z' => Some(c as u32 - 'A' as u32),
        'a'..='z' => Some(c as u32 - 'a' as u32 + 26),
        '0'..='9' => Some(c as u32 - '0' as u32 + 52),
        '+' | '-' => Some(62),
        '/' | '_' => Some(63),
        _ => None,
    }
}

/// Node `Buffer.from(s, "base64")` decode (lenient).
fn node_b64_decode_value(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0u32;
    for c in s.chars() {
        if c == '=' {
            break;
        }
        let Some(v) = b64_val_value(c) else { continue };
        acc = (acc << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push(((acc >> nbits) & 0xFF) as u8);
            acc &= (1u32 << nbits) - 1;
        }
    }
    out
}

/// Port of `hasClaudeSignaturePrefix` (`open-sse/utils/claudeSignature.js:16`).
pub fn has_claude_signature_prefix_value(raw_signature: Value) -> Result<Value, String> {
    let sig = strip_cache_prefix_value(&raw_signature)?;
    let first = sig.chars().next();
    let ok = sig.encode_utf16().count() > 0 && matches!(first, Some('E') | Some('R'));
    Ok(Value::Bool(ok))
}

/// Port of `isValidClaudeSignature` (`open-sse/utils/claudeSignature.js:22`).
pub fn is_valid_claude_signature_value(raw_signature: Value) -> Result<Value, String> {
    let sig = strip_cache_prefix_value(&raw_signature)?;
    if sig.is_empty() || sig.encode_utf16().count() > MAX_CLAUDE_SIGNATURE_LEN_ENGINE {
        return Ok(Value::Bool(false));
    }
    let first = sig.chars().next().unwrap_or('\0');
    if first == 'E' {
        let decoded = node_b64_decode_value(&sig);
        return Ok(Value::Bool(
            !decoded.is_empty() && decoded[0] == CLAUDE_SIGNATURE_MARKER_ENGINE,
        ));
    }
    if first == 'R' {
        let outer = node_b64_decode_value(&sig);
        if outer.is_empty() || outer[0] != 0x45 {
            return Ok(Value::Bool(false));
        }
        // Buffer.toString() = UTF-8 with U+FFFD replacement
        let inner_str = String::from_utf8_lossy(&outer);
        let inner = node_b64_decode_value(&inner_str);
        return Ok(Value::Bool(
            !inner.is_empty() && inner[0] == CLAUDE_SIGNATURE_MARKER_ENGINE,
        ));
    }
    Ok(Value::Bool(false))
}
