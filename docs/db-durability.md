# Database durability (WAL, backup, restore)

The store (`crates/db/src/sqlite_store.rs`, `SqliteStore::configure`)
opens the SQLite file in WAL journal mode with
`synchronous=NORMAL` and a 5s busy timeout. Several store
instances share one file (server, gateway usage writer,
background refresh), each on its own connection.

## What survives what

| Event | Result |
| --- | --- |
| Process crash / `kill -9` | All committed transactions survive. On reopen, SQLite replays the `-wal` file; a transaction is never half-applied. Covered by `crates/db/tests/durability.rs` (`kill9_mid_write_recovers_committed_prefix`, `crash_after_restore_keeps_restored_state_then_writes`). |
| Graceful shutdown (SIGINT/SIGTERM) | The last connection to close checkpoints the WAL into the main file and removes `-wal`/`-shm`. |
| OS crash / power loss | The database is never corrupted, but with `synchronous=NORMAL` the most recent committed transactions (since the last checkpoint sync) may be lost. This is the NORMAL-vs-FULL tradeoff below. |
| Backup taken while WAL is uncheckpointed | The JSON backup (`/api/db-backups`, export) captures the latest committed state, including frames that exist only in `-wal`: `SqliteStore::dump_snapshot` reads all tables in one read transaction, so the dump is a single point in time even while other connections write. A read error aborts the backup instead of writing empty arrays. The backup file itself is fsynced before success is reported. |
| Restore / import | `replace_snapshot` is one transaction: a crash mid-restore leaves either the old or the restored state, never a mix. Writes after a restore layer onto the restored state normally. |

## Copying the database file by hand

Prefer the JSON backup/export. If you copy files manually:

- **Stop the server first** (graceful shutdown checkpoints), or
  copy `openproxy.db` **and** `openproxy.db-wal` together. The
  `-shm` file is an index and is rebuilt if absent.
- Copying only `openproxy.db` while the server is running (or
  after a crash) silently loses every transaction still in the
  WAL. This is pinned by
  `backup_captures_uncheckpointed_wal_and_file_copy_rules`.
- **Never** replace `openproxy.db` with an older copy while a
  newer `openproxy.db-wal` is still present: SQLite cannot tell
  the WAL belongs to a different incarnation of the file, and
  will replay it over the restored copy — silently resurrecting
  the newer state (verified experimentally; `integrity_check`
  still reports `ok`). Delete `-wal` and `-shm` whenever you
  swap the main file by hand. There is no in-product file-level
  restore; this only bites manual file surgery.

## `synchronous=NORMAL` vs `FULL` (owner decision)

Current setting: `NORMAL` (paired with WAL only; if WAL is
unavailable the default is left alone).

- `FULL` fsyncs the WAL on every commit: no committed
  transaction is lost even on power loss.
- `NORMAL` syncs the WAL at checkpoint boundaries: commits
  survive a process crash, but an OS crash / power loss can
  drop the most recent transactions. The data at risk is
  whatever was written since the last checkpoint — typically
  usage rows, but the same file also holds settings, API keys,
  and provider credentials, so a just-rotated key or a
  just-completed restore could roll back on power loss.

Usage writes are group-committed (`SqliteStore::record_usage_detail`
in `crates/db/src/sqlite_store.rs`): the kv row and its
`usageHistory` / `usageDaily` / `requestDetails` mirrors commit in
one transaction, and concurrent chats coalesce into batched
transactions (leader/waiter, no timer or deferred queue — a call
returns only after its row commits, so graceful shutdown has no
queued usage to flush). This replaced four serialized commits per
chat; a crash can no longer leave a half-recorded request.

Measured write cost (`crates/db/examples/usage_bench.rs`,
2000 requests × the gateway's then-current 4-write sequence,
release build, bench DB on this workspace's btrfs filesystem —
fsync on tmpfs would be meaningless; reproduce with
`OPENPROXY_BENCH_DIR` + `OPENPROXY_BENCH_SYNC`). The bench now
drives `record_usage_detail` (sequential + concurrent phases), so
re-running it measures one commit per request — or fewer under
concurrency — instead of four:

| Setting | p50 / request | p95 | mean |
| --- | --- | --- | --- |
| `NORMAL` (current) | 1.1–1.4 ms | 3.4–59 ms | 3.4–8.1 ms |
| `FULL` | 94–96 ms | 192–201 ms | 105–110 ms |

(Two alternating reps each, 2026-12-13, under parallel build
load, hence the wide NORMAL tail. The `FULL` numbers are
dominated by ~24 ms fsyncs on this VM's virtual disk — far
slower than a typical local NVMe, where the same change would
cost roughly 0.1–1 ms per commit instead. Treat the ratio as
"fsync-bound", not as a universal constant; re-measure on the
target disk before deciding.)

Recommendation: keep `NORMAL` unless losing the last
seconds-to-minutes of writes on power loss is unacceptable for
the deployment; the latency cost of `FULL` is paid on every
proxied request's usage write. Switching is a one-line change
in `SqliteStore::configure` if the owner decides otherwise.
