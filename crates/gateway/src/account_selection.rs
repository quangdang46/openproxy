#![forbid(unsafe_code)]

//! Account selection with persistent failure locks/cooldowns.
//!
//! Oracle: `filterAvailableAccounts` + `isModelLockActive` +
//! `buildModelLockUpdate` (`open-sse/services/accountFallback.js`),
//! where lock state lived in flat `modelLock_*` fields on the
//! connection JSON and every caller had to patch the blob back.
//! Here the lock state is the `accountLocks` table
//! (`openproxy_db::account_locks`, backfilled once from the legacy
//! flat fields), selection merges table locks with any legacy fields
//! still present on the connection records (transition safety), and
//! failure/success recording is one typed call each.
//!
//! Coordinator seam (server crate owns the chat routes): before
//! dispatch, replace ad-hoc connection filtering with
//! `let candidates = openproxy_gateway::account_selection::select_available(&store, provider, Some(model), now_ms, exclude_id)?;`
//! on upstream failure with a fallback verdict:
//! `mark_account_failure(&store, conn_id, provider, Some(model), cooldown_ms, backoff_level, Some(reason), now_ms)?;`
//! on success: `mark_account_success(&store, conn_id)?;`

use openproxy_db::account_locks::{
    ACCOUNT_LOCK_ALL, AccountLock, governing_lock, legacy_locks_from_connection,
};
use openproxy_db::sqlite_store::SqliteStore;
use serde_json::Value;

/// Merge table locks with legacy flat-field locks found on the
/// connection records themselves (dedupe by connection+model,
/// latest expiry wins). Legacy entries let a not-yet-migrated or
/// freshly imported record still honour its cooldown.
pub fn merged_locks(connections: &[Value], table_locks: &[AccountLock]) -> Vec<AccountLock> {
    let mut out: Vec<AccountLock> = table_locks.to_vec();
    for conn in connections {
        for legacy in legacy_locks_from_connection(conn, 0) {
            match out
                .iter_mut()
                .find(|l| l.connection_id == legacy.connection_id && l.model == legacy.model)
            {
                Some(existing) => {
                    existing.locked_until_ms = existing.locked_until_ms.max(legacy.locked_until_ms);
                }
                None => out.push(legacy),
            }
        }
    }
    out
}

/// Connections selectable for `model` at `now_ms`: no active
/// model-specific or account-level lock, not `exclude_id`.
/// Input order (priority order from the store) is preserved.
pub fn filter_available_connections(
    connections: &[Value],
    locks: &[AccountLock],
    model: Option<&str>,
    now_ms: i64,
    exclude_id: Option<&str>,
) -> Vec<Value> {
    let merged = merged_locks(connections, locks);
    connections
        .iter()
        .filter(|conn| {
            let Some(id) = conn.get("id").and_then(Value::as_str) else {
                return false;
            };
            if exclude_id == Some(id) {
                return false;
            }
            governing_lock(&merged, id, model, now_ms).is_none()
        })
        .cloned()
        .collect()
}

/// Earliest moment any of `connections` becomes selectable for
/// `model` again (for `Retry-After` / reset display), or `None`
/// when at least one is already available / none are locked.
pub fn earliest_unlock_ms(
    connections: &[Value],
    locks: &[AccountLock],
    model: Option<&str>,
    now_ms: i64,
) -> Option<i64> {
    let merged = merged_locks(connections, locks);
    let mut earliest: Option<i64> = None;
    for conn in connections {
        let Some(id) = conn.get("id").and_then(Value::as_str) else {
            continue;
        };
        // `?`: one available now -> None overall.
        let lock = governing_lock(&merged, id, model, now_ms)?;
        earliest = Some(match earliest {
            Some(e) => e.min(lock.locked_until_ms),
            None => lock.locked_until_ms,
        });
    }
    earliest
}

/// Store-backed selection: connections of `provider` (priority
/// order) minus locked/excluded ones.
pub fn select_available(
    store: &SqliteStore,
    provider: &str,
    model: Option<&str>,
    now_ms: i64,
    exclude_id: Option<&str>,
) -> Result<Vec<Value>, String> {
    let connections = store.get_connections_by_provider(provider)?;
    let locks = store.list_account_locks(Some(provider))?;
    Ok(filter_available_connections(
        &connections,
        &locks,
        model,
        now_ms,
        exclude_id,
    ))
}

/// Record an account failure: persist a lock expiring
/// `cooldown_ms` after `now_ms` for `model` (account-level when
/// `None`/empty). Survives restart via `accountLocks`.
#[allow(clippy::too_many_arguments)]
pub fn mark_account_failure(
    store: &SqliteStore,
    connection_id: &str,
    provider: &str,
    model: Option<&str>,
    cooldown_ms: i64,
    backoff_level: i64,
    reason: Option<&str>,
    now_ms: i64,
) -> Result<AccountLock, String> {
    let lock = AccountLock {
        connection_id: connection_id.to_string(),
        provider: provider.to_string(),
        model: match model {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => ACCOUNT_LOCK_ALL.to_string(),
        },
        locked_until_ms: now_ms + cooldown_ms.max(0),
        backoff_level,
        reason: reason.map(str::to_string),
        updated_at_ms: now_ms,
    };
    store.upsert_account_lock(&lock)?;
    Ok(lock)
}

/// Record a success: clear every lock for the connection
/// (oracle `resetAccountState`).
pub fn mark_account_success(store: &SqliteStore, connection_id: &str) -> Result<usize, String> {
    store.clear_account_lock(connection_id, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn conn(id: &str) -> Value {
        json!({"id": id, "provider": "claude", "priority": 1})
    }

    #[test]
    fn selection_filters_model_and_account_locks() {
        let conns = vec![conn("a"), conn("b"), conn("c")];
        let locks = vec![
            AccountLock {
                connection_id: "a".into(),
                provider: "claude".into(),
                model: "sonnet".into(),
                locked_until_ms: 2_000,
                backoff_level: 1,
                reason: None,
                updated_at_ms: 0,
            },
            AccountLock {
                connection_id: "b".into(),
                provider: "claude".into(),
                model: ACCOUNT_LOCK_ALL.into(),
                locked_until_ms: 3_000,
                backoff_level: 2,
                reason: None,
                updated_at_ms: 0,
            },
        ];
        // a locked for sonnet only; b locked for everything.
        let got = filter_available_connections(&conns, &locks, Some("sonnet"), 1_000, None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["id"], "c");
        let got = filter_available_connections(&conns, &locks, Some("haiku"), 1_000, None);
        assert_eq!(got.len(), 2);
        // After expiry all return; exclude_id still honoured.
        let got = filter_available_connections(&conns, &locks, Some("sonnet"), 3_000, Some("c"));
        assert_eq!(got.len(), 2);
        // Legacy flat field on the record locks even with no table row.
        let legacy = vec![json!({
            "id": "x", "provider": "claude",
            "modelLock___all": "1970-01-01T00:00:05.000Z"
        })];
        assert!(filter_available_connections(&legacy, &[], None, 1_000, None).is_empty());
        assert_eq!(
            filter_available_connections(&legacy, &[], None, 6_000, None).len(),
            1
        );
        // Earliest unlock: none available -> min expiry.
        assert_eq!(
            earliest_unlock_ms(&conns[..2], &locks, Some("sonnet"), 1_000),
            Some(2_000)
        );
        assert_eq!(
            earliest_unlock_ms(&conns, &locks, Some("sonnet"), 1_000),
            None
        );
    }

    #[test]
    fn lock_persists_across_restart_and_backfills_legacy() {
        let dir = std::env::temp_dir().join(format!(
            "openproxy-lock-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("locks.db");
        let now = 1_700_000_000_000i64;
        {
            let store = SqliteStore::open(&db).unwrap();
            let c1 = store
                .create_provider_connection(&json!({
                    "provider": "claude", "authType": "apikey",
                    "name": "one", "apiKey": "test"
                }))
                .unwrap();
            let c2 = store
                .create_provider_connection(&json!({
                    "provider": "claude", "authType": "apikey",
                    "name": "two", "apiKey": "test"
                }))
                .unwrap();
            let (id1, id2) = (
                c1["id"].as_str().unwrap().to_string(),
                c2["id"].as_str().unwrap().to_string(),
            );
            // Stash ids for the reopen blocks below.
            std::fs::write(dir.join("ids"), format!("{id1}\n{id2}")).unwrap();
            mark_account_failure(
                &store,
                &id1,
                "claude",
                Some("sonnet"),
                60_000,
                2,
                Some("429"),
                now,
            )
            .unwrap();
            let got =
                select_available(&store, "claude", Some("sonnet"), now + 1_000, None).unwrap();
            assert_eq!(got.len(), 1);
            assert_eq!(got[0]["id"], id2.as_str());
        }
        // "Restart": reopen the same file; the lock must still apply.
        let ids = std::fs::read_to_string(dir.join("ids")).unwrap();
        let mut ids = ids.lines();
        let (id1, id2) = (
            ids.next().unwrap().to_string(),
            ids.next().unwrap().to_string(),
        );
        {
            let store = SqliteStore::open(&db).unwrap();
            let lock = store
                .governing_account_lock(&id1, Some("sonnet"), now + 1_000)
                .unwrap()
                .expect("lock survives restart");
            assert_eq!(lock.locked_until_ms, now + 60_000);
            assert_eq!(lock.backoff_level, 2);
            assert_eq!(lock.reason.as_deref(), Some("429"));
            // Other models unaffected; expiry frees the account.
            assert!(
                store
                    .governing_account_lock(&id1, Some("haiku"), now + 1_000)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                select_available(&store, "claude", Some("sonnet"), now + 61_000, None)
                    .unwrap()
                    .len(),
                2
            );
            // Success clears; prune removes expired rows.
            mark_account_failure(&store, &id2, "claude", None, 5_000, 1, None, now).unwrap();
            assert_eq!(mark_account_success(&store, &id2).unwrap(), 1);
            assert_eq!(store.prune_expired_account_locks(now + 61_000).unwrap(), 1);
            assert!(store.list_account_locks(None).unwrap().is_empty());
        }
        // Legacy backfill: a pre-migration DB whose connection JSON
        // carries modelLock_* (and no accountLocks table / meta)
        // gets locks migrated on open, exactly once.
        let legacy_db = dir.join("legacy.db");
        {
            let store = SqliteStore::open(&legacy_db).unwrap();
            let old = store
                .create_provider_connection(&json!({
                    "provider": "claude", "authType": "apikey",
                    "name": "old", "apiKey": "test"
                }))
                .unwrap();
            let old_id = old["id"].as_str().unwrap().to_string();
            std::fs::write(dir.join("old-id"), &old_id).unwrap();
            store
                .update_provider_connection(
                    &old_id,
                    &json!({
                        "modelLock_sonnet": "2030-01-01T00:00:00.000Z",
                        "backoffLevel": 4
                    }),
                )
                .unwrap();
            // Simulate pre-migration state: drop table + meta flag.
            // (Reopen then performs the migration.)
            drop(store);
            let conn = rusqlite_free_exec(&legacy_db);
            assert!(conn);
        }
        let old_id = std::fs::read_to_string(dir.join("old-id")).unwrap();
        {
            let store = SqliteStore::open(&legacy_db).unwrap();
            let locks = store.account_locks_for(&old_id).unwrap();
            assert_eq!(locks.len(), 1, "{locks:?}");
            assert_eq!(locks[0].model, "sonnet");
            assert_eq!(locks[0].backoff_level, 4);
            // Clear it; reopening must not resurrect from legacy JSON.
            store.clear_account_lock(&old_id, None).unwrap();
        }
        {
            let store = SqliteStore::open(&legacy_db).unwrap();
            assert!(store.account_locks_for(&old_id).unwrap().is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Drop accountLocks + backfill meta via a fresh store handle
    /// is not exposed; use the sqlite3 CLI when present, else the
    /// python stdlib. Test-only helper.
    fn rusqlite_free_exec(db: &std::path::Path) -> bool {
        let script = format!(
            "import sqlite3; c=sqlite3.connect({db:?}); \
             c.execute('DROP TABLE IF EXISTS accountLocks'); \
             c.execute(\"DELETE FROM _meta WHERE key='accountLocksBackfillV1'\"); \
             c.commit()",
            db = db.to_string_lossy()
        );
        // Windows usually has `python`, not `python3` (the latter
        // may be the Microsoft Store stub); try both.
        ["python3", "python"].iter().any(|py| {
            std::process::Command::new(py)
                .args(["-c", &script])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
    }
}
