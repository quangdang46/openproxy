//! Coverage for four previously zero-test provider modules, using their
//! typed APIs:
//! qoder_encoding, cursor_protobuf, deepseek_pow, executors_antigravity.
//! Qoder golden vectors captured 2026-12-09 from the JS algorithm in
//! js/9router/open-sse/shared/qoder/encoding.js (inline port in node;
//! the file's export now delegates to the Rust runtime, body disabled).
//! PoW happy paths use DeepSeekHashV1 digests (Keccak-f[1600] with round 0
//! skipped, i.e. 23 rounds — NOT standard SHA3-256; the JS original in
//! js/9router/open-sse/lib/deepseek-pow-hash.js is now a Rust shim, so the
//! vectors were computed from the algorithm parameters in deepseek_pow.rs
//! and cross-checked: the same computation with all 24 rounds reproduces
//! standard SHA3-256 exactly).

mod qoder {
    use openproxy_providers::qoder_encoding::{QODER_CUSTOM_ALPHABET, qoder_encode_body};

    use super::qoder_goldens::GOLDENS;

    #[test]
    fn empty_input_is_empty() {
        assert_eq!(qoder_encode_body(b""), "");
    }

    #[test]
    fn golden_vectors() {
        for (plain, expected) in GOLDENS {
            assert_eq!(
                qoder_encode_body(plain.as_bytes()),
                *expected,
                "input {plain:?}"
            );
        }
    }

    #[test]
    fn length_matches_base64_for_1_to_8() {
        for len in 1..=8usize {
            let out = qoder_encode_body(&vec![b'x'; len]);
            assert_eq!(out.len(), len.div_ceil(3) * 4, "len {len}");
        }
    }

    #[test]
    fn output_alphabet_is_custom_plus_dollar_for_1_to_8() {
        // '=' padding maps to '$'; every other char comes from the custom alphabet.
        for len in 1..=8usize {
            let out = qoder_encode_body(&vec![b'y'; len]);
            for ch in out.chars() {
                let b = ch as u32;
                assert!(
                    b < 128 && (QODER_CUSTOM_ALPHABET.contains(&(b as u8)) || ch == '$'),
                    "len {len}: char {ch:?} outside custom alphabet"
                );
            }
        }
    }

    #[test]
    fn deterministic_and_input_sensitive() {
        assert_eq!(qoder_encode_body(b"repeat"), qoder_encode_body(b"repeat"));
        assert_ne!(qoder_encode_body(b"aaaa"), qoder_encode_body(b"aaab"));
    }
}

mod qoder_goldens {
    /// (plaintext, encoded) pairs from the JS original's algorithm.
    pub const GOLDENS: &[(&str, &str)] = &[
        ("a", "$p$#"),
        ("hi", "$HzP"),
        ("hello", "q$FruHPH"),
        ("hello world!", "YuHpiHq&J(WPHFru"),
        ("{\"model\":\"x\"}", "&*ep$$CLuoByBEmYKtu("),
    ];
}

mod cursor_protobuf {
    use openproxy_providers::cursor_protobuf::{
        FieldValue, WireType, WireValue, decode_field, decode_message, decode_varint, encode_field,
        encode_varint,
    };

    #[test]
    fn varint_byte_exact_small_values() {
        assert_eq!(encode_varint(0), vec![0x00]);
        assert_eq!(encode_varint(127), vec![0x7F]);
        assert_eq!(encode_varint(128), vec![0x80, 0x01]);
        assert_eq!(encode_varint(16384), vec![0x80, 0x80, 0x01]);
    }

    #[test]
    fn varint_roundtrip_up_to_u32_max() {
        // decode_varint is i32-wrapping JS semantics, so roundtrip is
        // asserted through the `as u32` reinterpretation (values < 2^31
        // are exact; u32::MAX wraps to -1).
        for v in [0u64, 1, 127, 128, 16384, u32::MAX as u64] {
            let bytes = encode_varint(v);
            let (decoded, next) = decode_varint(&bytes, 0);
            assert_eq!(decoded as u32 as u64, v, "value {v}");
            assert_eq!(next, bytes.len(), "value {v}");
        }
    }

    #[test]
    fn varint_respects_offset() {
        let mut buf = vec![0xFF];
        buf.extend(encode_varint(300));
        let (decoded, next) = decode_varint(&buf, 1);
        assert_eq!((decoded, next), (300, 3));
    }

    #[test]
    fn truncated_varint_does_not_panic() {
        // Continuation byte then EOF: loop ends at buffer end, no panic.
        let (value, next) = decode_varint(&[0x80], 0);
        assert_eq!((value, next), (0, 1));
        // Empty buffer and past-end offset read 0 at the same offset.
        assert_eq!(decode_varint(&[], 0), (0, 0));
        assert_eq!(decode_varint(&[0x01], 5), (0, 5));
    }

    #[test]
    fn field_roundtrip_len_and_varint() {
        let mut msg = encode_field(1, WireType::Len, &FieldValue::Len(b"hi".to_vec()));
        msg.extend(encode_field(2, WireType::Varint, &FieldValue::Varint(150)));

        let f1 = decode_field(&msg, 0);
        assert_eq!(f1.field_number, Some(1));
        assert_eq!(f1.wire_type, Some(2));
        assert_eq!(f1.value, WireValue::Bytes(b"hi".to_vec()));

        let f2 = decode_field(&msg, f1.offset);
        assert_eq!(f2.field_number, Some(2));
        assert_eq!(f2.wire_type, Some(0));
        assert_eq!(f2.value, WireValue::Varint(150));
        assert_eq!(f2.offset, msg.len());
    }

    #[test]
    fn encode_fixed32_returns_empty_js_quirk() {
        assert!(encode_field(1, WireType::Fixed32, &FieldValue::Varint(1)).is_empty());
    }

    #[test]
    fn message_roundtrip_and_grouping() {
        let mut msg = encode_field(1, WireType::Len, &FieldValue::Len(b"a".to_vec()));
        msg.extend(encode_field(2, WireType::Varint, &FieldValue::Varint(7)));
        msg.extend(encode_field(
            1,
            WireType::Len,
            &FieldValue::Len(b"b".to_vec()),
        ));

        let fields = decode_message(&msg);
        assert_eq!(fields.len(), 2);
        let ones = fields.get(1);
        assert_eq!(ones.len(), 2);
        assert_eq!(ones[0].value, WireValue::Bytes(b"a".to_vec()));
        assert_eq!(ones[1].value, WireValue::Bytes(b"b".to_vec()));
        assert_eq!(fields.get(2)[0].value, WireValue::Varint(7));
        assert!(fields.get(99).is_empty());
        // Insertion order: field 1 seen before field 2.
        let order: Vec<i32> = fields.iter().map(|(n, _)| n).collect();
        assert_eq!(order, vec![1, 2]);
    }

    #[test]
    fn decode_empty_and_past_end_field() {
        assert!(decode_message(&[]).is_empty());
        let f = decode_field(&[0x08, 0x01], 99);
        assert_eq!(f.field_number, None);
        assert_eq!(f.value, WireValue::Null);
        assert_eq!(f.offset, 99);
    }

    #[test]
    fn truncated_len_field_does_not_panic() {
        // Field 1 LEN claiming 5 bytes but only 1 present: slice clamps.
        let f = decode_field(&[0x0A, 0x05, b'x'], 0);
        assert_eq!(f.field_number, Some(1));
        assert_eq!(f.value, WireValue::Bytes(b"x".to_vec()));
        // decode_message on the same bytes terminates (pos jumps past end).
        let fields = decode_message(&[0x0A, 0x05, b'x']);
        assert_eq!(fields.get(1).len(), 1);
    }
}

mod deepseek_pow {
    use openproxy_providers::deepseek_pow::{find_deep_seek_pow_nonce, solve_deep_seek_pow};
    use serde_json::{Value, json};

    // DeepSeekHashV1("salt_123_0") — nonce 0 matches, difficulty 1 solves at once.
    const CHALLENGE_SALT_123: &str =
        "508526b4c1f8138ca3221fd99448aa2d00ba5ec37e603a1d2dc389e56279b281";
    // DeepSeekHashV1("test_42_0") — same trick for the find-nonce happy path.
    const CHALLENGE_TEST_42: &str =
        "53b8e3fdf0abe19b1017ecda048d22e2d43dc20a215ca7642ae08bd6e0405045";

    fn ok_solve() -> Result<Value, String> {
        solve_deep_seek_pow(
            json!("DeepSeekHashV1"),
            json!(CHALLENGE_SALT_123),
            json!("salt"),
            json!(1),
            json!(123),
        )
    }

    #[test]
    fn solve_happy_path_nonce_zero() {
        assert_eq!(ok_solve().unwrap(), json!(0));
    }

    #[test]
    fn find_happy_path_nonce_zero() {
        let nonce = find_deep_seek_pow_nonce(json!("test_42_"), json!(CHALLENGE_TEST_42), json!(1))
            .unwrap();
        assert_eq!(nonce, json!(0));
    }

    #[test]
    fn wrong_algorithm_err() {
        let err = solve_deep_seek_pow(
            json!("OtherAlgo"),
            json!(CHALLENGE_SALT_123),
            json!("salt"),
            json!(1),
            json!(123),
        )
        .unwrap_err();
        assert_eq!(err, "Unsupported DeepSeek PoW algorithm: OtherAlgo");
    }

    #[test]
    fn non_64_hex_challenge_err() {
        for bad in ["xyz", &"a".repeat(63), &"g".repeat(64)] {
            let err = solve_deep_seek_pow(
                json!("DeepSeekHashV1"),
                json!(bad),
                json!("salt"),
                json!(1),
                json!(123),
            )
            .unwrap_err();
            assert_eq!(
                err,
                "DeepSeek PoW challenge must be a 64-character SHA3-256 hex digest"
            );
        }
    }

    #[test]
    fn empty_salt_err() {
        let err = solve_deep_seek_pow(
            json!("DeepSeekHashV1"),
            json!(CHALLENGE_SALT_123),
            json!(""),
            json!(1),
            json!(123),
        )
        .unwrap_err();
        assert_eq!(err, "DeepSeek PoW salt must contain 1-1024 characters");
    }

    #[test]
    fn difficulty_zero_and_over_cap_err() {
        for bad in [0, 250_001] {
            let err = solve_deep_seek_pow(
                json!("DeepSeekHashV1"),
                json!(CHALLENGE_SALT_123),
                json!("salt"),
                json!(bad),
                json!(123),
            )
            .unwrap_err();
            assert_eq!(
                err, "DeepSeek PoW difficulty must be an integer from 1 to 250000",
                "difficulty {bad}"
            );
        }
    }

    #[test]
    fn negative_expiry_err() {
        let err = solve_deep_seek_pow(
            json!("DeepSeekHashV1"),
            json!(CHALLENGE_SALT_123),
            json!("salt"),
            json!(1),
            json!(-1),
        )
        .unwrap_err();
        assert_eq!(
            err,
            "DeepSeek PoW expiry must be a non-negative safe integer"
        );
    }
}

mod antigravity {
    use openproxy_providers::executors_antigravity::{
        REQUEST_BLACKLIST, SanitizedName, is_image_model, parse_image_config,
        sanitize_function_name, strip_blacklisted, uuid_from_seed,
    };
    use serde_json::json;

    #[test]
    fn sanitize_falsy_becomes_unknown() {
        for v in [json!(null), json!(""), json!(0), json!(false)] {
            let name = sanitize_function_name(&v).unwrap();
            assert_eq!(name.as_str(), Some("_unknown"), "input {v}");
        }
    }

    #[test]
    fn sanitize_replaces_and_prefixes() {
        let name = sanitize_function_name(&json!("my func!")).unwrap();
        assert_eq!(name.as_str(), Some("my_func_"));
        // Leading digit gets an underscore prefix.
        let name = sanitize_function_name(&json!("9lives")).unwrap();
        assert_eq!(name.as_str(), Some("_9lives"));
        // Valid chars (incl. . : -) pass through; leading letter needs no prefix.
        let name = sanitize_function_name(&json!("a.b:c-d_e")).unwrap();
        assert_eq!(name.as_str(), Some("a.b:c-d_e"));
        // Truthy non-string throws the V8 message.
        assert_eq!(
            sanitize_function_name(&json!(42)).unwrap_err(),
            "name.replace is not a function"
        );
    }

    #[test]
    fn sanitize_truncates_to_64_units() {
        let name = sanitize_function_name(&json!("a".repeat(100))).unwrap();
        assert_eq!(name.as_str().unwrap().len(), 64);
        assert!(matches!(name, SanitizedName::WellFormed(_)));
    }

    #[test]
    fn strip_blacklisted_removes_all_seven() {
        let mut obj = serde_json::Map::new();
        for key in REQUEST_BLACKLIST {
            obj.insert((*key).into(), json!(1));
        }
        obj.insert("keep".into(), json!("yes"));
        let out = strip_blacklisted(serde_json::Value::Object(obj)).unwrap();
        assert_eq!(out, json!({"keep": "yes"}));
        assert_eq!(REQUEST_BLACKLIST.len(), 7);
    }

    #[test]
    fn strip_blacklisted_null_err_and_primitive_passthrough() {
        assert_eq!(
            strip_blacklisted(json!(null)).unwrap_err(),
            "Cannot convert undefined or null to object"
        );
        assert_eq!(strip_blacklisted(json!("x")).unwrap(), json!("x"));
        assert_eq!(strip_blacklisted(json!(5)).unwrap(), json!(5));
    }

    #[test]
    fn is_image_model_casing_table() {
        for (model, expected) in [
            ("gemini-2.5-flash-image", true),
            ("Gemini-Image", true),
            ("IMAGE-gen", true),
            ("imagen-4", true),
            ("image-generation-model", true),
            ("gpt-4o", false),
            ("text-model", false),
        ] {
            assert_eq!(is_image_model(&json!(model)), expected, "model {model}");
        }
        assert!(!is_image_model(&json!(null)));
        assert!(!is_image_model(&json!("")));
    }

    #[test]
    fn parse_image_config_aspect_ratios() {
        for (model, expected) in [
            ("model-16x9", "16:9"),
            ("model-1920x1080", "16:9"),
            ("model-800x600", "4:3"),
            ("model-1024x1024", "1:1"),
            ("no-resolution", "1:1"),
        ] {
            let cfg = parse_image_config(&json!(model)).unwrap();
            assert_eq!(cfg.aspect_ratio, expected, "model {model}");
            assert_eq!(cfg.to_value(), json!({"aspectRatio": expected}));
        }
        assert!(parse_image_config(&json!(null)).is_err());
        assert!(parse_image_config(&json!(42)).is_err());
    }

    #[test]
    fn uuid_from_seed_deterministic_v4_shape_and_goldens() {
        // Goldens: sha256(seed) first 16 bytes with v4/variant bits, per source doc.
        assert_eq!(
            uuid_from_seed(Some("seed-1")),
            "0eb02673-1d9e-53f8-b051-1f8c18daeb81"
        );
        // Absent/empty seed falls back to "antigravity".
        assert_eq!(uuid_from_seed(None), "ac0a3dfd-6ddd-5209-a2ce-cff6ee5fe65e");
        assert_eq!(uuid_from_seed(Some("")), uuid_from_seed(None));
        assert_eq!(
            uuid_from_seed(Some("seed-1")),
            uuid_from_seed(Some("seed-1"))
        );
        assert_ne!(uuid_from_seed(Some("a")), uuid_from_seed(Some("b")));

        let uuid = uuid_from_seed(Some("seed-1"));
        assert_eq!(uuid.len(), 36);
        // v4-shaped (source sets version nibble 0x5): char 14 == '5'.
        assert_eq!(uuid.chars().nth(14), Some('5'));
        assert!(matches!(uuid.chars().nth(19), Some('8' | '9' | 'a' | 'b')));
        for pos in [8, 13, 18, 23] {
            assert_eq!(uuid.as_bytes()[pos], b'-');
        }
    }
}
