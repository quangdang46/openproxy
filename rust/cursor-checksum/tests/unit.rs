//! Typed unit tests for `open-sse/utils/cursorChecksum.js`.

use cursor_checksum_rs::{generate_cursor_checksum, generate_hashed_64_hex, generate_session_id};
use serde_json::json;

#[test]
fn hashed_64_hex() {
    // sha256("on" + "./x/**/*.json") — recorded oracle value
    let out = generate_hashed_64_hex(&json!("on"), Some(&json!("./x/**/*.json"))).unwrap();
    assert_eq!(
        out,
        "cda49289ce273e0bfabb0a233800cb40333dcabea2b0d5d7efe23a347d8d0dd2"
    );
    // omitted salt → ""
    let out = generate_hashed_64_hex(&json!("abc"), None).unwrap();
    assert_eq!(out.len(), 64);
    // JS `+` coercion: number + string → concat; number + number → numeric add → TypeError
    let out = generate_hashed_64_hex(&json!(1), Some(&json!("x"))).unwrap();
    assert_eq!(out.len(), 64);
    let err = generate_hashed_64_hex(&json!(1), Some(&json!(2))).unwrap_err();
    assert!(err.contains("must be of type string"), "err={err}");
    // null + null → 0 numeric → same TypeError
    assert!(generate_hashed_64_hex(&json!(null), Some(&json!(null))).is_err());
    // bool + string → "true"+"x" concat
    generate_hashed_64_hex(&json!(true), Some(&json!("x"))).unwrap();
    // array + string → join concat
    generate_hashed_64_hex(&json!([1, 2]), Some(&json!("x"))).unwrap();
}

#[test]
fn session_id() {
    // uuid v5 DNS of UTF-8 bytes — stable, hyphenated
    let id = generate_session_id(&json!("machine-123")).unwrap();
    assert_eq!(id.len(), 36);
    assert_eq!(generate_session_id(&json!("machine-123")).unwrap(), id);
    assert_ne!(id, generate_session_id(&json!("other")).unwrap());
    // byte array input
    let id_bytes = generate_session_id(&json!([104, 105])).unwrap();
    assert_eq!(id_bytes.len(), 36);
    // array-like object {length, 0..n}
    let id_obj = generate_session_id(&json!({"length": 17, "0": 65, "16": 66})).unwrap();
    assert_eq!(id_obj.len(), 36);
    // primitives → RangeError; null → TypeError 'length'
    assert!(generate_session_id(&json!(42)).is_err());
    assert!(generate_session_id(&json!(true)).is_err());
    assert!(generate_session_id(&json!(null)).is_err());
    // negative length → 16+(-5)=11 < 16 → RangeError 'offset is out of bounds'
    assert!(generate_session_id(&json!({"length": -5})).is_err());
    // non-numeric length → NaN → 0 → same RangeError
    assert!(generate_session_id(&json!({"length": "abc"})).is_err());
}

#[test]
fn cursor_checksum() {
    // epoch ms inside the corpus recording window (ts = 1796226).
    const NOW: f64 = 1796226000000.0;
    let out = generate_cursor_checksum(&json!("machine-123"), NOW).unwrap();
    // 8-char encoded timestamp + machineId
    assert!(out.starts_with("zVBSTCiv"), "out={out}");
    assert!(out.ends_with("machine-123"), "out={out}");
    // non-string machineId → JS ToString
    let out = generate_cursor_checksum(&json!(42), NOW).unwrap();
    assert!(out.ends_with("42"), "out={out}");
    let out = generate_cursor_checksum(&json!(null), NOW).unwrap();
    assert!(out.ends_with("null"), "out={out}");
    let out = generate_cursor_checksum(&json!([1, 2]), NOW).unwrap();
    assert!(out.ends_with("1,2"), "out={out}");
    // NaN now → timestamp 0 path, still deterministic
    let a = generate_cursor_checksum(&json!("m"), f64::NAN).unwrap();
    let b = generate_cursor_checksum(&json!("m"), f64::NAN).unwrap();
    assert_eq!(a, b);
}
