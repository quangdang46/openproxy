//! Deterministic fuzz/property spot checks (round 20): combo
//! round-robin rotation under concurrency and malformed sticky
//! limits. Seeded xorshift.

use std::collections::HashMap;
use std::sync::Arc;

use openproxy_http_api::search_combo::{
    ComboStrategy, RotationState, normalize_sticky_limit, order_combo_models,
    order_combo_models_global, reset_combo_rotation, reset_combo_rotation_names,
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
fn rotation_is_always_a_permutation_random_shapes() {
    let mut rng = Rng(0x5eed_3001);
    for _ in 0..2000 {
        let n = rng.below(12);
        let models: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
        let mut state = RotationState {
            index: rng.below(1000),
            consecutive_use_count: rng.below(1000),
        };
        let sticky = [0usize, 1, 2, 3, 100, usize::MAX][rng.below(6)];
        let strategy = [
            ComboStrategy::Fallback,
            ComboStrategy::RoundRobin,
            ComboStrategy::Smart,
        ][rng.below(3)];
        let out = order_combo_models(&models, strategy, sticky, &mut state);
        let mut sorted = out.clone();
        sorted.sort();
        let mut expect = models.clone();
        expect.sort();
        assert_eq!(sorted, expect);
        if strategy == ComboStrategy::RoundRobin && n > 1 {
            // True rotation: out is models rotated at some offset.
            let offset = models.iter().position(|m| m == &out[0]).unwrap();
            for (i, m) in out.iter().enumerate() {
                assert_eq!(*m, models[(offset + i) % n]);
            }
        } else {
            assert_eq!(out, models);
        }
    }
    // Extreme state values must not overflow.
    let models = vec!["a".to_string(), "b".to_string()];
    let mut state = RotationState {
        index: usize::MAX,
        consecutive_use_count: usize::MAX,
    };
    let _ = order_combo_models(&models, ComboStrategy::RoundRobin, usize::MAX, &mut state);
}

#[test]
fn normalize_sticky_limit_random_json_never_panics() {
    let mut rng = Rng(0x5eed_3002);
    let values: Vec<Value> = vec![
        json!(null),
        json!(0),
        json!(-5),
        json!(1e30),
        json!(2.9),
        json!("3"),
        json!(" 4 "),
        json!("99999999999999999999999"),
        json!("abc"),
        json!([]),
        json!({}),
        json!(true),
    ];
    for _ in 0..1000 {
        let v = &values[rng.below(values.len())];
        assert!(normalize_sticky_limit(Some(v)) >= 1);
    }
    assert_eq!(normalize_sticky_limit(None), 1);
}

#[test]
fn concurrent_global_rotation_lead_distribution_exact() {
    // Unique combo name: the rotation map is process-global and
    // other tests share it.
    let name = "fuzz-concurrent-rotation-3003";
    reset_combo_rotation(Some(name));
    let models: Arc<Vec<String>> = Arc::new((0..4).map(|i| format!("m{i}")).collect());
    let threads = 8;
    let per_thread = 250; // 2000 calls, sticky=1 -> 500 leads each
    let mut handles = Vec::new();
    for _ in 0..threads {
        let models = Arc::clone(&models);
        handles.push(std::thread::spawn(move || {
            let mut leads = HashMap::new();
            for _ in 0..per_thread {
                let out =
                    order_combo_models_global(&models, Some(name), ComboStrategy::RoundRobin, 1);
                assert_eq!(out.len(), 4);
                *leads.entry(out[0].clone()).or_insert(0usize) += 1;
            }
            leads
        }));
    }
    let mut total: HashMap<String, usize> = HashMap::new();
    for h in handles {
        for (k, v) in h.join().unwrap() {
            *total.entry(k).or_insert(0) += v;
        }
    }
    // Mutex-serialized state advance: no lost/duplicated rotations.
    for m in models.iter() {
        assert_eq!(total[m], 500, "lead count for {m}");
    }
    reset_combo_rotation(Some(name));
}

#[test]
fn concurrent_rotation_with_resets_never_corrupts() {
    let names = ["fuzz-reset-a-3004", "fuzz-reset-b-3004"];
    let models: Arc<Vec<String>> = Arc::new(vec!["a".into(), "b".into(), "c".into()]);
    let mut handles = Vec::new();
    for t in 0..6 {
        let models = Arc::clone(&models);
        handles.push(std::thread::spawn(move || {
            for i in 0..300 {
                if (i + t) % 17 == 0 {
                    reset_combo_rotation_names(names);
                }
                let out = order_combo_models_global(
                    &models,
                    Some(names[(i + t) % 2]),
                    ComboStrategy::RoundRobin,
                    2,
                );
                let mut sorted = out.clone();
                sorted.sort();
                assert_eq!(sorted, vec!["a", "b", "c"]);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    reset_combo_rotation_names(names);
    // After a reset the next lead is the first model again.
    let out = order_combo_models_global(&models, Some(names[0]), ComboStrategy::RoundRobin, 1);
    assert_eq!(out[0], "a");
    reset_combo_rotation_names(names);
}
