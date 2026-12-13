//! Deterministic fuzz/property spot checks (round 20): backup
//! snapshot restore (`replace_snapshot`), usage-daily timestamp
//! parsing, and concurrent store access. Seeded xorshift.

use std::sync::Arc;

use openproxy_db::sqlite_store::SqliteStore;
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

fn snapshot(tag: &str, n: usize) -> Value {
    json!({
        "schemaVersion": 1,
        "settings": {"requireLogin": false, "tag": tag},
        "apiKeys": (0..n).map(|i| json!({
            "id": format!("{tag}-key-{i}"), "key": format!("sk-{tag}-{i}"),
            "name": format!("k{i}"), "isActive": true,
            "createdAt": "2026-12-13T00:00:00.000Z",
        })).collect::<Vec<_>>(),
        "combos": (0..n).map(|i| json!({
            "id": format!("{tag}-combo-{i}"), "name": format!("{tag}-combo-{i}"),
            "kind": "llm", "models": ["m1", "m2"],
            "createdAt": "2026-12-13T00:00:00.000Z",
            "updatedAt": "2026-12-13T00:00:00.000Z",
        })).collect::<Vec<_>>(),
        "providerConnections": (0..n).map(|i| json!({
            "id": format!("{tag}-conn-{i}"), "provider": "openai",
            "authType": "apikey", "name": format!("c{i}"), "apiKey": "sk-x",
            "isActive": true,
            "createdAt": "2026-12-13T00:00:00.000Z",
            "updatedAt": "2026-12-13T00:00:00.000Z",
        })).collect::<Vec<_>>(),
        "providerNodes": [],
        "proxyPools": [],
        "kv": {"modelAliases": {"a": "b"}, "pricing": {"m": {"in": 1}}},
    })
}

#[test]
fn replace_snapshot_roundtrip_random_sizes() {
    let mut rng = Rng(0x5eed_2001);
    for round in 0..30 {
        let store = SqliteStore::open_in_memory().unwrap();
        let n = rng.below(40);
        store
            .replace_snapshot(&snapshot(&format!("r{round}"), n))
            .unwrap();
        assert_eq!(store.get_api_keys().unwrap().len(), n);
        assert_eq!(store.get_combos().unwrap().len(), n);
        assert_eq!(store.get_provider_connections(None, None).unwrap().len(), n);
        assert_eq!(store.kv_get("modelAliases", "a").unwrap(), Some(json!("b")));
        // Replacing with a smaller snapshot leaves no residue.
        store.replace_snapshot(&snapshot("small", 1)).unwrap();
        assert_eq!(store.get_api_keys().unwrap().len(), 1);
        assert_eq!(store.get_combos().unwrap().len(), 1);
    }
}

#[test]
fn replace_snapshot_malformed_rows_never_panic() {
    // Shape validation lives in the server route; the store itself
    // must still never panic or half-apply on malformed rows: the
    // transaction either commits whole or rolls back.
    let store = SqliteStore::open_in_memory().unwrap();
    store.replace_snapshot(&snapshot("seed", 2)).unwrap();
    let mut rng = Rng(0x5eed_2002);
    let junk: Vec<Value> = vec![
        json!(null),
        json!([]),
        json!("x"),
        json!(42),
        json!({"settings": [1, 2]}),
        json!({"apiKeys": [{"id": 1}, {"id": null}, "row", []]}),
        json!({"combos": [{"id": "a", "name": "dup"}, {"id": "b", "name": "dup"}]}),
        json!({"kv": {"scope": "not-an-object", "s2": {"k": [1, {"deep": true}]}}}),
        json!({"providerConnections": [{"id": "x", "priority": "high", "data": {"a": 1}}]}),
    ];
    for v in &junk {
        let _ = store.replace_snapshot(v); // Ok or Err, never panic
        // Store remains readable after every attempt.
        let _ = store.get_api_keys().unwrap();
        let _ = store.get_settings().unwrap();
    }
    for _ in 0..200 {
        // Random row soup in every bucket.
        let rows: Vec<Value> = (0..rng.below(8))
            .map(|i| match rng.below(4) {
                0 => json!({"id": format!("id{}", rng.below(3)), "name": format!("n{}", rng.below(3)), "key": format!("k{}", rng.below(3))}),
                1 => json!({"id": i}),
                2 => json!(i),
                _ => json!({"id": format!("u{i}"), "models": {"not": "array"}, "priority": 1e30}),
            })
            .collect();
        let snap = json!({
            "settings": {"x": rng.next()},
            "apiKeys": rows, "combos": rows, "providerConnections": rows,
            "providerNodes": rows, "proxyPools": rows,
            "kv": {"s": {"k": rows}},
        });
        let _ = store.replace_snapshot(&snap);
        let _ = store.get_combos().unwrap();
    }
    // A well-formed snapshot still restores cleanly afterwards.
    store.replace_snapshot(&snapshot("final", 3)).unwrap();
    assert_eq!(store.get_api_keys().unwrap().len(), 3);
}

#[test]
fn usage_daily_malformed_timestamps_never_panic() {
    let store = SqliteStore::open_in_memory().unwrap();
    // Multibyte timestamps whose byte-10 slice splits a char used
    // to panic in parse_local_date_key_from_ts.
    for ts in [
        "aéééééééééé",
        "🎉🎉🎉🎉🎉🎉",
        "2026-13-99T99:99:99Z",
        "",
        "x",
        "2026-12-13T10:00:00.000Z",
    ] {
        store
            .insert_usage_daily_compat(&json!({
                "timestamp": ts, "provider": "p", "model": "m",
                "promptTokens": 1, "completionTokens": 2,
            }))
            .unwrap();
    }
    let mut rng = Rng(0x5eed_2003);
    for _ in 0..500 {
        let ts: String = (0..rng.below(30))
            .map(|_| char::from_u32(0x20 + (rng.next() % 0x2f0) as u32).unwrap_or('x'))
            .collect();
        store
            .insert_usage_daily_compat(&json!({
                "timestamp": ts, "provider": "p", "model": "m",
                "promptTokens": rng.next() as i64,
                "cost": (rng.next() % 1000) as f64,
            }))
            .unwrap();
    }
    assert!(store.get_total_requests_lifetime().unwrap() >= 506);
}

#[test]
fn concurrent_store_writes_and_snapshot_replace_stay_consistent() {
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());
    store.replace_snapshot(&snapshot("base", 4)).unwrap();
    let mut handles = Vec::new();
    // Writers: kv + combos with unique names.
    for t in 0..8 {
        let store = Arc::clone(&store);
        handles.push(std::thread::spawn(move || {
            for i in 0..50 {
                store
                    .kv_set("fuzz", &format!("t{t}-{i}"), &json!(i))
                    .unwrap();
                let _ = store.create_combo(
                    &format!("combo-{t}-{i}"),
                    &format!("combo-{t}-{i}"),
                    None,
                    &json!(["m"]),
                    "2026-12-13T00:00:00.000Z",
                );
                let _ = store.get_combos().unwrap();
            }
        }));
    }
    // Snapshot replacers racing the writers: each replace is one
    // transaction, so readers must never observe a torn state
    // (e.g. apiKeys from A with combos from B is fine only if a
    // writer added combos between reads — assert per-read sanity
    // instead: counts are always one snapshot's size or larger).
    for t in 0..2 {
        let store = Arc::clone(&store);
        handles.push(std::thread::spawn(move || {
            for i in 0..20 {
                store
                    .replace_snapshot(&snapshot(&format!("snap{t}-{i}"), 3))
                    .unwrap();
                assert_eq!(store.get_api_keys().unwrap().len(), 3);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    // Final deterministic state.
    store.replace_snapshot(&snapshot("done", 5)).unwrap();
    assert_eq!(store.get_api_keys().unwrap().len(), 5);
    assert_eq!(store.get_combos().unwrap().len(), 5);
}
