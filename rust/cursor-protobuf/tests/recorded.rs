//! Replay of the rust-anything `cases.jsonl` oracle corpus (1 881 cases)
//! through the typed API (docs/migration/real-crate-migration.md §5).
//!
//! Only the 11 converted exports replay; the 11 arbitrary-JSON tool/MCP
//! builders and the 7 uuid/zlib/env request builders stay scaffold/JS
//! (see `docs/migration/incoming/cursor-protobuf.md`). Within converted
//! exports, args that have no typed representation (non-byte buffers,
//! exotic offsets, BigInt, ≥ 2³² varints, non-canonical positions) are
//! skipped and counted — every skip class is a documented divergence.

use cursor_protobuf_rs::{
    FieldValue, WireType, WireValue, decode_field, decode_message, decode_varint,
    encode_cursor_setting, encode_field, encode_instruction, encode_message_id, encode_model,
    encode_varint, extract_text_from_response,
};
use serde_json::{Value, json};

// ---- wire-marker decoding -------------------------------------------------------

fn is_marker(v: &Value, key: &str) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key(key))
}

fn marker_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn string_units(v: &Value) -> Option<Vec<u16>> {
    match v {
        Value::String(s) => Some(s.encode_utf16().collect()),
        _ if is_marker(v, "$utf16") => marker_get(v, "$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|n| u16::try_from(n).ok()))
            .collect(),
        _ => None,
    }
}

fn units_to_string(units: &[u16]) -> Option<String> {
    String::from_utf16(units).ok()
}

fn bytes_of(v: &Value) -> Option<Vec<u8>> {
    for key in ["$bytes", "$buffer"] {
        if let Some(arr) = marker_get(v, key).and_then(Value::as_array) {
            return arr
                .iter()
                .map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect();
        }
    }
    None
}

// ---- JS ToNumber / truthiness approximations for recorded args -------------------

fn js_str_to_f64(s: &str) -> f64 {
    // JS Number(string): trim JS whitespace, "" → 0, Infinity, hex, decimal.
    let t = s.trim_matches(|c: char| {
        c.is_whitespace() || c == '\u{feff}' || ('\u{2000}'..='\u{200a}').contains(&c)
    });
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let parsed = if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok().map(|n| n as f64)
    } else {
        rest.parse::<f64>().ok()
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

fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_str_to_f64(s),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(a) => {
            // JS Number(array) → join(",") then Number.
            if a.is_empty() {
                0.0
            } else if a.len() == 1 {
                js_to_number(&a[0])
            } else {
                f64::NAN
            }
        }
        Value::Object(_) => {
            if is_marker(v, "$num") {
                match marker_get(v, "$num").and_then(Value::as_str) {
                    Some("NaN") => f64::NAN,
                    Some("Infinity") => f64::INFINITY,
                    Some("-Infinity") => f64::NEG_INFINITY,
                    Some("-0") => -0.0,
                    Some(t) => t.parse::<f64>().unwrap_or(f64::NAN),
                    None => f64::NAN,
                }
            } else if let Some(u) = string_units(v) {
                units_to_string(&u)
                    .map(|s| js_str_to_f64(&s))
                    .unwrap_or(f64::NAN)
            } else {
                f64::NAN
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    if is_marker(v, "$undefined") {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true, // JS arrays are always truthy
        Value::Object(_) => {
            if is_marker(v, "$num") {
                let n = js_to_number(v);
                n != 0.0 && !n.is_nan()
            } else if is_marker(v, "$utf16") {
                string_units(v).is_some_and(|u| !u.is_empty())
            } else {
                true
            }
        }
    }
}

// ---- argument coercions -----------------------------------------------------------

/// JS `ToUint32`-style truncation for the varint path: the JS encode loop
/// truncates its f64 input, so non-negative finite values in [0, 2³²)
/// truncate toward zero; negatives produce a single low-7-bit byte.
fn varint_arg(n: f64) -> Option<u64> {
    if n.is_nan() {
        return Some(0);
    }
    if !n.is_finite() {
        return None; // ±Infinity takes a quirky multi-byte path — skip.
    }
    if n >= 0.0 {
        if n >= 4_294_967_296.0 {
            return None; // JS ToUint32 truncation + tail bytes diverge.
        }
        Some(n.trunc() as u64)
    } else {
        // Negative: JS loop never iterates (v < 128) → one byte
        // `to_int32(v) & 0x7f`, always < 128 → expressible as u64.
        let t = n.trunc().rem_euclid(4_294_967_296.0) as i64 as i32;
        Some((t & 0x7F) as u64)
    }
}

/// `encodeVarint`/VARINT-wire value coercion.
fn varint_value_arg(v: &Value) -> Option<u64> {
    varint_arg(js_to_number(v))
}

/// Buffer argument for decode* — $bytes/$buffer or a plain number array
/// (JS indexable arrays reduce to the same low bytes).
fn buffer_arg(v: &Value) -> Option<Vec<u8>> {
    if let Some(b) = bytes_of(v) {
        return Some(b);
    }
    if let Value::Array(items) = v {
        return items
            .iter()
            .map(|x| {
                // JS `elem & 0x7f`/`& 0x80` see only low bits; ToInt32 low
                // byte == value mod 256 for any JS number.
                let n = js_to_number(x);
                if !n.is_finite() {
                    Some(0u8)
                } else {
                    Some((n.trunc().rem_euclid(256.0)) as u8)
                }
            })
            .collect();
    }
    None
}

/// Offset argument: JS number → canonical index. Only non-negative
/// integers are representable as `usize`.
fn offset_arg(v: &Value) -> Option<usize> {
    let n = js_to_number(v);
    if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n < 9_007_199_254_740_992.0 {
        Some(n as usize)
    } else {
        None
    }
}

/// LEN-payload argument: JS string→UTF-8, bytes→raw, anything else→empty.
fn len_payload_arg(v: &Value) -> Option<Vec<u8>> {
    if let Some(u) = string_units(v) {
        return units_to_string(&u).map(|s| s.into_bytes());
    }
    if let Some(b) = bytes_of(v) {
        return Some(b);
    }
    // number/bool/null/plain object/array → JS `Vec::new()` empty payload.
    Some(Vec::new())
}

fn field_value_arg(wire: u8, v: &Value) -> Option<FieldValue> {
    match wire {
        0 => varint_value_arg(v).map(FieldValue::Varint),
        1 => Some(FieldValue::Fixed64(js_to_number(v))),
        2 => len_payload_arg(v).map(FieldValue::Len),
        _ => None,
    }
}

fn wire_type_arg(v: &Value) -> Option<u8> {
    // JS compares `wireType === WIRE_TYPE.X` — only real numbers 0/1/2/5
    // reach a branch; every other value returns [].
    match v {
        Value::Number(n) => {
            let x = n.as_f64()?;
            if x == 0.0 {
                Some(0)
            } else if x == 1.0 {
                Some(1)
            } else if x == 2.0 {
                Some(2)
            } else if x == 5.0 {
                Some(5)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn field_number_arg(v: &Value) -> Option<u32> {
    // JS to_int32(fieldNum) then `(fnum << 3) | wireType` as i32 — the tag
    // must stay a non-negative i32 for the typed u32 path.
    let n = js_to_number(v);
    if !n.is_finite() {
        return None;
    }
    let t = n.trunc().rem_euclid(4_294_967_296.0) as i64 as i32;
    if (0..536_870_912).contains(&t) {
        Some(t as u32)
    } else {
        None
    }
}

fn string_arg(v: &Value) -> Option<String> {
    string_units(v).and_then(|u| units_to_string(&u))
}

// ---- expected-value builders ------------------------------------------------------

/// JS `decodeField`/`decodeMessage` emit `{"$bytes":[...]}` for LEN-wire
/// payloads but a *plain* array for FIXED32/FIXED64 wire values (raw
/// `slice` result); `null` for group/unknown wires.
fn wire_value_json(wire: Option<i32>, w: &WireValue) -> Value {
    match w {
        WireValue::Varint(n) => json!(n),
        WireValue::Bytes(b) => match wire {
            Some(2) => json!({ "$bytes": b }),
            Some(_) => json!(b),
            None => Value::Null,
        },
        WireValue::Null => Value::Null,
    }
}

fn message_fields_json(m: &cursor_protobuf_rs::MessageFields) -> Value {
    let entries: Vec<Value> = m
        .iter()
        .map(|(fnum, list)| {
            let items: Vec<Value> = list
                .iter()
                .map(|e| {
                    json!({
                        "wireType": e.wire_type,
                        "value": wire_value_json(Some(e.wire_type), &e.value),
                    })
                })
                .collect();
            json!([fnum, items])
        })
        .collect();
    json!({ "$map": entries })
}

fn decoded_field_json(f: &cursor_protobuf_rs::DecodedField) -> Value {
    json!([
        f.field_number.map(Value::from).unwrap_or(Value::Null),
        f.wire_type.map(Value::from).unwrap_or(Value::Null),
        wire_value_json(f.wire_type, &f.value),
        f.offset,
    ])
}

fn extracted_json(r: &cursor_protobuf_rs::ExtractedResponse) -> Value {
    let tool_call = r.tool_call.as_ref().map(|tc| {
        json!({
            "id": tc.id,
            "type": "function",
            "function": { "name": tc.name, "arguments": tc.arguments },
            "isLast": tc.is_last,
        })
    });
    let mut o = json!({
        "text": r.text,
        "error": null,
        "toolCall": tool_call,
        "thinking": r.thinking,
    });
    if let Some(raw) = &r.raw {
        o["raw"] = json!(raw);
    }
    if let Some(e) = &r.decode_error {
        o["decodeError"] = json!(e);
    }
    o
}

fn bytes_json(b: &[u8]) -> Value {
    json!({ "$bytes": b })
}

// ---- replay ------------------------------------------------------------------------

#[test]
fn recorded_cases_replay() {
    let corpus = include_str!("../cases.jsonl");
    let mut total = 0usize;
    let mut replayed = 0usize;
    let mut skipped = 0usize;
    let mut mismatches = 0usize;

    for line in corpus.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line).unwrap();
        let fn_name = case["fn"].as_str().unwrap();
        let args = case["args"].as_array().unwrap();
        let expected = match case.get("ok") {
            Some(v) => v.clone(),
            None => {
                skipped += 1; // recorded JS throw — typed API is infallible
                continue;
            }
        };

        let actual: Option<Value> = (|| {
            let a = |i: usize| args.get(i);
            match fn_name {
                "encodeVarint" => {
                    let v = varint_value_arg(a(0)?)?;
                    Some(bytes_json(&encode_varint(v)))
                }
                "encodeField" => {
                    let fnn = field_number_arg(a(0)?)?;
                    let wt = wire_type_arg(a(1)?)?;
                    let val = field_value_arg(wt, a(2)?)?;
                    let wt_enum = match wt {
                        0 => WireType::Varint,
                        1 => WireType::Fixed64,
                        2 => WireType::Len,
                        _ => return None, // 5 → JS returns [] — unrepresentable
                    };
                    Some(bytes_json(&encode_field(fnn, wt_enum, &val)))
                }
                "decodeVarint" => {
                    // JS reports the raw f64 position — `-0`/fractional
                    // positions have no `usize` representation.
                    if !expected.get(1).is_some_and(|v| v.as_u64().is_some()) {
                        return None;
                    }
                    let buf = buffer_arg(a(0)?)?;
                    let off = offset_arg(a(1)?)?;
                    let (v, pos) = decode_varint(&buf, off);
                    Some(json!([v, pos]))
                }
                "decodeField" => {
                    if !expected.get(3).is_some_and(|v| v.as_u64().is_some()) {
                        return None;
                    }
                    let buf = buffer_arg(a(0)?)?;
                    let off = offset_arg(a(1)?)?;
                    Some(decoded_field_json(&decode_field(&buf, off)))
                }
                "decodeMessage" => {
                    let buf = buffer_arg(a(0)?)?;
                    Some(message_fields_json(&decode_message(&buf)))
                }
                "extractTextFromResponse" => {
                    let buf = buffer_arg(a(0)?)?;
                    Some(extracted_json(&extract_text_from_response(&buf)))
                }
                "encodeInstruction" => {
                    let arg = a(0)?;
                    if !js_truthy(arg) {
                        // Falsy → JS returns empty bytes; "" models it.
                        return Some(bytes_json(&encode_instruction("")));
                    }
                    let s = string_arg(arg)?; // truthy non-string → skip
                    Some(bytes_json(&encode_instruction(&s)))
                }
                "encodeModel" => {
                    // Non-string args encode identically to "" (empty LEN
                    // payload); only non-UTF-8 $bytes/$buffer args diverge.
                    let s = match a(0)? {
                        Value::String(_) => string_arg(a(0)?)?,
                        v if bytes_of(v).is_some() => {
                            let b = bytes_of(v)?;
                            String::from_utf8(b).ok()?
                        }
                        _ => String::new(),
                    };
                    Some(bytes_json(&encode_model(&s)))
                }
                "encodeCursorSetting" => Some(bytes_json(&encode_cursor_setting())),
                "encodeMessageId" => {
                    let mid = match a(0)? {
                        Value::String(_) => string_arg(a(0)?)?,
                        v if bytes_of(v).is_some() => String::from_utf8(bytes_of(v)?).ok()?,
                        _ => String::new(),
                    };
                    let role_n = js_to_number(a(1)?);
                    let role = varint_arg(role_n)?;
                    let summary = match a(2) {
                        Some(s) if js_truthy(s) => {
                            // Truthy string → include; truthy non-string →
                            // JS emits an empty LEN payload — unrepresentable.
                            if matches!(s, Value::String(_)) {
                                Some(string_arg(s)?)
                            } else {
                                return None;
                            }
                        }
                        _ => None,
                    };
                    Some(bytes_json(&encode_message_id(
                        &mid,
                        u32::try_from(role).ok()?,
                        summary.as_deref(),
                    )))
                }
                _ => return None, // scaffold/JS-only export
            }
        })();

        match actual {
            None => skipped += 1,
            Some(act) => {
                if act == expected {
                    replayed += 1;
                } else {
                    mismatches += 1;
                    if mismatches <= 10 {
                        eprintln!(
                            "MISMATCH {fn_name} args={}\n  expected={expected}\n  actual={act}",
                            serde_json::to_string(args).unwrap()
                        );
                    }
                }
            }
        }
    }

    eprintln!(
        "recorded: total={total} replayed={replayed} skipped={skipped} mismatches={mismatches}"
    );
    assert_eq!(mismatches, 0);
    // The corpus is dominated by js_only builders (~900 cases) and fuzz
    // args with no typed representation; ~200 faithful replays is the
    // honest ceiling for the converted codec primitives.
    assert!(
        replayed >= 150,
        "expected broad replay coverage, got {replayed}"
    );
}
