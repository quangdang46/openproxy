//! Group-committed usage writes (`SqliteStore::record_usage_detail`):
//! concurrent chats coalesce into batched transactions, but every
//! call returns only after its row commits — no deferred queue,
//! nothing to flush on shutdown, exact accounting preserved.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use openproxy_db::sqlite_store::SqliteStore;
use openproxy_db::store::Store;
use serde_json::{Value, json};

fn temp_db(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openproxy-usage-batch-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("test.db")
}

fn cleanup(db: &Path) {
    if let Some(dir) = db.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Deterministic detail row; prompt tokens vary per row so daily
/// sums are exact-checkable. Cost is a binary-exact fraction.
fn detail(i: usize) -> Value {
    json!({
        "id": format!("req-{i}"),
        "provider": "openai",
        "model": "gpt-x",
        "tokens": {
            "prompt_tokens": i + 1,
            "completion_tokens": 2,
            "cached_tokens": 0,
            "total_tokens": i + 3,
        },
        "promptTokens": i + 1,
        "completionTokens": 2,
        "timestamp": "2026-12-13T12:00:00.000Z",
        "connectionId": "conn-1",
        "apiKey": "key-1",
        "endpoint": "/v1/chat/completions",
        "cost": 0.25,
        "status": "ok",
    })
}

fn count(store: &SqliteStore, sql: &str) -> i64 {
    store
        .query(sql, &[])
        .expect("count query")
        .first()
        .and_then(|row| row.get("n"))
        .and_then(Value::as_i64)
        .expect("count value")
}

fn kv_count(store: &SqliteStore) -> i64 {
    count(
        store,
        "SELECT COUNT(*) AS n FROM kv WHERE scope = 'usageDetails'",
    )
}

fn history_count(store: &SqliteStore) -> i64 {
    count(store, "SELECT COUNT(*) AS n FROM usageHistory")
}

fn request_count(store: &SqliteStore) -> i64 {
    count(store, "SELECT COUNT(*) AS n FROM requestDetails")
}

fn daily(store: &SqliteStore) -> Value {
    store
        .get_usage_daily("2026-12-13")
        .expect("daily query")
        .expect("daily row")
}

#[test]
fn concurrent_usage_writes_all_recorded_exactly() {
    let db = temp_db("concurrent");
    let store = Arc::new(SqliteStore::open(&db).expect("open"));
    const THREADS: usize = 16;
    const PER_THREAD: usize = 50;
    const TOTAL: usize = THREADS * PER_THREAD;
    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|t| {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                for j in 0..PER_THREAD {
                    let i = t * PER_THREAD + j;
                    let key = format!("req-{i}");
                    store
                        .record_usage_detail(&key, &detail(i))
                        .expect("record usage");
                    // Flush guarantee: once the call returns, the
                    // row is committed and readable.
                    assert!(
                        store
                            .kv_get("usageDetails", &key)
                            .expect("kv_get")
                            .is_some(),
                        "row {key} not visible after record returned"
                    );
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("writer thread");
    }

    assert_eq!(kv_count(&store), TOTAL as i64);
    assert_eq!(history_count(&store), TOTAL as i64);
    assert_eq!(request_count(&store), TOTAL as i64);
    assert_eq!(
        store.get_total_requests_lifetime().expect("lifetime"),
        TOTAL as i64
    );
    let day = daily(&store);
    assert_eq!(day["requests"], json!(TOTAL));
    // Sum of prompt_tokens 1..=TOTAL.
    assert_eq!(day["promptTokens"], json!((TOTAL * (TOTAL + 1) / 2) as f64));
    assert_eq!(day["completionTokens"], json!((2 * TOTAL) as f64));
    assert_eq!(day["cost"], json!(0.25 * TOTAL as f64));
    drop(store);
    cleanup(&db);
}

#[test]
fn usage_recorded_before_shutdown_survives_reopen() {
    // No flush API exists or is needed: record returns after
    // commit, so dropping the store (shutdown) immediately after
    // concurrent writers finish loses nothing.
    let db = temp_db("shutdown");
    {
        let store = Arc::new(SqliteStore::open(&db).expect("open"));
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    for j in 0..25 {
                        let i = t * 25 + j;
                        store
                            .record_usage_detail(&format!("req-{i}"), &detail(i))
                            .expect("record usage");
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("writer thread");
        }
        // Store dropped here with no flush call.
    }
    let store = SqliteStore::open(&db).expect("reopen");
    assert_eq!(kv_count(&store), 200);
    assert_eq!(history_count(&store), 200);
    assert_eq!(request_count(&store), 200);
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 200);
    assert_eq!(daily(&store)["requests"], json!(200));
    drop(store);
    cleanup(&db);
}

#[test]
fn record_usage_detail_matches_old_four_write_sequence() {
    // Byte-level accounting equivalence: same rows through the
    // old kv+history+daily+request sequence vs the batched call
    // must land identical state.
    let old = SqliteStore::open_in_memory().expect("old store");
    let new = SqliteStore::open_in_memory().expect("new store");
    for i in 0..120 {
        let mut d = detail(i);
        // Vary day/provider/model so daily maps are non-trivial.
        d["timestamp"] = json!(format!("2026-12-{:02}T12:00:00.000Z", 1 + i % 5));
        d["provider"] = json!(["openai", "anthropic", "gemini"][i % 3]);
        d["model"] = json!(["gpt-x", "claude-y"][i % 2]);
        let key = format!("req-{i}");
        old.kv_set("usageDetails", &key, &d).expect("old kv");
        old.insert_usage_history_compat(&d).expect("old history");
        old.insert_usage_daily_compat(&d).expect("old daily");
        old.insert_request_detail_compat(&key, &d)
            .expect("old request");
        new.record_usage_detail(&key, &d).expect("new record");
    }
    let sorted = |store: &SqliteStore, scope: &str| {
        let mut rows = store.kv_get_all(scope).expect("rows");
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    };
    assert_eq!(sorted(&old, "usageDetails"), sorted(&new, "usageDetails"));
    assert_eq!(
        sorted(&old, "requestDetails"),
        sorted(&new, "requestDetails")
    );
    assert_eq!(
        old.list_usage_daily().expect("old daily list"),
        new.list_usage_daily().expect("new daily list")
    );
    assert_eq!(
        old.get_total_requests_lifetime().expect("old lifetime"),
        new.get_total_requests_lifetime().expect("new lifetime")
    );
    let history = |store: &SqliteStore| {
        store
            .query("SELECT * FROM usageHistory ORDER BY id", &[])
            .expect("history rows")
    };
    assert_eq!(history(&old), history(&new));
}

#[test]
fn kv_failure_isolates_row_and_surfaces_error() {
    let store = Arc::new(SqliteStore::open_in_memory().expect("open"));
    store
        .execute(
            "CREATE TRIGGER fail_bad_kv BEFORE INSERT ON kv \
             WHEN NEW.scope = 'usageDetails' AND NEW.key = 'bad' \
             BEGIN SELECT RAISE(ABORT, 'boom'); END",
            &[],
        )
        .expect("create trigger");
    // Bad row races 31 good rows; whether it shares their batch
    // or not, only it may fail.
    let barrier = Arc::new(Barrier::new(32));
    let handles: Vec<_> = (0..32)
        .map(|i| {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                if i == 0 {
                    store.record_usage_detail("bad", &detail(0))
                } else {
                    store.record_usage_detail(&format!("req-{i}"), &detail(i))
                }
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("writer thread"))
        .collect();
    assert!(results[0].is_err(), "bad row must surface its error");
    assert!(
        results[1..].iter().all(|r| r.is_ok()),
        "good rows must not be lost with the bad one: {results:?}"
    );
    assert_eq!(kv_count(&store), 31);
    assert_eq!(history_count(&store), 31);
    assert_eq!(request_count(&store), 31);
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 31);
    assert_eq!(daily(&store)["requests"], json!(31));

    // The queue/leader is not wedged by the failure: after the
    // cause is removed the same row records fine.
    store
        .execute("DROP TRIGGER fail_bad_kv", &[])
        .expect("drop trigger");
    store
        .record_usage_detail("bad", &detail(0))
        .expect("record after error");
    assert_eq!(kv_count(&store), 32);
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 32);
}

#[test]
fn mirror_failure_keeps_kv_and_other_mirrors() {
    let store = SqliteStore::open_in_memory().expect("open");
    store
        .execute(
            "CREATE TRIGGER fail_history BEFORE INSERT ON usageHistory \
             BEGIN SELECT RAISE(ABORT, 'boom'); END",
            &[],
        )
        .expect("create history trigger");
    // Best-effort mirror semantics preserved: record still Ok,
    // kv + daily + requestDetails land, history alone is lost.
    store
        .record_usage_detail("req-1", &detail(1))
        .expect("record with failing history mirror");
    assert_eq!(kv_count(&store), 1);
    assert_eq!(history_count(&store), 0);
    assert_eq!(request_count(&store), 1);
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 1);
    store
        .execute("DROP TRIGGER fail_history", &[])
        .expect("drop history trigger");

    // Daily mirror failure rolls its aggregate + lifetime
    // counter back together; other mirrors still land.
    store
        .execute(
            "CREATE TRIGGER fail_daily_insert BEFORE INSERT ON usageDaily \
             BEGIN SELECT RAISE(ABORT, 'boom'); END",
            &[],
        )
        .expect("create daily insert trigger");
    store
        .execute(
            "CREATE TRIGGER fail_daily_update BEFORE UPDATE ON usageDaily \
             BEGIN SELECT RAISE(ABORT, 'boom'); END",
            &[],
        )
        .expect("create daily update trigger");
    store
        .record_usage_detail("req-2", &detail(2))
        .expect("record with failing daily mirror");
    assert_eq!(kv_count(&store), 2);
    assert_eq!(history_count(&store), 1);
    assert_eq!(request_count(&store), 2);
    assert_eq!(daily(&store)["requests"], json!(1));
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 1);
}

#[test]
fn missing_compat_tables_are_noop_mirrors() {
    let db = temp_db("missing-tables");
    let store = SqliteStore::open(&db).expect("open");
    for table in ["usageHistory", "usageDaily", "requestDetails"] {
        store
            .execute(&format!("DROP TABLE {table}"), &[])
            .expect("drop compat table");
    }
    store
        .record_usage_detail("req-1", &detail(1))
        .expect("record with missing mirrors");
    assert_eq!(kv_count(&store), 1);
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 0);
    drop(store);

    // Reopen recreates the compat tables; mirrors resume.
    let store = SqliteStore::open(&db).expect("reopen");
    store
        .record_usage_detail("req-2", &detail(2))
        .expect("record after reopen");
    assert_eq!(kv_count(&store), 2);
    assert_eq!(history_count(&store), 1);
    assert_eq!(request_count(&store), 1);
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 1);
    drop(store);
    cleanup(&db);
}

#[test]
fn duplicate_key_upserts_kv_and_appends_mirrors() {
    let store = SqliteStore::open_in_memory().expect("open");
    store
        .record_usage_detail("same", &detail(1))
        .expect("first record");
    store
        .record_usage_detail("same", &detail(2))
        .expect("second record");
    assert_eq!(kv_count(&store), 1);
    assert_eq!(
        store
            .kv_get("usageDetails", "same")
            .expect("kv_get")
            .expect("kv row")["promptTokens"],
        json!(3)
    );
    assert_eq!(history_count(&store), 2);
    assert_eq!(request_count(&store), 1);
    assert_eq!(daily(&store)["requests"], json!(2));
    assert_eq!(daily(&store)["promptTokens"], json!(5.0));
    assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 2);
}
