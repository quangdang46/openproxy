//! Typed unit tests for the cursor-protobuf codec — wire round-trips and
//! response extraction the recorded corpus under-covers.

use cursor_protobuf_rs::{
    decode_field, decode_message, decode_varint, encode_cursor_setting, encode_field,
    encode_instruction, encode_message_id, encode_model, encode_varint,
    extract_text_from_response, FieldValue, WireType, WireValue,
};

fn varint(v: u64) -> Vec<u8> {
    encode_varint(v)
}

fn field(num: u32, wt: WireType, v: FieldValue) -> Vec<u8> {
    encode_field(num, wt, &v)
}

fn len_field(num: u32, data: &[u8]) -> Vec<u8> {
    field(num, WireType::Len, FieldValue::Len(data.to_vec()))
}

#[test]
fn varint_roundtrip_boundaries() {
    for v in [0u64, 1, 127, 128, 255, 300, 16383, 16384, u32::MAX as u64] {
        let bytes = varint(v);
        // decode_varint is int32-bound; values < 2^31 round-trip exactly.
        if v < 0x8000_0000 {
            let (got, next) = decode_varint(&bytes, 0);
            assert_eq!(got as u64, v, "varint({v})");
            assert_eq!(next, bytes.len());
        }
    }
    assert_eq!(varint(0), vec![0]);
    assert_eq!(varint(300), vec![0xAC, 0x02]);
    assert_eq!(varint(128), vec![0x80, 0x01]);
}

#[test]
fn varint_decode_int32_wrap() {
    // JS int32 accumulator: 0xFFFFFFFF varint → -1.
    let bytes = varint(0xFFFF_FFFF);
    let (v, pos) = decode_varint(&bytes, 0);
    assert_eq!(v, -1);
    assert_eq!(pos, 5);
    // Truncated read at end-of-buffer returns partial result.
    let (v2, p2) = decode_varint(&[0x80], 0);
    assert_eq!(v2, 0);
    assert_eq!(p2, 1);
    // Offset past end → (0, offset).
    assert_eq!(decode_varint(&[1], 5), (0, 5));
}

#[test]
fn encode_field_shapes() {
    // VARINT field 1 = 150 → tag 0x08, varint.
    assert_eq!(
        field(1, WireType::Varint, FieldValue::Varint(150)),
        vec![0x08, 0x96, 0x01]
    );
    // LEN field 2 "hi" → tag 0x12, len 2.
    assert_eq!(
        field(2, WireType::Len, FieldValue::Len(b"hi".to_vec())),
        vec![0x12, 0x02, b'h', b'i']
    );
    // FIXED64 field 3 = 1.0 → tag 0x19 + 8 LE bytes.
    let mut expect = vec![0x19];
    expect.extend_from_slice(&1.0f64.to_le_bytes());
    assert_eq!(
        field(3, WireType::Fixed64, FieldValue::Fixed64(1.0)),
        expect
    );
    // FIXED32 quirk: JS returns [] (no tag).
    assert_eq!(
        field(4, WireType::Fixed32, FieldValue::Varint(1)),
        Vec::<u8>::new()
    );
}

#[test]
fn decode_field_varint_len_fixed() {
    let mut buf = field(1, WireType::Varint, FieldValue::Varint(7));
    buf.extend(field(2, WireType::Len, FieldValue::Len(b"ab".to_vec())));
    buf.extend(field(3, WireType::Fixed64, FieldValue::Fixed64(2.0)));

    let f1 = decode_field(&buf, 0);
    assert_eq!(f1.field_number, Some(1));
    assert_eq!(f1.wire_type, Some(0));
    assert_eq!(f1.value, WireValue::Varint(7));
    assert_eq!(f1.offset, 2);

    let f2 = decode_field(&buf, f1.offset);
    assert_eq!(f2.field_number, Some(2));
    assert_eq!(f2.value, WireValue::Bytes(b"ab".to_vec()));
    assert_eq!(f2.offset, 6);

    let f3 = decode_field(&buf, f2.offset);
    assert_eq!(f3.field_number, Some(3));
    assert_eq!(f3.value, WireValue::Bytes(2.0f64.to_le_bytes().to_vec()));
    assert_eq!(f3.offset, buf.len());

    // Past end → null field.
    let f4 = decode_field(&buf, buf.len());
    assert_eq!(f4.field_number, None);
    assert_eq!(f4.wire_type, None);
    assert_eq!(f4.value, WireValue::Null);
}

#[test]
fn decode_message_groups_and_order() {
    let mut buf = field(1, WireType::Varint, FieldValue::Varint(1));
    buf.extend(field(2, WireType::Len, FieldValue::Len(b"x".to_vec())));
    buf.extend(field(1, WireType::Varint, FieldValue::Varint(2)));
    buf.extend(field(5, WireType::Len, FieldValue::Len(b"yz".to_vec())));

    let m = decode_message(&buf);
    assert_eq!(m.len(), 3);
    assert_eq!(m.get(1).len(), 2);
    assert_eq!(m.get(1)[0].value, WireValue::Varint(1));
    assert_eq!(m.get(1)[1].value, WireValue::Varint(2));
    assert_eq!(m.get(2)[0].value, WireValue::Bytes(b"x".to_vec()));
    assert_eq!(m.get(5)[0].value, WireValue::Bytes(b"yz".to_vec()));
    assert!(m.get(99).is_empty());
    // Insertion order preserved: 1, 2, 5.
    let keys: Vec<i32> = m.iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec![1, 2, 5]);
}

#[test]
fn extract_text_response() {
    // StreamUnifiedChatResponse field 2 (RESPONSE) → inner field 1 text.
    let inner = len_field(1, b"hello");
    let payload = field(2, WireType::Len, FieldValue::Len(inner));
    let out = extract_text_from_response(&payload);
    assert_eq!(out.text.as_deref(), Some("hello"));
    assert!(out.tool_call.is_none());
    assert!(out.decode_error.is_none());
}

#[test]
fn extract_tool_call_response() {
    // TOOL_CALL field 1 → tool message: id(3), name(9), rawArgs(10).
    let mut tc = len_field(3, b"call_1\nmc_2");
    tc.extend(len_field(9, b"my_tool"));
    tc.extend(len_field(10, b"{\"a\":1}"));
    let payload = field(1, WireType::Len, FieldValue::Len(tc));
    let out = extract_text_from_response(&payload);
    let call = out.tool_call.expect("tool call");
    assert_eq!(call.id, "call_1"); // split('\n').next()
    assert_eq!(call.name, "my_tool");
    assert_eq!(call.arguments, "{\"a\":1}");
    assert!(!call.is_last);
}

#[test]
fn extract_empty_and_error_paths() {
    // Empty payload → all-null result.
    let out = extract_text_from_response(&[]);
    assert!(out.text.is_none() && out.tool_call.is_none());
    assert!(out.decode_error.is_none());

    // TOOL_CALL field with Null value → decode error + base64 raw.
    // field 1 wire 0 varint 0 → WireValue::Varint (not Null); craft an
    // unknown-wire-type field instead: tag field1 wire 6.
    let bad = vec![0x0E, 0x00]; // field 1, wire 6 → value Null, pos advances 1
    let out2 = extract_text_from_response(&bad);
    // field_first(TOOL_CALL) → Null → JS throws → decode_error path.
    assert!(out2.decode_error.is_some(), "{out2:?}");
    assert!(out2.raw.is_some());
}

#[test]
fn builders() {
    assert!(encode_instruction("").is_empty());
    assert_eq!(encode_instruction("hi"), vec![0x0A, 0x02, b'h', b'i']);
    // encodeModel = field1 LEN name + field4 LEN empty.
    assert_eq!(
        encode_model("m"),
        vec![0x0A, 0x01, b'm', 0x22, 0x00]
    );
    // encodeCursorSetting is a fixed payload.
    let cs = encode_cursor_setting();
    assert_eq!(cs[0], 0x0A);
    assert_eq!(&cs[2..19], b"cursor\\aisettings");
    // encodeMessageId with/without summary.
    assert_eq!(
        encode_message_id("id", 1, Some("sum")),
        vec![0x0A, 0x02, b'i', b'd', 0x12, 0x03, b's', b'u', b'm', 0x18, 0x01]
    );
    assert_eq!(
        encode_message_id("id", 2, None),
        vec![0x0A, 0x02, b'i', b'd', 0x18, 0x02]
    );
    // Empty summary is JS-falsy → omitted.
    assert_eq!(
        encode_message_id("id", 2, Some("")),
        vec![0x0A, 0x02, b'i', b'd', 0x18, 0x02]
    );
}
