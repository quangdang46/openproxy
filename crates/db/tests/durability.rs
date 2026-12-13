//! WAL durability: backup/restore interplay with uncheckpointed
//! WAL frames, and crash recovery (kill -9 / abort with no
//! checkpoint, then reopen).
//!
//! Crash tests re-exec this test binary as a child process
//! (`durability_child_entry`, driven by env vars) so the writer
//! really dies without closing its SQLite connection — dropping a
//! store in-process would checkpoint the WAL on last-connection
//! close and prove nothing about recovery.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use openproxy_db::sqlite_store::SqliteStore;
use openproxy_db::store::Store;
use serde_json::json;

/// kv scopes the db-backups dump captures (mirrors
/// `dump_store_snapshot` in the server crate).
const DUMP_SCOPES: &[&str] = &[
    "usageDetails",
    "webLogin",
    "providerOverrides",
    "pricing",
    "catalogSync",
    "modelAliases",
    "mitmAlias",
    "customModels",
    "disabledModels",
];

fn temp_db(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openproxy-durability-{tag}-{}-{}",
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

fn wal_path(db: &Path) -> PathBuf {
    let mut s = db.as_os_str().to_os_string();
    s.push("-wal");
    PathBuf::from(s)
}

fn integrity_ok(store: &SqliteStore) -> bool {
    store
        .query("PRAGMA integrity_check", &[])
        .map(|rows| {
            rows.len() == 1 && rows[0].get("integrity_check").and_then(|v| v.as_str()) == Some("ok")
        })
        .unwrap_or(false)
}

fn spawn_child(mode: &str, db: &Path) -> Child {
    Command::new(std::env::current_exe().expect("test exe"))
        .args(["durability_child_entry", "--exact", "--nocapture"])
        .env("OPENPROXY_DURABILITY_CHILD", mode)
        .env("OPENPROXY_DURABILITY_DB", db)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn durability child")
}

/// Child-process entry point. Inert unless the parent test sets
/// the env vars; crash modes end in `abort()` so no destructor,
/// checkpoint, or WAL cleanup runs.
#[test]
fn durability_child_entry() {
    let Ok(mode) = std::env::var("OPENPROXY_DURABILITY_CHILD") else {
        return;
    };
    let db = PathBuf::from(std::env::var("OPENPROXY_DURABILITY_DB").expect("child db path"));
    let store = SqliteStore::open(&db).expect("child open");
    match mode.as_str() {
        // Commit numbered pair updates (a == b in one transaction)
        // until the parent kills us mid-stream.
        "write-loop" => {
            for i in 1..=1_000_000i64 {
                store.execute("BEGIN IMMEDIATE", &[]).expect("begin");
                for key in ["a", "b"] {
                    store
                        .execute(
                            "INSERT INTO kv(scope, key, value) VALUES('pair', ?1, ?2) \
                             ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
                            &[json!(key), json!(i.to_string())],
                        )
                        .expect("pair write");
                }
                store.execute("COMMIT", &[]).expect("commit");
            }
        }
        // Restore a snapshot, then die before any checkpoint: the
        // restored state exists only as WAL frames.
        "restore-abort" => {
            store
                .replace_snapshot(&json!({
                    "settings": {"requireLogin": false},
                    "apiKeys": [{"id": "k-restored", "key": "sk-restored", "name": "r"}],
                    "combos": [],
                    "providerConnections": [],
                    "providerNodes": [],
                    "proxyPools": [],
                    "kv": {"modelAliases": {"alias1": "provider/model"}},
                }))
                .expect("child restore");
            std::process::abort();
        }
        other => panic!("unknown durability child mode {other}"),
    }
}

#[test]
fn backup_captures_uncheckpointed_wal_and_file_copy_rules() {
    let db = temp_db("wal-backup");
    let store = SqliteStore::open(&db).expect("open");
    // Pin the WAL: nothing checkpoints until close.
    store
        .query("PRAGMA wal_autocheckpoint = 0", &[])
        .expect("autocheckpoint off");
    store
        .create_api_key(
            &json!("wal-key"),
            "machine",
            "sk-wal",
            "k-wal",
            "2026-12-13T00:00:00.000Z",
            0,
            "[]",
        )
        .expect("create key");
    store
        .kv_set("modelAliases", "a1", &json!("p/m"))
        .expect("kv");
    assert!(
        std::fs::metadata(wal_path(&db)).is_ok_and(|m| m.len() > 0),
        "latest commits must still be sitting in the -wal file"
    );

    // A backup dump from a second connection captures the latest
    // committed state even though it was never checkpointed.
    let reader = SqliteStore::open(&db).expect("reader open");
    let dump = reader.dump_snapshot(DUMP_SCOPES).expect("dump");
    assert_eq!(dump["apiKeys"][0]["id"], json!("k-wal"));
    assert_eq!(dump["kv"]["modelAliases"]["a1"], json!("p/m"));

    // Operator file-copy rules, pinned down: copying only the
    // main .db file silently loses everything still in the WAL;
    // copying .db + -wal (the -shm index is rebuilt) recovers it.
    let dir = db.parent().expect("dir");
    let only_db = dir.join("only.db");
    std::fs::copy(&db, &only_db).expect("copy db only");
    let copied = SqliteStore::open(&only_db).expect("open db-only copy");
    assert!(
        copied.get_api_keys().expect("keys").is_empty(),
        "db-only copy must NOT see uncheckpointed WAL commits"
    );
    drop(copied);

    let db_wal = dir.join("db-wal.db");
    std::fs::copy(&db, &db_wal).expect("copy db");
    std::fs::copy(wal_path(&db), wal_path(&db_wal)).expect("copy wal");
    let copied = SqliteStore::open(&db_wal).expect("open db+wal copy");
    assert_eq!(copied.get_api_keys().expect("keys").len(), 1);
    assert!(integrity_ok(&copied));

    drop(copied);
    drop(reader);
    drop(store);
    cleanup(&db);
}

#[test]
fn dump_snapshot_is_consistent_under_concurrent_writer() {
    let db = temp_db("torn");
    let seed = SqliteStore::open(&db).expect("open");
    seed.kv_set("pair", "a", &json!(0)).expect("seed a");
    seed.kv_set("pair", "b", &json!(0)).expect("seed b");
    drop(seed);

    // Writer on its own connection (like the gateway usage
    // writer) committing a == b pair updates as fast as it can.
    let writer_db = db.clone();
    let writer = std::thread::spawn(move || {
        let store = SqliteStore::open(&writer_db).expect("writer open");
        for i in 1..=2_000i64 {
            store.execute("BEGIN IMMEDIATE", &[]).expect("begin");
            for key in ["a", "b"] {
                store
                    .execute(
                        "INSERT INTO kv(scope, key, value) VALUES('pair', ?1, ?2) \
                         ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
                        &[json!(key), json!(i.to_string())],
                    )
                    .expect("pair write");
            }
            store.execute("COMMIT", &[]).expect("commit");
        }
    });

    let reader = SqliteStore::open(&db).expect("reader open");
    let mut max_seen = 0i64;
    for _ in 0..200 {
        let dump = reader.dump_snapshot(&["pair"]).expect("dump");
        let pair = &dump["kv"]["pair"];
        assert_eq!(
            pair["a"], pair["b"],
            "dump tore a committed pair update: {pair}"
        );
        max_seen = max_seen.max(pair["a"].as_i64().unwrap_or(0));
    }
    writer.join().expect("writer thread");
    assert!(max_seen > 0, "reader never observed writer progress");
    drop(reader);
    cleanup(&db);
}

#[test]
fn kill9_mid_write_recovers_committed_prefix() {
    let db = temp_db("kill9");
    {
        let seed = SqliteStore::open(&db).expect("seed open");
        seed.kv_set("pair", "a", &json!(0)).expect("seed a");
        seed.kv_set("pair", "b", &json!(0)).expect("seed b");
    }

    let mut child = spawn_child("write-loop", &db);
    // Wait until the child has committed several transactions,
    // then SIGKILL it mid-stream: no close, no checkpoint.
    let reader = SqliteStore::open(&db).expect("reader open");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let a = reader
            .kv_get("pair", "a")
            .expect("read pair")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if a >= 5 {
            break;
        }
        assert!(Instant::now() < deadline, "child made no progress");
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().expect("kill -9 child");
    child.wait().expect("reap child");
    drop(reader);

    // Reopen: WAL recovery replays committed frames; the pair is
    // never half-applied and the DB is intact.
    let store = SqliteStore::open(&db).expect("reopen after kill");
    assert!(integrity_ok(&store), "integrity_check after kill -9");
    let a = store.kv_get("pair", "a").expect("a").expect("a present");
    let b = store.kv_get("pair", "b").expect("b").expect("b present");
    assert_eq!(a, b, "half-applied transaction survived crash");
    assert!(a.as_i64().unwrap_or(0) >= 5);
    // And the recovered DB accepts new writes.
    store.kv_set("pair", "a", &json!(-1)).expect("write after");
    drop(store);
    let store = SqliteStore::open(&db).expect("second reopen");
    assert_eq!(store.kv_get("pair", "a").expect("a"), Some(json!(-1)));
    drop(store);
    cleanup(&db);
}

#[test]
fn crash_after_restore_keeps_restored_state_then_writes() {
    let db = temp_db("restore-crash");
    {
        let seed = SqliteStore::open(&db).expect("seed open");
        seed.create_api_key(
            &json!("old"),
            "machine",
            "sk-old",
            "k-old",
            "2026-12-13T00:00:00.000Z",
            0,
            "[]",
        )
        .expect("seed key");
    } // close checkpoints; child restore lands only in WAL

    let mut child = spawn_child("restore-abort", &db);
    let status = child.wait().expect("reap child");
    assert!(!status.success(), "child must have aborted");

    let store = SqliteStore::open(&db).expect("reopen after restore crash");
    assert!(integrity_ok(&store));
    let keys = store.get_api_keys().expect("keys");
    assert_eq!(keys.len(), 1, "restored snapshot must replace old state");
    assert_eq!(keys[0]["id"], json!("k-restored"));
    assert_eq!(
        store.kv_get("modelAliases", "alias1").expect("kv"),
        Some(json!("provider/model"))
    );
    // Restore-then-write: new writes layer onto restored state
    // and survive another reopen.
    store
        .create_api_key(
            &json!("after"),
            "machine",
            "sk-after",
            "k-after",
            "2026-12-13T00:00:00.000Z",
            0,
            "[]",
        )
        .expect("write after restore");
    drop(store);
    let store = SqliteStore::open(&db).expect("second reopen");
    assert_eq!(store.get_api_keys().expect("keys").len(), 2);
    drop(store);
    cleanup(&db);
}

#[test]
fn dump_restore_roundtrip_no_synthetic_duplication() {
    let db = temp_db("roundtrip");
    let store = SqliteStore::open(&db).expect("open");
    store
        .kv_set("usageDetails", "real-1", &json!({"id": "real-1"}))
        .expect("kv usage");
    // Legacy compat row: surfaces in kv_get_all as a synthetic
    // `usageHistory:<id>` entry but is not persisted in kv.
    store
        .insert_usage_history_compat(&json!({
            "timestamp": "2026-12-13T00:00:00.000Z",
            "provider": "openai", "model": "gpt-x",
            "promptTokens": 10, "completionTokens": 5, "cost": 0.01,
        }))
        .expect("history row");
    for scope in [
        "modelAliases",
        "mitmAlias",
        "customModels",
        "disabledModels",
    ] {
        store.kv_set(scope, "k", &json!("v")).expect("config kv");
    }
    let before = store.kv_get_all("usageDetails").expect("usage rows");
    assert_eq!(before.len(), 2, "real kv row + synthetic history row");

    // Two full backup -> restore cycles must be a fixed point:
    // synthetic rows are not materialized into kv (which would
    // duplicate them every cycle), and config kv scopes that
    // replace_snapshot deletes are present in the dump to be
    // restored.
    for cycle in 0..2 {
        let dump = store.dump_snapshot(DUMP_SCOPES).expect("dump");
        let usage = dump["kv"]["usageDetails"].as_object().expect("usage kv");
        assert_eq!(usage.len(), 1, "cycle {cycle}: only the real kv row");
        assert!(usage.contains_key("real-1"));
        store.replace_snapshot(&dump).expect("restore");
        assert_eq!(
            store.kv_get_all("usageDetails").expect("usage rows").len(),
            2,
            "cycle {cycle}: usage rows duplicated"
        );
        for scope in [
            "modelAliases",
            "mitmAlias",
            "customModels",
            "disabledModels",
        ] {
            assert_eq!(
                store.kv_get(scope, "k").expect("config kv"),
                Some(json!("v")),
                "cycle {cycle}: {scope} lost in restore"
            );
        }
    }
    drop(store);
    cleanup(&db);
}
