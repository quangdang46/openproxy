//! Reproducible usage/DB benchmark (seeded, deterministic).
//!
//! ```sh
//! cargo run --release -p openproxy-db --example usage_bench
//! ```
//!
//! Phase W: `WRITES` iterations of the exact per-request write
//! the gateway performs (`record_usage_detail`: kv row + compat
//! mirrors in one group-committed transaction) against a fresh
//! file DB. Phase C: the same total writes from `THREADS`
//! concurrent callers against another fresh DB, exercising
//! group-commit coalescing; exact row/lifetime counts are
//! asserted so a fast-but-lossy run cannot pass silently.
//! Env overrides: `OPENPROXY_BENCH_DIR` places the bench DB on a
//! chosen filesystem (fsync numbers on tmpfs are meaningless —
//! use a real disk to compare durability settings), and
//! `OPENPROXY_BENCH_SYNC=FULL|NORMAL` overrides the store's
//! `synchronous` pragma after open, for the NORMAL-vs-FULL
//! tradeoff measurement in `docs/db-durability.md`.
//!
//! Phase R: `READS` iterations of the usage-dashboard read pair
//! (`kv_get_all("usageDetails")` + `kv_get_all("requestDetails")`)
//! over the seeded rows; the serialized bytes are hashed so a
//! before/after run can prove byte-identical output.

use std::sync::{Arc, Barrier};
use std::time::Instant;

use openproxy_db::sqlite_store::SqliteStore;
use openproxy_db::store::Store;
use serde_json::json;

const WRITES: usize = 2_000;
const READS: usize = 50;
const THREADS: usize = 8;

fn detail(i: usize) -> serde_json::Value {
    // Deterministic pseudo-varied row, shaped like the gateway's
    // usage detail (provider/model/tokens/timestamp/ids).
    let providers = ["openai", "anthropic", "gemini", "codex", "kiro"];
    let models = ["gpt-x", "claude-y", "gemini-z", "o-model", "k-model"];
    let day = 1 + (i % 28);
    json!({
        "id": format!("req-{i:06}"),
        "provider": providers[i % providers.len()],
        "model": models[(i / 7) % models.len()],
        "tokens": {
            "prompt_tokens": 100 + (i * 37) % 4000,
            "completion_tokens": 50 + (i * 91) % 2000,
            "cached_tokens": (i * 13) % 500,
            "total_tokens": 150 + (i * 37) % 4000 + (i * 91) % 2000,
        },
        "timestamp": format!("2026-12-{day:02}T{:02}:{:02}:{:02}.000Z", i % 24, i % 60, (i * 7) % 60),
        "connectionId": format!("conn-{}", i % 16),
        "apiKey": format!("key-{}", i % 8),
        "endpoint": "/v1/chat/completions",
        "cost": ((i * 29) % 1000) as f64 / 10000.0,
        "status": "ok",
    })
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn main() {
    let dir = std::env::var_os("OPENPROXY_BENCH_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("openproxy-usage-bench-{}", std::process::id()))
        });
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db = dir.join("bench.db");
    let store = SqliteStore::open(&db).expect("open bench db");
    if let Ok(sync) = std::env::var("OPENPROXY_BENCH_SYNC") {
        assert!(
            matches!(sync.as_str(), "FULL" | "NORMAL"),
            "OPENPROXY_BENCH_SYNC must be FULL or NORMAL"
        );
        store
            .query(&format!("PRAGMA synchronous = {sync}"), &[])
            .expect("set synchronous");
    }

    let pragma = |name: &str| {
        store
            .query(&format!("PRAGMA {name}"), &[])
            .ok()
            .and_then(|rows| rows.into_iter().next())
            .map(|row| row.to_string())
            .unwrap_or_default()
    };
    println!(
        "journal_mode={} synchronous={}",
        pragma("journal_mode"),
        pragma("synchronous")
    );

    // Phase W: per-request usage write (one transaction).
    let mut latencies_us: Vec<f64> = Vec::with_capacity(WRITES);
    let t0 = Instant::now();
    for i in 0..WRITES {
        let req_t0 = Instant::now();
        let d = detail(i);
        let key = format!("req-{i:06}");
        store.record_usage_detail(&key, &d).expect("record usage");
        latencies_us.push(req_t0.elapsed().as_secs_f64() * 1e6);
    }
    latencies_us.sort_by(|a, b| a.partial_cmp(b).expect("latency order"));
    let pct = |q: f64| latencies_us[((WRITES as f64 * q) as usize).min(WRITES - 1)];
    println!(
        "write latency/request: p50={:.1}us p95={:.1}us p99={:.1}us max={:.1}us",
        pct(0.50),
        pct(0.95),
        pct(0.99),
        latencies_us[WRITES - 1]
    );
    let write_elapsed = t0.elapsed();
    println!(
        "write: {WRITES} requests (1 txn each) in {write_elapsed:?} = {:.1} us/request",
        write_elapsed.as_secs_f64() * 1e6 / WRITES as f64
    );

    // Phase R: dashboard read pair over the seeded rows. Only
    // `kv_get_all` is timed (a cheap key-length checksum keeps the
    // result observable); the byte-identity hash is computed once,
    // outside the timed loop.
    let mut rows_len = 0usize;
    let mut checksum = 0usize;
    let t0 = Instant::now();
    for _ in 0..READS {
        let usage = store.kv_get_all("usageDetails").expect("usage rows");
        let details = store.kv_get_all("requestDetails").expect("detail rows");
        rows_len = usage.len() + details.len();
        checksum = checksum
            .wrapping_add(usage.iter().map(|(k, _)| k.len()).sum::<usize>())
            .wrapping_add(details.iter().map(|(k, _)| k.len()).sum::<usize>());
    }
    let read_elapsed = t0.elapsed();
    let usage = store.kv_get_all("usageDetails").expect("usage rows");
    let details = store.kv_get_all("requestDetails").expect("detail rows");
    let bytes = serde_json::to_vec(&json!([usage, details])).expect("serialize");
    let bytes_len = bytes.len();
    let hash = fnv1a(&bytes);
    std::hint::black_box(checksum);
    println!(
        "read: {READS} x kv_get_all(usageDetails+requestDetails) ({rows_len} rows, {bytes_len} bytes, fnv1a={hash:016x}) in {read_elapsed:?} = {:.2} ms/read",
        read_elapsed.as_secs_f64() * 1e3 / READS as f64
    );

    drop(store);

    // Phase C: concurrent writers, same total rows, fresh DB.
    // Group commit coalesces queued callers into batched
    // transactions; every call still returns only after commit.
    let conc_dir = dir.join("concurrent");
    std::fs::create_dir_all(&conc_dir).expect("concurrent dir");
    let conc_store =
        Arc::new(SqliteStore::open(&conc_dir.join("bench.db")).expect("open concurrent bench db"));
    if let Ok(sync) = std::env::var("OPENPROXY_BENCH_SYNC") {
        conc_store
            .query(&format!("PRAGMA synchronous = {sync}"), &[])
            .expect("set synchronous");
    }
    let per_thread = WRITES / THREADS;
    let barrier = Arc::new(Barrier::new(THREADS));
    let t0 = Instant::now();
    let handles: Vec<_> = (0..THREADS)
        .map(|t| {
            let store = Arc::clone(&conc_store);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                for j in 0..per_thread {
                    let i = t * per_thread + j;
                    store
                        .record_usage_detail(&format!("req-{i:06}"), &detail(i))
                        .expect("record usage concurrent");
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("bench writer thread");
    }
    let conc_elapsed = t0.elapsed();
    let conc_total = THREADS * per_thread;
    assert_eq!(
        conc_store
            .get_total_requests_lifetime()
            .expect("concurrent lifetime"),
        conc_total as i64,
        "concurrent phase lost or double-counted usage"
    );
    // kv rows + merged usageHistory rows.
    assert_eq!(
        conc_store.kv_get_all("usageDetails").expect("rows").len(),
        2 * conc_total,
        "concurrent phase row count mismatch"
    );
    println!(
        "concurrent write: {THREADS} threads x {per_thread} = {conc_total} requests in {conc_elapsed:?} = {:.1} us/request wall, {:.0} req/s",
        conc_elapsed.as_secs_f64() * 1e6 / conc_total as f64,
        conc_total as f64 / conc_elapsed.as_secs_f64()
    );
    drop(conc_store);
    let _ = std::fs::remove_dir_all(&dir);
}
