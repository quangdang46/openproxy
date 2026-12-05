use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use arc_swap::ArcSwap;
use serde_json::Value;
use tokio::fs;
use tokio::sync::RwLock;

use crate::types::{
    AppDb, Combo, DailySummary, ModelAliasTarget, ProviderConnection, ProviderNode, UsageDb,
};

pub mod backups;
pub mod crypto;
pub mod sqlite;
pub mod watcher;

/// `UsageDb::normalize` re-derives `daily_summary` from `history`, but
/// retention prunes `usageHistory` at 30 days while the `usageDaily` rollup
/// keeps 90 — deriving alone silently drops the older days. Carry them over;
/// a day in both keeps the derived value, so this call's appends are counted.
fn retain_rolled_up_days(
    mut derived: BTreeMap<String, DailySummary>,
    rolled_up: BTreeMap<String, DailySummary>,
) -> BTreeMap<String, DailySummary> {
    for (date_key, day) in rolled_up {
        derived.entry(date_key).or_insert(day);
    }
    derived
}

/// Read a legacy JSON file if it is present and hand it to `import`, returning
/// whether it was there. Parses as plain JSON — the encrypted `db.json`
/// envelope has its own call site.
async fn import_legacy_json(
    sqlite: &sqlite::SqliteDb,
    path: &Path,
    import: fn(&sqlite::SqliteDb, &Value) -> anyhow::Result<usize>,
) -> anyhow::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let bytes = fs::read(path)
        .await
        .with_context(|| format!("read legacy {}", path.display()))?;
    let value: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse legacy {}", path.display()))?;
    let sq = sqlite.clone();
    let imported = tokio::task::spawn_blocking(move || import(&sq, &value))
        .await
        .with_context(|| format!("spawn_blocking for {} import", path.display()))??;
    tracing::info!(
        target: "openproxy::db",
        file = %path.display(),
        imported,
        "legacy JSON imported into SQLite"
    );
    Ok(true)
}

#[derive(Debug, Clone, Default)]
pub struct ProviderConnectionFilter {
    pub provider: Option<String>,
    pub is_active: Option<bool>,
}

pub struct Db {
    pub data_dir: PathBuf,
    pub sqlite: sqlite::SqliteDb,
    pub snapshot: ArcSwap<AppDb>,
    pub usage_snapshot: ArcSwap<UsageDb>,
    write_lock: RwLock<()>,
}

/// Decrypt every provider connection in an `AppDb` built from a SQLite
/// `export_all`. The in-memory snapshot must hold plaintext credentials;
/// SQLite's `data` column holds ciphertext. Decryption is a no-op when
/// `OPENPROXY_ENCRYPTION_KEY` is unset (plaintext mode), and `decrypt_opt`
/// fails-loud (clears) ciphertext that can't be decrypted.
/// Decrypt the settings blob's credential fields alongside the connections.
///
/// The settings row is written with `oidc_client_secret` and
/// `outbound_proxy_url` encrypted, but the in-memory snapshot has to hold them
/// decrypted for the OIDC login flow and the outbound proxy client to work —
/// the same boundary invariant `decrypt_snapshot_connections` exists for.
fn decrypt_snapshot_settings(app_db: &mut AppDb) {
    let key = crate::db::crypto::encryption_key().unwrap_or_default();
    if key.is_empty() {
        return;
    }
    let mut settings = app_db.settings.clone();
    crate::db::crypto::decrypt_settings(&mut settings, &key);
    app_db.settings = settings;
}

fn decrypt_snapshot_connections(app_db: &mut AppDb) {
    let key = crate::db::crypto::encryption_key().unwrap_or_default();
    if key.is_empty() {
        return;
    }
    for conn in &mut app_db.provider_connections {
        crate::db::crypto::decrypt_connection(conn, &key);
    }
}

impl Db {
    pub async fn load() -> anyhow::Result<Self> {
        let configured = std::env::var_os("DATA_DIR").map(PathBuf::from);
        let default = default_data_dir();

        match &configured {
            Some(dir) => match Self::load_from(dir).await {
                Ok(db) => Ok(db),
                Err(err) if is_permission_denied(&err) && *dir != default => {
                    tracing::warn!(
                        target: "openproxy::db",
                        configured = %dir.display(),
                        fallback = %default.display(),
                        "DATA_DIR not writable (permission denied); falling back to default"
                    );
                    Self::load_from(&default).await
                }
                Err(err) => Err(err),
            },
            None => Self::load_from(&default).await,
        }
    }

    pub async fn load_from(data_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        fs::create_dir_all(&data_dir).await?;

        // SQLite is the sole runtime store — mandatory, no fallback.
        let sqlite_path = data_dir.join("openproxy.sqlite");
        let sqlite = sqlite::SqliteDb::open(&sqlite_path).map_err(|e| {
            anyhow::anyhow!(
                "Failed to open SQLite DB at {}: {}",
                sqlite_path.display(),
                e
            )
        })?;

        // ---- One-time migration from the legacy JSON files ----
        let migrated_marker = data_dir.join(".migrated-from-json");
        let db_json_path = data_dir.join("db.json");
        let usage_json_path = data_dir.join("usage.json");
        let disabled_json_path = data_dir.join("disabledModels.json");
        let details_json_path = data_dir.join("request-details.json");
        let has_legacy = [
            &db_json_path,
            &usage_json_path,
            &disabled_json_path,
            &details_json_path,
        ]
        .iter()
        .any(|path| path.exists());

        if !migrated_marker.exists() && has_legacy {
            tracing::info!(
                target: "openproxy::db",
                "Legacy JSON files detected — importing into SQLite once"
            );

            if db_json_path.exists() {
                let bytes = fs::read(&db_json_path)
                    .await
                    .with_context(|| format!("read legacy {}", db_json_path.display()))?;
                // Try decrypted+checksum read first, fall back to plain JSON.
                let app_db_value = match crate::db::crypto::open_db(
                    &bytes,
                    crate::db::crypto::encryption_key().as_deref(),
                ) {
                    Ok(db) => serde_json::to_value(db)?,
                    Err(_) => {
                        let parsed: Value = serde_json::from_slice(&bytes)
                            .with_context(|| format!("parse legacy {}", db_json_path.display()))?;
                        parsed
                    }
                };
                let sq = sqlite.clone();
                tokio::task::spawn_blocking(move || {
                    crate::db::sqlite::import::import_db(&sq, &app_db_value)
                })
                .await
                .context("spawn_blocking for db.json import")??;
                tracing::info!(target: "openproxy::db", "db.json imported into SQLite");
            }

            import_legacy_json(&sqlite, &usage_json_path, sqlite::import::import_usage).await?;
            import_legacy_json(
                &sqlite,
                &disabled_json_path,
                sqlite::import::import_legacy_disabled,
            )
            .await?;
            import_legacy_json(
                &sqlite,
                &details_json_path,
                sqlite::import::import_legacy_details,
            )
            .await?;

            // Written only after every file landed, so a failed import leaves
            // the gate open for the next boot instead of stranding the rest.
            fs::write(&migrated_marker, b"1").await.with_context(|| {
                format!("write migrated marker at {}", migrated_marker.display())
            })?;
            tracing::info!(
                target: "openproxy::db",
                "Legacy JSON import complete — wrote {}",
                migrated_marker.display()
            );
        }

        // ---- Read snapshot from SQLite ----
        let sq = sqlite.clone();
        let (app_db, usage_db) =
            tokio::task::spawn_blocking(move || -> anyhow::Result<(AppDb, UsageDb)> {
                let app_db = sq.with_conn(|conn| -> rusqlite::Result<AppDb> {
                    let json_val = crate::db::sqlite::export::export_all(conn)
                        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                    Ok(AppDb::from_json_value(json_val))
                })?;
                // SQLite stores ciphertext in the `data` column; the in-memory
                // snapshot must hold plaintext so credential checks and the
                // executors see real tokens (H20 boundary invariant).
                let mut app_db = app_db;
                decrypt_snapshot_connections(&mut app_db);
                decrypt_snapshot_settings(&mut app_db);
                let usage_db = sq.with_conn(|conn| -> rusqlite::Result<UsageDb> {
                    let json_val = crate::db::sqlite::export::export_usage_impl(conn)
                        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                    let mut usage_db = UsageDb::from_json_value(json_val);
                    usage_db.daily_summary = retain_rolled_up_days(
                        std::mem::take(&mut usage_db.daily_summary),
                        sqlite::repo::usage_repo::all_daily(conn)?,
                    );
                    Ok(usage_db)
                })?;
                Ok((app_db, usage_db))
            })
            .await
            .context("spawn_blocking for initial SQLite snapshot")??;

        Ok(Self {
            data_dir,
            sqlite,
            snapshot: ArcSwap::from_pointee(app_db),
            usage_snapshot: ArcSwap::from_pointee(usage_db),
            write_lock: RwLock::new(()),
        })
    }

    pub fn snapshot(&self) -> Arc<AppDb> {
        self.snapshot.load_full()
    }

    /// Reload the in-memory AppDb snapshot from SQLite.
    /// Used when an external process (e.g. CLI `combo create`) writes to
    /// the SQLite file directly and the server's snapshot is stale.
    pub async fn reload_snapshot(&self) -> anyhow::Result<Arc<AppDb>> {
        // Serialize the SQLite read and snapshot publication with local writes.
        let _guard = self.write_lock.write().await;
        let sq = self.sqlite.clone();
        let app_db = tokio::task::spawn_blocking(move || -> anyhow::Result<AppDb> {
            let mut app_db = sq
                .with_conn(|conn| -> rusqlite::Result<AppDb> {
                    let json_val = crate::db::sqlite::export::export_all(conn)
                        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                    Ok(AppDb::from_json_value(json_val))
                })
                .map_err(|e| anyhow::anyhow!("SQLite reload failed: {e}"))?;
            decrypt_snapshot_connections(&mut app_db);
            decrypt_snapshot_settings(&mut app_db);
            Ok(app_db)
        })
        .await
        .context("spawn_blocking for snapshot reload")??;
        let next = Arc::new(app_db);
        self.snapshot.store(next.clone());
        Ok(next)
    }

    pub fn usage_snapshot(&self) -> Arc<UsageDb> {
        self.usage_snapshot.load_full()
    }

    /// Returns a reference to the SQLite handle.
    pub fn sqlite_handle(&self) -> &sqlite::SqliteDb {
        &self.sqlite
    }

    pub fn provider_connections(
        &self,
        filter: ProviderConnectionFilter,
    ) -> Vec<ProviderConnection> {
        let snapshot = self.snapshot();
        let mut connections: Vec<_> = snapshot
            .provider_connections
            .iter()
            .filter(|connection| {
                let provider_matches = filter
                    .provider
                    .as_ref()
                    .is_none_or(|provider| &connection.provider == provider);
                let activity_matches = filter
                    .is_active
                    .is_none_or(|is_active| connection.is_active() == is_active);

                provider_matches && activity_matches
            })
            .cloned()
            .collect();

        connections.sort_by_key(|connection| connection.priority.unwrap_or(999));
        connections
    }

    pub fn provider_nodes(&self, node_type: Option<&str>) -> Vec<ProviderNode> {
        let snapshot = self.snapshot();
        snapshot
            .provider_nodes
            .iter()
            .filter(|node| node_type.is_none_or(|expected| node.r#type == expected))
            .cloned()
            .collect()
    }

    pub fn combo_by_name(&self, name: &str) -> Option<Combo> {
        let snapshot = self.snapshot();
        snapshot
            .combos
            .iter()
            .find(|combo| combo.name == name)
            .cloned()
    }

    pub fn model_aliases(&self) -> Arc<std::collections::BTreeMap<String, ModelAliasTarget>> {
        let snapshot = self.snapshot();
        Arc::new(snapshot.model_aliases.clone())
    }

    /// Incremental write — applies only the difference between the current
    /// snapshot and the mutated one to SQLite (H19). Unchanged rows are never
    /// rewritten, and the append-only `usageHistory`/`usageDaily`/
    /// `requestDetails` tables are left untouched (previously `import_db`
    /// wiped them on every config change even though the AppDb payload never
    /// contains usage data).
    ///
    /// Prefer [`update_settings`] when only the settings have changed to
    /// avoid the diff overhead entirely.
    pub async fn update<F>(&self, updater: F) -> anyhow::Result<Arc<AppDb>>
    where
        F: FnOnce(&mut AppDb),
    {
        let _guard = self.write_lock.write().await;
        let prev = (*self.snapshot()).clone();
        let mut next = prev.clone();
        updater(&mut next);
        next.normalize();

        if next != prev {
            let sq = self.sqlite.clone();
            let prev = prev.clone();
            let next = next.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                sq.with_transaction(|conn| {
                    crate::db::sqlite::patch::apply_app_db_diff(conn, &prev, &next)
                })
                .map_err(|e| anyhow::anyhow!("SQLite incremental write failed: {e}"))?;
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("spawn_blocking for update: {e}"))??;
        }
        let next = Arc::new(next);
        self.snapshot.store(next.clone());
        Ok(next)
    }

    /// Targeted settings update — mutates only the `settings` row in SQLite
    /// without rewriting the entire database (H19). Use this when only
    /// server settings have changed (e.g. a dashboard config toggle).
    pub async fn update_settings<F>(&self, updater: F) -> anyhow::Result<Arc<AppDb>>
    where
        F: FnOnce(&mut crate::types::Settings),
    {
        let _guard = self.write_lock.write().await;
        let mut next = (*self.snapshot()).clone();
        updater(&mut next.settings);
        next.normalize();
        // Persist only the settings row to SQLite, with the credential
        // fields encrypted. `next` keeps them decrypted in memory, which is
        // what the OIDC and proxy code paths read.
        let mut to_store = next.settings.clone();
        crate::db::crypto::encrypt_settings(
            &mut to_store,
            &crate::db::crypto::encryption_key().unwrap_or_default(),
        );
        let settings_str = serde_json::to_string(&to_store)?;
        let sq = self.sqlite.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            sq.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO settings(id, data) VALUES(1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
                    rusqlite::params![settings_str],
                )
            })
            .map_err(|e| anyhow::anyhow!("SQLite settings write failed: {e}"))?;
            Ok(())
        })
        .await
        .map_err(|e| anyhow::anyhow!("spawn_blocking for update_settings: {e}"))??;
        let next = Arc::new(next);
        self.snapshot.store(next.clone());
        Ok(next)
    }

    pub async fn update_usage<F>(&self, updater: F) -> anyhow::Result<Arc<UsageDb>>
    where
        F: FnOnce(&mut UsageDb),
    {
        let _guard = self.write_lock.write().await;
        let prev = (*self.usage_snapshot()).clone();
        let mut next = prev.clone();
        updater(&mut next);
        next.normalize();
        next.daily_summary = retain_rolled_up_days(
            std::mem::take(&mut next.daily_summary),
            prev.daily_summary.clone(),
        );

        if next != prev {
            // Incremental append (9router usageRepo.saveRequestUsage): only
            // the new rows are INSERTed — the DELETE-all + re-INSERT rewrite
            // previously done here (import_usage) is reserved for imports.
            let appended: Vec<crate::types::UsageEntry> = next
                .history
                .iter()
                .skip(prev.history.len())
                .cloned()
                .collect();
            if !appended.is_empty() {
                // `normalize` folded every history row into days, so an
                // appended entry's day is always present — and that fold is
                // the durable rollup, the same one 9router reads-modify-writes.
                let days: BTreeMap<String, DailySummary> = appended
                    .iter()
                    .filter_map(|entry| {
                        let date_key = sqlite::repo::usage_repo::date_key_for(entry);
                        Some((date_key.clone(), next.daily_summary.get(&date_key)?.clone()))
                    })
                    .collect();
                let sq = self.sqlite.clone();
                tokio::task::spawn_blocking(move || {
                    // 9router writes all three in one transaction: the history
                    // row, the day rollup and the lifetime counter are one
                    // fact, so they must not be able to disagree.
                    sq.with_transaction(|conn| {
                        for entry in &appended {
                            sqlite::repo::usage_repo::insert(conn, entry)?;
                        }
                        for (date_key, day) in &days {
                            sqlite::repo::usage_repo::upsert_daily(conn, date_key, day)?;
                        }
                        for _ in &appended {
                            sqlite::repo::meta_repo::increment(
                                conn,
                                sqlite::repo::meta_repo::TOTAL_REQUESTS_LIFETIME,
                            )?;
                        }
                        Ok(())
                    })
                    .map_err(|e| anyhow::anyhow!("SQLite usage append failed: {e}"))
                })
                .await
                .map_err(|e| anyhow::anyhow!("spawn_blocking for update_usage: {e}"))??;
            }
        }

        let next = Arc::new(next);
        self.usage_snapshot.store(next.clone());
        Ok(next)
    }

    /// Atomically replace the in-memory and on-disk app db with the value
    /// produced by `make_next`. Used by the backup-restore / import flows
    /// where the entire payload comes from a foreign snapshot.
    pub async fn replace_app_db<F>(&self, make_next: F) -> anyhow::Result<Arc<AppDb>>
    where
        F: FnOnce() -> AppDb,
    {
        let _guard = self.write_lock.write().await;
        let mut next = make_next();
        next.normalize();
        // Write to SQLite — the sole runtime store.
        let json_val = serde_json::to_value(&next)?;
        let sq = self.sqlite.clone();
        tokio::task::spawn_blocking(move || crate::db::sqlite::import::import_db(&sq, &json_val))
            .await
            .map_err(|e| anyhow::anyhow!("spawn_blocking for replace_app_db: {e}"))?
            .map_err(|e| anyhow::anyhow!("SQLite replace failed: {e}"))?;
        let next = Arc::new(next);
        self.snapshot.store(next.clone());
        Ok(next)
    }

    // ------------------------------------------------------------------
    // Centralized export / import
    // ------------------------------------------------------------------

    /// Serialize the current `AppDb` snapshot to pretty-printed JSON bytes.
    /// Returns a useful filename hint as well.
    ///
    /// Goes through `finalize_db` so the secrets are encrypted and the payload
    /// checksummed. This used to serialise the snapshot directly, and the
    /// snapshot deliberately holds PLAINTEXT credentials (it is decrypted on
    /// load, so the running server can use them) — so every export was a
    /// plaintext credential dump: the hourly auto-backup, the manual backup,
    /// the pre-restore and pre-import copies, and `openproxy db export`. On a
    /// deployment that had correctly set `OPENPROXY_ENCRYPTION_KEY` this still
    /// wrote every provider API key, OAuth token and dashboard bearer in the
    /// clear, which defeated encryption for the most-copied artifact an
    /// operator has. With no key set the output is unchanged, so plaintext-mode
    /// installs are unaffected.
    ///
    /// The read side already accepts both: import tries `open_db` (decrypt +
    /// checksum) and falls back to plain JSON, so older plaintext backups
    /// still restore.
    pub fn export_db(&self) -> anyhow::Result<(Vec<u8>, String)> {
        let snapshot = self.snapshot.load_full();
        let json = crate::db::crypto::finalize_db(
            snapshot.as_ref(),
            crate::db::crypto::encryption_key().as_deref(),
        )?;
        let filename = format!("openproxy-db-{}.json", chrono_like_stamp());
        Ok((json, filename))
    }

    /// Deserialize JSON bytes into `AppDb` and atomically replace the
    /// in-memory snapshot + SQLite in one write-locked operation.
    pub async fn import_db(&self, json_bytes: &[u8]) -> anyhow::Result<Arc<AppDb>> {
        let parsed: Value = serde_json::from_slice(json_bytes)?;
        if !parsed.is_object() {
            anyhow::bail!("import payload must be a JSON object");
        }
        let next = AppDb::from_json_value(parsed);
        self.replace_app_db(move || next).await
    }

    /// Serialize the current `UsageDb` snapshot to pretty-printed JSON bytes.
    pub fn export_usage_db(&self) -> anyhow::Result<(Vec<u8>, String)> {
        let snapshot = self.usage_snapshot.load_full();
        let json = serde_json::to_vec_pretty(snapshot.as_ref())?;
        let filename = format!("openproxy-usage-{}.json", chrono_like_stamp());
        Ok((json, filename))
    }

    /// Deserialize JSON bytes into `UsageDb` and atomically replace the
    /// in-memory usage snapshot + SQLite in one write-locked operation.
    /// Returns the new snapshot.
    pub async fn import_usage_db(&self, json_bytes: &[u8]) -> anyhow::Result<Arc<UsageDb>> {
        let _guard = self.write_lock.write().await;
        let parsed: Value = serde_json::from_slice(json_bytes)?;
        if !parsed.is_object() {
            anyhow::bail!("import payload must be a JSON object");
        }
        let mut next = UsageDb::from_json_value(parsed);
        next.normalize();
        let json_val = serde_json::to_value(&next)?;
        let sq = self.sqlite.clone();
        tokio::task::spawn_blocking(move || {
            crate::db::sqlite::import::import_usage(&sq, &json_val)
        })
        .await
        .map_err(|e| anyhow::anyhow!("spawn_blocking for import_usage_db: {e}"))?
        .map_err(|e| anyhow::anyhow!("SQLite usage import failed: {e}"))?;
        let next = Arc::new(next);
        self.usage_snapshot.store(next.clone());
        Ok(next)
    }
}

fn default_data_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let preferred = home.join(".openproxy");
    let legacy = home.join(".openproxy");

    if preferred.exists() || !legacy.exists() {
        preferred
    } else {
        legacy
    }
}

fn is_permission_denied(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
    })
}

/// Compact UTC timestamp safe for use in filenames (no colons).
fn chrono_like_stamp() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Split into date and time parts, replacing ':' with '-'.
    let secs_of_day = n % 86_400;
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;

    let z = n / 86_400;
    let z_i64 = z as i64 + 719_468;
    let era = if z_i64 >= 0 {
        z_i64 / 146_097
    } else {
        (z_i64 - 146_096) / 146_097
    };
    let doe = (z_i64 - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m_civ = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (if m_civ <= 2 { y + 1 } else { y }) as i32;

    format!("{:04}-{:02}-{:02}T{:02}-{:02}-{:02}Z", y, m_civ, d, h, m, s)
}

#[cfg(test)]
mod tests {
    /// The in-memory snapshot deliberately holds PLAINTEXT credentials (it is
    /// decrypted on load so the running server can use them), so an export
    /// that serialised it directly was a plaintext credential dump — the hourly
    /// auto-backup, manual backups, the pre-restore/pre-import copies, and
    /// `db export` all shipped every provider API key, OAuth token and
    /// dashboard bearer in the clear, even with `OPENPROXY_ENCRYPTION_KEY`
    /// correctly set. `export_db` now goes through `finalize_db`.
    #[test]
    fn export_db_does_not_leak_plaintext_credentials() {
        use crate::db::crypto::encryption_key;
        use crate::types::{AppDb, ProviderConnection};

        // finalize_db is what export_db now routes through; assert the
        // property directly on the serializer it delegates to, so the test
        // does not need a live Db (whose constructor requires a temp dir and
        // a running sqlite handle).
        let mut db = AppDb::default();
        let mut conn = ProviderConnection::default();
        conn.id = "conn-1".into();
        conn.provider = "acme".into();
        conn.api_key = Some("sk-PLAINTEXT-CANARY-12345".into());
        conn.access_token = Some("at-CANARY".into());
        conn.refresh_token = Some("rt-CANARY".into());
        db.provider_connections.push(conn);

        let key = "0123456789abcdef0123456789abcdef";
        let bytes = crate::db::crypto::finalize_db(&db, Some(key)).expect("serialize");
        let text = String::from_utf8(bytes).expect("utf8");

        assert!(
            !text.contains("sk-PLAINTEXT-CANARY-12345"),
            "the API key must not appear in plaintext in an export"
        );
        assert!(
            !text.contains("rt-CANARY"),
            "the refresh token must not appear in plaintext in an export"
        );
        assert!(
            text.contains("_checksum"),
            "an export carries the finalize_db checksum"
        );

        // Backward compatibility: with no key the output is plain JSON, as
        // every existing plaintext-mode install already has.
        let plain = crate::db::crypto::finalize_db(&db, None).expect("serialize");
        assert!(
            String::from_utf8_lossy(&plain).contains("sk-PLAINTEXT-CANARY-12345"),
            "with no key set the export is unchanged (plaintext mode)"
        );
        let _ = encryption_key();
    }

    use super::*;
    use crate::db::sqlite::SqliteDb;
    use crate::types::AppDb;

    #[tokio::test]
    async fn db_init_creates_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite_path = dir.path().join("openproxy.sqlite");

        // SQLite must be created and readable.
        let sqlite = SqliteDb::open(&sqlite_path).unwrap();
        assert!(sqlite_path.exists(), "SQLite file must exist");

        // An empty SQLite should export a default snapshot.
        let app_db = sqlite
            .with_conn(|conn| {
                let val = crate::db::sqlite::export::export_all(conn)?;
                Ok(AppDb::from_json_value(val))
            })
            .unwrap();
        assert_eq!(app_db.settings, Default::default());
        drop(sqlite);
    }

    #[tokio::test]
    async fn db_init_creates_usage_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite_path = dir.path().join("openproxy-usage.sqlite");

        let sqlite = SqliteDb::open(&sqlite_path).unwrap();
        let usage_db = sqlite
            .with_conn(|conn| {
                let val = crate::db::sqlite::export::export_usage_impl(conn)?;
                Ok(UsageDb::from_json_value(val))
            })
            .unwrap();
        assert!(usage_db.history.is_empty());
    }

    #[tokio::test]
    async fn reload_waits_for_a_configuration_write_to_publish() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::load_from(dir.path()).await.unwrap();
        let write_guard = db.write_lock.write().await;
        let reload = db.reload_snapshot();
        tokio::pin!(reload);

        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut reload)
                .await
                .is_err()
        );

        drop(write_guard);
        tokio::time::timeout(std::time::Duration::from_secs(1), reload)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn lifetime_counter_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::load_from(dir.path()).await.unwrap();

        db.update_usage(|usage| {
            for day in [
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:01:00Z",
                "2026-01-02T00:00:00Z",
            ] {
                usage.history.push(crate::types::UsageEntry {
                    model: "gpt-4o".into(),
                    timestamp: Some(day.into()),
                    ..Default::default()
                });
            }
        })
        .await
        .unwrap();
        assert_eq!(db.usage_snapshot().total_requests_lifetime, 3);

        // A database that predates the counter (or one pruned down) still
        // reports its stored value rather than the surviving history length.
        let sq = db.sqlite_handle();
        sq.with_conn(|conn| sqlite::repo::meta_repo::set(conn, "totalRequestsLifetime", 7))
            .unwrap();

        let reloaded = Db::load_from(dir.path()).await.unwrap();
        assert_eq!(reloaded.usage_snapshot().total_requests_lifetime, 7);
        let stored: String = sq
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT value FROM _meta WHERE key = 'totalRequestsLifetime'",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(stored, "7");
    }
}
