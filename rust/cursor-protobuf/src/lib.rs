//! Real Rust API for the Cursor ConnectRPC protobuf codec — the pure codec
//! slice of 9router `open-sse/utils/cursorProtobuf.js`.
//!
//! Migrated off the rust-anything JS-semantics scaffold: protobuf wire
//! primitives over `&[u8]`/`Vec<u8>` with typed structs — no
//! `serde_json::Value`, no JS-semantics engine in the default build.
//!
//! Converted exports (11 of the 22 scaffold exports):
//!
//! | JS export | Rust API |
//! |-----------|----------|
//! | `encodeVarint` | [`encode_varint`] |
//! | `encodeField` | [`encode_field`] + [`WireType`] + [`FieldValue`] |
//! | `decodeVarint` | [`decode_varint`] |
//! | `decodeField` | [`decode_field`] + [`DecodedField`] + [`WireValue`] |
//! | `decodeMessage` | [`decode_message`] + [`MessageFields`] |
//! | `extractTextFromResponse` | [`extract_text_from_response`] + [`ExtractedResponse`] |
//! | `encodeInstruction` | [`encode_instruction`] |
//! | `encodeModel` | [`encode_model`] |
//! | `encodeCursorSetting` | [`encode_cursor_setting`] |
//! | `encodeMessageId` | [`encode_message_id`] |
//!
//! **Still scaffold/JS** (see `docs/migration/incoming/cursor-protobuf.md`):
//! `encodeMessage`, `encodeMcpTool`, `encodeToolResult`,
//! `buildToolResultRequest`, `encodeAgentValue`, `decodeAgentValue`,
//! `encodeMcpToolDefinition`, `encodeMcpTools`, `decodeMcpArgs`,
//! `encodeMcpResultSuccess`, `encodeMcpResultError`,
//! `encodeMcpResultToolNotFound` — arbitrary-JSON tool/MCP payload builders
//! entangled with V8-exact `JSON.stringify` and JS coercion. The
//! uuid/zlib/env-bound request builders (`encodeMetadata`,
//! `encodeRequest`, `buildChatRequest`, `generateCursorBody`,
//! `generateToolResultBody`, `wrapConnectRPCFrame`,
//! `parseConnectRPCFrame`) were already JS-only.
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md §5):
//! - **`encode_varint` is a full u64 LEB128.** The JS original ran its loop
//!   on an f64 with `ToUint32`/`ToInt32` bitwise ops, which truncates
//!   inputs to 32 bits (and produces extra tail bytes for inputs ≥ 2³²).
//!   Cursor field numbers, lengths and enum values are all ≪ 2³², where
//!   the encodings are identical. Negative/BigInt JS inputs are
//!   unrepresentable.
//! - **`decode_varint`/`decode_field` keep JS int32 semantics.** The JS
//!   `result |= (b & 0x7f) << (shift & 31)` accumulates into a signed
//!   int32, so varints ≥ 2³¹ decode to negative `i32` values — preserved
//!   deliberately (the tag/field decode depends on it).
//! - **Offsets are `usize`.** JS accepted arbitrary numbers (negative,
//!   fractional, ≥ 2³²) with quirky `CanonicalNumericIndexString`
//!   semantics; the typed API takes/returns `usize`. A malformed LEN field
//!   with negative length can produce a negative JS `pos`; the typed API
//!   saturates the returned offset at 0 (documented; well-formed cursor
//!   payloads never hit this).
//! - **`encode_field` FIXED32 quirk preserved.** The JS original returns an
//!   empty byte string for wire type 5 (no tag) — [`WireType::Fixed32`]
//!   reproduces that rather than "fixing" it.
//! - **String/bytes coercion is the caller's job.** JS `encodeField` LEN
//!   accepted JS strings (UTF-16 → UTF-8) and Uint8Array/Buffer; the typed
//!   [`FieldValue::Len`] takes the final `Vec<u8>`.
//!
//! ## Transition artifacts
//!
//! `src/{js,utf16,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default `napi-compat`
//! feature so `index.cjs` / `js/9router/.../cursorProtobuf.js` keep working
//! during the JS→Rust transition. Slated for deletion — see `Cargo.toml`.

/// Protobuf wire types (the `WIRE_TYPE` constants in the JS original).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WireType {
    Varint = 0,
    Fixed64 = 1,
    Len = 2,
    Fixed32 = 5,
}

/// `encodeVarint(value)` — unsigned LEB128. See crate docs for the JS
/// uint32-truncation divergence (identical for all values < 2³²).
pub fn encode_varint(value: u64) -> Vec<u8> {
    let mut v = value;
    let mut out = Vec::new();
    while v >= 0x80 {
        out.push(((v & 0x7F) | 0x80) as u8);
        v >>= 7;
    }
    out.push((v & 0x7F) as u8);
    out
}

/// The payload half of [`encode_field`]. The variant used for a mismatched
/// wire type follows the JS coercion rules (documented per accessor).
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    /// VARINT payload.
    Varint(u64),
    /// LEN payload — already-encoded bytes (JS string→UTF-8,
    /// Uint8Array/Buffer→raw bytes is the caller's responsibility).
    Len(Vec<u8>),
    /// FIXED64 payload — IEEE-754 little-endian f64.
    Fixed64(f64),
}

impl FieldValue {
    /// Value read as a varint payload. `Len` models a JS object → `NaN` → 0.
    fn varint(&self) -> u64 {
        match self {
            FieldValue::Varint(v) => *v,
            // JS `js_to_number(Fixed64-as-number)` is the f64 itself; small
            // integral values match `as u64`. See crate-doc divergence note.
            FieldValue::Fixed64(f) => *f as u64,
            FieldValue::Len(_) => 0,
        }
    }

    /// Value read as a LEN payload. Non-bytes JS values encode as empty.
    fn len_bytes(&self) -> Vec<u8> {
        match self {
            FieldValue::Len(b) => b.clone(),
            _ => Vec::new(),
        }
    }

    /// Value read as a FIXED64 payload. `Len` models JS `NaN`.
    fn fixed64(&self) -> f64 {
        match self {
            FieldValue::Fixed64(f) => *f,
            FieldValue::Varint(v) => *v as f64,
            FieldValue::Len(_) => f64::NAN,
        }
    }
}

/// `encodeField(fieldNum, wireType, value)` → encoded bytes.
///
/// INFALLIBLE in the typed API: the JS original only threw on BigInt
/// operands, which are unrepresentable. Returns an empty `Vec` for
/// [`WireType::Fixed32`] — the JS quirk (it computed the tag then returned
/// `[]`), preserved deliberately.
pub fn encode_field(field_number: u32, wire_type: WireType, value: &FieldValue) -> Vec<u8> {
    if wire_type == WireType::Fixed32 {
        // JS quirk: FIXED32 falls through every branch and returns [].
        return Vec::new();
    }
    let tag = ((field_number as u64) << 3) | (wire_type as u64);
    let mut out = encode_varint(tag);
    match wire_type {
        WireType::Varint => out.extend(encode_varint(value.varint())),
        WireType::Len => {
            let data = value.len_bytes();
            out.extend(encode_varint(data.len() as u64));
            out.extend_from_slice(&data);
        }
        WireType::Fixed64 => out.extend_from_slice(&value.fixed64().to_le_bytes()),
        WireType::Fixed32 => unreachable!(),
    }
    out
}

/// `decodeVarint(buffer, offset)` → `(value, new_offset)`.
///
/// JS int32 semantics preserved: the accumulator is a signed `i32` with
/// `(b & 0x7f) << (shift & 31)`, so varints ≥ 2³¹ wrap negative. Reads at
/// most to end-of-buffer; an offset past the end returns `(0, offset)`.
pub fn decode_varint(data: &[u8], offset: usize) -> (i32, usize) {
    let (value, pos) = decode_varint_at(data, offset as i64);
    (value, usize::try_from(pos).unwrap_or(0))
}

/// Internal varint decode on a signed position (JS `pos` is an f64 that
/// can go negative via malformed lengths — `i64` reproduces that).
fn decode_varint_at(data: &[u8], pos: i64) -> (i32, i64) {
    let len = data.len() as i64;
    let mut pos = pos;
    let mut result: i32 = 0;
    let mut shift: u32 = 0;
    // `pos < buffer.length`; NaN impossible on i64.
    while pos < len {
        // `buffer[pos]` — JS CanonicalNumericIndexString + `& 0x7f`/`& 0x80`.
        let b = byte_at(data, pos);
        result |= (b & 0x7F) << (shift & 31);
        pos += 1;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    (result, pos)
}

/// `buffer[pos]` for the byte-indexable case: out-of-range/negative/
/// ≥ 2³²-1 positions read as 0 (JS `undefined & mask` → 0).
fn byte_at(data: &[u8], pos: i64) -> i32 {
    if pos < 0 || pos >= data.len() as i64 || pos >= 4_294_967_295 {
        return 0;
    }
    data[pos as usize] as i32
}

/// The decoded value half of [`decode_field`].
#[derive(Debug, Clone, PartialEq)]
pub enum WireValue {
    /// VARINT field — JS number (i32, may be negative).
    Varint(i32),
    /// LEN / FIXED32 / FIXED64 field payload bytes.
    Bytes(Vec<u8>),
    /// Unknown wire type (JS `null` value) or the early-exit field.
    Null,
}

/// `decodeField(buffer, offset)` result — `[fieldNum, wireType, value, pos]`
/// in the JS original.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedField {
    /// `None` models the JS `null` early return (`offset >= data.len()`).
    pub field_number: Option<i32>,
    /// `None` only together with `field_number: None`.
    pub wire_type: Option<i32>,
    pub value: WireValue,
    /// Position after this field. Saturates at 0 if the JS `pos` would
    /// have gone negative (malformed negative-length LEN field).
    pub offset: usize,
}

/// `decodeField(buffer, offset)`.
///
/// INFALLIBLE for `&[u8]` input: the JS error paths all require BigInt or
/// non-indexable receivers. Returns the JS `[null, null, null, offset]`
/// early-exit as `field_number: None`.
pub fn decode_field(data: &[u8], offset: usize) -> DecodedField {
    let f = decode_field_at(data, offset as i64);
    DecodedField {
        field_number: f.field_number,
        wire_type: f.wire_type,
        value: f.value,
        offset: usize::try_from(f.pos).unwrap_or(0),
    }
}

struct FieldAt {
    field_number: Option<i32>,
    wire_type: Option<i32>,
    value: WireValue,
    pos: i64,
}

fn decode_field_at(data: &[u8], pos: i64) -> FieldAt {
    let len = data.len() as i64;
    // `offset >= buffer.length` → [null, null, null, offset].
    if pos >= len {
        return FieldAt {
            field_number: None,
            wire_type: None,
            value: WireValue::Null,
            pos,
        };
    }
    let (tag, pos1) = decode_varint_at(data, pos);
    let field_num = tag >> 3;
    let wire_type = tag & 0x07;

    let (value, new_pos): (WireValue, i64) = if wire_type == 0 {
        let (v, p) = decode_varint_at(data, pos1);
        (WireValue::Varint(v), p)
    } else if wire_type == 2 {
        let (lv, pos2) = decode_varint_at(data, pos1);
        // `pos = pos2 + length`; `buffer.slice(pos2, pos)` with JS
        // ToIntegerOrInfinity clamp + swap-on-reversed semantics.
        let end = pos2 + lv as i64;
        let (bi, ei) = sorted_slice(pos2, end, len);
        (
            WireValue::Bytes(data[bi..ei].to_vec()),
            end,
        )
    } else if wire_type == 1 {
        let end = pos1 + 8;
        let (bi, ei) = sorted_slice(pos1, end, len);
        (
            WireValue::Bytes(data[bi..ei].to_vec()),
            end,
        )
    } else if wire_type == 5 {
        let end = pos1 + 4;
        let (bi, ei) = sorted_slice(pos1, end, len);
        (
            WireValue::Bytes(data[bi..ei].to_vec()),
            end,
        )
    } else {
        (WireValue::Null, pos1)
    };

    FieldAt {
        field_number: Some(field_num),
        wire_type: Some(wire_type),
        value,
        pos: new_pos,
    }
}

/// JS `.slice(begin, end)` index pair: ToIntegerOrInfinity + clamp, then
/// swap when reversed. Returns usize-safe indices.
fn sorted_slice(begin: i64, end: i64, len: i64) -> (usize, usize) {
    let bi = slice_idx(begin as f64, len as f64);
    let ei = slice_idx(end as f64, len as f64);
    if bi <= ei { (bi, ei) } else { (ei, bi) }
}

/// TypedArray/String `.slice` index coercion (ToIntegerOrInfinity + clamp).
fn slice_idx(x: f64, len: f64) -> usize {
    if x.is_nan() {
        return 0;
    }
    let t = x.trunc();
    let c = if t < 0.0 {
        (len + t).max(0.0)
    } else {
        t.min(len)
    };
    c.max(0.0) as usize
}

/// One `(wireType, value)` entry of a decoded field — JS
/// `{wireType, value}` object.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldEntry {
    pub wire_type: i32,
    pub value: WireValue,
}

/// `decodeMessage(data)` result — the JS `Map` fieldNum →
/// `[{wireType, value}, …]` in first-seen insertion order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageFields {
    fields: Vec<(i32, Vec<FieldEntry>)>,
}

impl MessageFields {
    /// All `(wireType, value)` entries for `field_number`, in wire order.
    pub fn get(&self, field_number: i32) -> &[FieldEntry] {
        self.fields
            .iter()
            .find(|(k, _)| *k == field_number)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[])
    }

    /// Iterate `(field_number, entries)` in JS Map insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (i32, &[FieldEntry])> {
        self.fields.iter().map(|(k, v)| (*k, v.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// Ordered decode of a protobuf message into [`MessageFields`].
///
/// Equivalent to the JS `decodeMessage` for byte input (the scaffold's two
/// decode paths converge for `Uint8Array`/`Buffer` receivers — string/array
/// receivers are unrepresentable). Faithfully reproduces the original's
/// non-termination on inputs whose LEN length regresses `pos`.
pub fn decode_message(data: &[u8]) -> MessageFields {
    let len = data.len() as i64;
    let mut fields: Vec<(i32, Vec<FieldEntry>)> = Vec::new();
    let mut pos = 0i64;
    // Faithful to orig: a regressing pos non-terminates identically.
    while pos < len {
        let f = decode_field_at(data, pos);
        let Some(fnum) = f.field_number else { break };
        let entry = FieldEntry {
            wire_type: f.wire_type.unwrap_or(0),
            value: f.value,
        };
        if let Some(slot) = fields.iter_mut().find(|(k, _)| *k == fnum) {
            slot.1.push(entry);
        } else {
            fields.push((fnum, vec![entry]));
        }
        pos = f.pos;
    }
    MessageFields { fields }
}

// ---- response extraction ---------------------------------------------------------

const FIELD_TOOL_CALL: i32 = 1;
const FIELD_RESPONSE: i32 = 2;
const FIELD_TOOL_ID: i32 = 3;
const FIELD_TOOL_NAME: i32 = 9;
const FIELD_TOOL_RAW_ARGS: i32 = 10;
const FIELD_TOOL_IS_LAST: i32 = 11;
const FIELD_TOOL_MCP_PARAMS: i32 = 27;
const FIELD_MCP_TOOLS_LIST: i32 = 1;
const FIELD_MCP_NESTED_NAME: i32 = 1;
const FIELD_MCP_NESTED_PARAMS: i32 = 3;
const FIELD_RESPONSE_TEXT: i32 = 1;
const FIELD_THINKING: i32 = 25;
const FIELD_THINKING_TEXT: i32 = 1;

/// First entry's value for a field number (`field_first` in the port).
fn field_first<'a>(fields: &'a [(i32, Vec<FieldEntry>)], num: i32) -> Option<&'a WireValue> {
    fields
        .iter()
        .find(|(k, _)| *k == num)
        .and_then(|(_, v)| v.first())
        .map(|e| &e.value)
}

/// Re-interpret a decoded value as the byte stream a nested `decodeMessage`
/// would see (`dval_bytes` in the port).
fn wire_bytes(w: &WireValue) -> Result<Vec<u8>, String> {
    match w {
        WireValue::Bytes(b) => Ok(b.clone()),
        // JS DVal::Num → empty byte stream.
        WireValue::Varint(_) => Ok(Vec::new()),
        WireValue::Null => {
            Err("TypeError: Cannot read properties of null (reading 'length')".into())
        }
    }
}

/// `new TextDecoder().decode(value)` — only byte values decode.
fn text_of(w: &WireValue) -> Result<String, String> {
    match w {
        WireValue::Bytes(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        _ => Err(
            "TypeError: The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.".into(),
        ),
    }
}

/// A tool call extracted from a `StreamUnifiedChatResponseWithTools`
/// TOOL_CALL field — the JS `{id, type:"function", function:{name,
/// arguments}, isLast}` object, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON arguments string (`"{}"` when empty, like the JS original).
    pub arguments: String,
    pub is_last: bool,
}

/// `extractTextFromResponse(payload)` result. On decode failure the JS
/// original returns `{text:null, error:null, toolCall:null, thinking:null,
/// raw:<base64>, decodeError:<msg>}` — modeled by `raw`/`decode_error`
/// being `Some` (the constant-null `error` key is omitted).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractedResponse {
    pub text: Option<String>,
    pub tool_call: Option<ToolCall>,
    pub thinking: Option<String>,
    /// base64 of the input payload — only on decode error.
    pub raw: Option<String>,
    /// JS exception message (prefix-stripped) — only on decode error.
    pub decode_error: Option<String>,
}

fn extract_tool_call(data: &[u8]) -> Result<Option<ToolCall>, String> {
    let fields = decode_message(data);
    let raw_fields = fields.fields.as_slice();

    let mut tool_call_id = String::new();
    let mut tool_name = String::new();
    let mut raw_args = String::new();
    let mut is_last = false;

    if let Some(w) = field_first(raw_fields, FIELD_TOOL_ID) {
        let full = text_of(w)?;
        tool_call_id = full.split('\n').next().unwrap_or("").to_string();
    }
    if let Some(w) = field_first(raw_fields, FIELD_TOOL_NAME) {
        tool_name = text_of(w)?;
    }
    if let Some(w) = field_first(raw_fields, FIELD_TOOL_IS_LAST) {
        is_last = match w {
            WireValue::Varint(n) => *n != 0,
            _ => true,
        };
    }
    if let Some(w) = field_first(raw_fields, FIELD_TOOL_MCP_PARAMS) {
        // Inner try/catch in JS swallows decode/TextDecoder errors here.
        let mcp = (|| -> Result<(), String> {
            let inner = decode_message(&wire_bytes(w)?);
            if let Some(tl) = field_first(inner.fields.as_slice(), FIELD_MCP_TOOLS_LIST) {
                let tool = decode_message(&wire_bytes(tl)?);
                if let Some(n) = field_first(tool.fields.as_slice(), FIELD_MCP_NESTED_NAME) {
                    tool_name = text_of(n)?;
                }
                if let Some(pr) =
                    field_first(tool.fields.as_slice(), FIELD_MCP_NESTED_PARAMS)
                {
                    raw_args = text_of(pr)?;
                }
            }
            Ok(())
        })();
        let _ = mcp;
    }
    if raw_args.is_empty()
        && let Some(w) = field_first(raw_fields, FIELD_TOOL_RAW_ARGS)
    {
        raw_args = text_of(w)?;
    }
    if !tool_call_id.is_empty() && !tool_name.is_empty() {
        return Ok(Some(ToolCall {
            id: tool_call_id,
            name: tool_name,
            arguments: if raw_args.is_empty() {
                "{}".into()
            } else {
                raw_args
            },
            is_last,
        }));
    }
    Ok(None)
}

fn extract_text_and_thinking(
    data: &[u8],
) -> Result<(Option<String>, Option<String>), String> {
    let fields = decode_message(data);
    let raw_fields = fields.fields.as_slice();
    let mut text = None;
    let mut thinking = None;
    if let Some(w) = field_first(raw_fields, FIELD_RESPONSE_TEXT) {
        text = Some(text_of(w)?);
    }
    if let Some(w) = field_first(raw_fields, FIELD_THINKING) {
        // Inner try/catch in JS swallows errors here.
        let inner = (|| -> Option<String> {
            let m = decode_message(&wire_bytes(w).ok()?);
            field_first(m.fields.as_slice(), FIELD_THINKING_TEXT)
                .and_then(|t| text_of(t).ok())
        })();
        thinking = inner;
    }
    Ok((text, thinking))
}

fn empty_response() -> ExtractedResponse {
    ExtractedResponse::default()
}

/// `extractTextFromResponse(payload)` — decode a
/// `StreamUnifiedChatResponseWithTools` payload into text / tool call /
/// thinking. Never fails: decode errors produce `decode_error` + `raw`
/// (base64 of the input), matching the JS catch path.
pub fn extract_text_from_response(payload: &[u8]) -> ExtractedResponse {
    let result = (|| -> Result<ExtractedResponse, String> {
        let fields = decode_message(payload);
        let raw_fields = fields.fields.as_slice();

        if let Some(w) = field_first(raw_fields, FIELD_TOOL_CALL) {
            // extractToolCall(decodeMessage(value)) — Null value throws on
            // `.length` in JS.
            if matches!(w, WireValue::Null) {
                return Err(
                    "TypeError: Cannot read properties of null (reading 'length')".into()
                );
            }
            if let Some(tc) = extract_tool_call(&wire_bytes(w)?)? {
                return Ok(ExtractedResponse {
                    tool_call: Some(tc),
                    ..empty_response()
                });
            }
        }
        if let Some(w) = field_first(raw_fields, FIELD_RESPONSE) {
            if matches!(w, WireValue::Null) {
                return Err(
                    "TypeError: Cannot read properties of null (reading 'length')".into()
                );
            }
            let (text, thinking) = extract_text_and_thinking(&wire_bytes(w)?)?;
            // JS: `if (text || thinking)` — empty strings are falsy.
            let text_truthy = text.as_deref().is_some_and(|t| !t.is_empty());
            let thinking_truthy = thinking.as_deref().is_some_and(|t| !t.is_empty());
            if text_truthy || thinking_truthy {
                return Ok(ExtractedResponse {
                    text,
                    thinking,
                    ..empty_response()
                });
            }
        }
        Ok(empty_response())
    })();

    match result {
        Ok(r) => r,
        Err(e) => {
            // catch: raw = Buffer.from(payload).toString("base64") — for a
            // &[u8] receiver that is the payload itself.
            let msg = e
                .strip_prefix("TypeError [ERR_INVALID_ARG_TYPE]: ")
                .or_else(|| e.strip_prefix("TypeError: "))
                .or_else(|| e.strip_prefix("RangeError [ERR_OUT_OF_RANGE]: "))
                .unwrap_or(&e)
                .to_string();
            ExtractedResponse {
                raw: Some(b64_encode(payload)),
                decode_error: Some(msg),
                ..empty_response()
            }
        }
    }
}

/// Standard base64 with padding (`Buffer.toString("base64")`).
fn b64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// ---- simple message-part builders -------------------------------------------------

fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

fn len_field(field_number: u32, data: &[u8]) -> Vec<u8> {
    encode_field(
        field_number,
        WireType::Len,
        &FieldValue::Len(data.to_vec()),
    )
}

fn varint_field(field_number: u32, value: u64) -> Vec<u8> {
    encode_field(field_number, WireType::Varint, &FieldValue::Varint(value))
}

/// `encodeInstruction(text)` — `field 1 LEN` of the instruction text, or
/// empty bytes for an empty string (JS falsy). Non-string JS inputs are
/// unrepresentable (see crate docs).
pub fn encode_instruction(text: &str) -> Vec<u8> {
    if text.is_empty() {
        Vec::new()
    } else {
        len_field(1, text.as_bytes())
    }
}

/// `encodeModel(modelName)` — `field 1 LEN` model name + `field 4 LEN`
/// empty (the JS original's fixed shape).
pub fn encode_model(model_name: &str) -> Vec<u8> {
    concat(&[len_field(1, model_name.as_bytes()), len_field(4, &[])])
}

/// `encodeCursorSetting()` — the fixed `cursor\aisettings` payload.
pub fn encode_cursor_setting() -> Vec<u8> {
    let unknown6 = concat(&[len_field(1, &[]), len_field(2, &[])]);
    concat(&[
        len_field(1, b"cursor\\aisettings"),
        len_field(3, &[]),
        len_field(6, &unknown6),
        varint_field(8, 1),
        varint_field(9, 1),
    ])
}

/// `encodeMessageId(messageId, role, summaryId)` — `field 1 LEN` id,
/// optional `field 2 LEN` summary (omitted when absent **or** empty — JS
/// falsy), `field 3 VARINT` role.
pub fn encode_message_id(message_id: &str, role: u32, summary_id: Option<&str>) -> Vec<u8> {
    let mut parts = vec![len_field(1, message_id.as_bytes())];
    if let Some(s) = summary_id
        && !s.is_empty()
    {
        parts.push(len_field(2, s.as_bytes()));
    }
    parts.push(varint_field(3, role as u64));
    concat(&parts)
}

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------

#[cfg(feature = "napi-compat")]
pub mod js;
#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod utf16;
