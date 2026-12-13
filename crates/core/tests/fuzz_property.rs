//! Deterministic fuzz/property spot checks (round 20): date/time
//! helpers, JSON depth guard, and combo model lookup over random
//! inputs. Seeded xorshift.

use openproxy_core::json_depth::{check_json_depth, json_depth_exceeds, value_depth_exceeds};
use openproxy_core::time_compat::{
    UtcInstant, local_offset_seconds, local_parts, parse_rfc3339_utc_iso_millis,
    rfc3339_millis_from_epoch_ms,
};
use serde_json::{Value, json};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn time_helpers_random_instants_never_panic_and_roundtrip() {
    let mut rng = Rng(0x5eed_4001);
    for _ in 0..5000 {
        // Full i64 range, including out-of-representable magnitudes.
        let ms = rng.next() as i64;
        let _ = UtcInstant::from_epoch_millis(ms);
        let _ = local_parts(ms);
        let _ = local_offset_seconds(ms as f64);
        if let Some(s) = rfc3339_millis_from_epoch_ms(ms) {
            // Formatted output re-parses to the same instant when it
            // is in the 4-digit-year range chrono's parser accepts.
            if s.len() == 24 {
                assert_eq!(parse_rfc3339_utc_iso_millis(&s), Some(s), "ms={ms}");
            }
        }
    }
    for f in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e308, -1e308] {
        let _ = local_offset_seconds(f);
    }
    // Random RFC3339-ish strings.
    for _ in 0..5000 {
        let s: String = (0..rng.below(40))
            .map(|_| {
                let c = b"0123456789-:TZ+.z "[rng.below(18)];
                c as char
            })
            .collect();
        let _ = parse_rfc3339_utc_iso_millis(&s);
        let _ = UtcInstant::parse_rfc3339(&s);
    }
    // Known instant roundtrip.
    assert_eq!(
        rfc3339_millis_from_epoch_ms(1_797_044_400_000).as_deref(),
        Some("2026-12-12T03:00:00.000Z")
    );
}

#[test]
fn json_depth_guard_random_bytes() {
    let mut rng = Rng(0x5eed_4002);
    for _ in 0..5000 {
        let n = rng.below(200);
        let bytes: Vec<u8> = (0..n).map(|_| b"[]{}\",\\:012ab "[rng.below(14)]).collect();
        let _ = check_json_depth(&bytes);
        let _ = json_depth_exceeds(&bytes, rng.below(10));
    }
    // Brackets inside strings never count, even escaped quotes.
    let s = format!("\"{}\"", "[".repeat(10_000));
    assert!(check_json_depth(s.as_bytes()).is_ok());
    let deep = "[".repeat(10_000);
    assert!(check_json_depth(deep.as_bytes()).is_err());
    // Value depth is iterative: 500-deep value checks without
    // recursing (dropping it is serde_json's problem, kept moderate).
    let mut v = Value::Null;
    for _ in 0..500 {
        v = Value::Array(vec![v]);
    }
    assert!(value_depth_exceeds(&v, 128));
    assert!(!value_depth_exceeds(&v, 500));
}

fn random_json(rng: &mut Rng, depth: usize) -> Value {
    match rng.below(if depth == 0 { 5 } else { 8 }) {
        0 => Value::Null,
        1 => json!(rng.below(2) == 0),
        2 => json!(rng.next() as i64),
        3 => json!(["", "combo", "a/b", "m1", "vision"][rng.below(5)]),
        4 => json!({"$undefined": true}),
        5 => Value::Array(
            (0..rng.below(4))
                .map(|_| random_json(rng, depth - 1))
                .collect(),
        ),
        _ => {
            let keys = ["name", "models", "combos", "content", "role", "type"];
            let mut map = serde_json::Map::new();
            for _ in 0..rng.below(4) {
                map.insert(
                    keys[rng.below(keys.len())].to_string(),
                    random_json(rng, depth - 1),
                );
            }
            Value::Object(map)
        }
    }
}

#[test]
fn combo_lookup_random_json_never_panics() {
    let mut rng = Rng(0x5eed_4003);
    for _ in 0..3000 {
        let model = random_json(&mut rng, 2);
        let data = random_json(&mut rng, 3);
        let _ = openproxy_core::combo::get_combo_models_from_data(&model, &data);
        let _ = openproxy_core::combo::detect_required_capabilities(&data);
        let _ = openproxy_core::combo::is_zero_content_response(&data);
    }
    // Self-referential combo shapes (by name) are data, not recursion:
    // lookup returns the models verbatim.
    let data = json!([{"name": "loop", "models": ["loop", "loop"]}]);
    let out = openproxy_core::combo::get_combo_models_from_data(&json!("loop"), &data)
        .unwrap()
        .unwrap();
    assert_eq!(out, json!(["loop", "loop"]));
}
