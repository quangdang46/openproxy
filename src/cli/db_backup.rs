//! `openproxy db backup *` — server-side `db.json` snapshot lifecycle.
//!
//! Backed by `/api/db-backups*` + `/api/db/reload` on the running server
//! (`src/server/api/db_backups.rs`). These are *different* from `db
//! export`/`db import`, which move a whole JSON snapshot through
//! `/api/db/export` + `/api/settings/database`: backups are timestamped
//! files under `${DATA_DIR}/db_backups/` managed by `BackupManager`
//! (`src/db/backups.rs`) with retention pruning, and restore/import take a
//! pre-operation safety snapshot automatically.
//!
//! Destructive verbs (`restore`, `import`, `delete`, `prune`) require
//! `--yes` — same convention as `quota reset --yes`.
//!
//! `export`/`import` may need the dashboard password re-auth
//! (`x-op-password` header) when the server has `requireLogin` + a stored
//! password AND the caller authenticated with a dashboard session rather
//! than a management API key. The CLI always sends an API key when one is
//! configured, in which case the server skips re-auth; `--password` is
//! still accepted for parity with the dashboard contract.

use std::path::PathBuf;

use clap::Subcommand;
use serde_json::{json, Value};

use crate::cli::output::{emit_error, emit_robot, humanln, OutputCtx};
use crate::cli::runtime::{rt_error_to_exit, Runtime};

#[derive(Debug, Clone, Subcommand)]
pub enum BackupCmd {
    /// List stored snapshots (newest first) plus retention settings.
    List,
    /// Take a manual snapshot of the current database.
    Create,
    /// Restore a snapshot by id (`db_<timestamp>_<reason>.json`). The server
    /// takes a `pre-restore` safety snapshot first. Requires `--yes`.
    Restore {
        /// Backup id as shown by `db backup list`.
        backup_id: String,
        /// Confirm the destructive restore.
        #[arg(long)]
        yes: bool,
    },
    /// Delete one snapshot by id. Requires `--yes`.
    Delete {
        /// Backup id as shown by `db backup list`.
        backup_id: String,
        /// Confirm the deletion.
        #[arg(long)]
        yes: bool,
    },
    /// Prune old snapshots (`DELETE /api/db-backups`). Keeps the newest
    /// `--keep-latest` files (server default when omitted) and drops files
    /// older than `--retention-days` (server default when omitted).
    /// Requires `--yes`.
    Prune {
        /// Maximum number of snapshots to keep (newest first).
        #[arg(long)]
        keep_latest: Option<usize>,
        /// Drop snapshots older than this many days.
        #[arg(long)]
        retention_days: Option<u64>,
        /// Confirm the pruning.
        #[arg(long)]
        yes: bool,
    },
    /// Download the full database snapshot as JSON
    /// (`GET /api/db-backups/export`). With `--out` writes the attachment to
    /// disk; otherwise the parsed JSON is emitted as the envelope's `data`.
    Export {
        /// Write the snapshot to this path instead of stdout/envelope.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Dashboard password for servers with `requireLogin` enabled.
        /// Usually unnecessary — a valid management API key skips re-auth.
        #[arg(long, hide_env_values = true)]
        password: Option<String>,
    },
    /// Upload a snapshot file (`POST /api/db-backups/import`, multipart
    /// `file` field). The server takes a `pre-import` safety snapshot first.
    /// Accepts `-` for stdin. Requires `--yes`.
    Import {
        /// Path to the JSON snapshot (or `-` for stdin).
        path: String,
        /// Dashboard password for servers with `requireLogin` enabled.
        #[arg(long, hide_env_values = true)]
        password: Option<String>,
        /// Confirm the destructive import.
        #[arg(long)]
        yes: bool,
    },
}

pub async fn run(cmd: BackupCmd, rt: &Runtime, ctx: OutputCtx) -> anyhow::Result<i32> {
    match cmd {
        BackupCmd::List => run_list(rt, ctx).await,
        BackupCmd::Create => run_create(rt, ctx).await,
        BackupCmd::Restore { backup_id, yes } => run_restore(rt, ctx, backup_id, yes).await,
        BackupCmd::Delete { backup_id, yes } => run_delete(rt, ctx, backup_id, yes).await,
        BackupCmd::Prune {
            keep_latest,
            retention_days,
            yes,
        } => run_prune(rt, ctx, keep_latest, retention_days, yes).await,
        BackupCmd::Export { out, password } => run_export(rt, ctx, out, password).await,
        BackupCmd::Import {
            path,
            password,
            yes,
        } => run_import(rt, ctx, path, password, yes).await,
    }
}

fn confirm_or_error(ctx: OutputCtx, action: &str) -> anyhow::Result<i32> {
    Ok(emit_error(
        ctx,
        "usage",
        &format!("{action} is destructive; re-run with --yes to confirm"),
    )?)
}

async fn run_list(rt: &Runtime, ctx: OutputCtx) -> anyhow::Result<i32> {
    match rt.get_json("/api/db-backups").await {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.db.backup.list", payload)?;
            } else {
                let backups = payload
                    .get("backups")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if backups.is_empty() {
                    humanln(ctx, "no backups stored");
                } else {
                    humanln(ctx, "Backups (newest first):");
                    for b in &backups {
                        let id = b.get("id").and_then(Value::as_str).unwrap_or("?");
                        let reason = b.get("reason").and_then(Value::as_str).unwrap_or("?");
                        let size = b.get("size").and_then(Value::as_u64).unwrap_or(0);
                        let created = b
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        humanln(ctx, format!("  {id}  {size}B  {reason}  {created}"));
                    }
                }
                let max = payload.get("maxFiles").cloned().unwrap_or(Value::Null);
                let days = payload
                    .get("retentionDays")
                    .cloned()
                    .unwrap_or(Value::Null);
                humanln(ctx, format!("retention: maxFiles={max} retentionDays={days}"));
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_create(rt: &Runtime, ctx: OutputCtx) -> anyhow::Result<i32> {
    match rt.put_empty("/api/db-backups").await {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.db.backup.create", payload)?;
            } else {
                let created = payload.get("created").and_then(Value::as_bool) == Some(true);
                if created {
                    let id = payload
                        .get("backup")
                        .and_then(|b| b.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("?");
                    humanln(ctx, format!("backup created: {id}"));
                } else {
                    let msg = payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("backup skipped");
                    humanln(ctx, format!("backup skipped: {msg}"));
                }
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_restore(
    rt: &Runtime,
    ctx: OutputCtx,
    backup_id: String,
    yes: bool,
) -> anyhow::Result<i32> {
    if !yes {
        return confirm_or_error(ctx, "db backup restore");
    }
    let body = json!({ "backupId": backup_id });
    match rt.post_json("/api/db-backups/restore", &body).await {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.db.backup.restore", payload)?;
            } else {
                let restored = payload.get("restored").and_then(Value::as_bool) == Some(true);
                if restored {
                    humanln(
                        ctx,
                        format!(
                            "restored {} ({} providers, {} combos, {} api keys)",
                            backup_id,
                            payload
                                .get("providerCount")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            payload
                                .get("comboCount")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            payload
                                .get("apiKeyCount")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                        ),
                    );
                } else {
                    humanln(ctx, format!("restore did not complete for {backup_id}"));
                }
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_delete(
    rt: &Runtime,
    ctx: OutputCtx,
    backup_id: String,
    yes: bool,
) -> anyhow::Result<i32> {
    if !yes {
        return confirm_or_error(ctx, "db backup delete");
    }
    let path = format!("/api/db-backups/{}", urlencoding(&backup_id));
    match rt.delete_json(&path).await {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.db.backup.delete", payload)?;
            } else {
                humanln(ctx, format!("deleted backup {backup_id}"));
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_prune(
    rt: &Runtime,
    ctx: OutputCtx,
    keep_latest: Option<usize>,
    retention_days: Option<u64>,
    yes: bool,
) -> anyhow::Result<i32> {
    if !yes {
        return confirm_or_error(ctx, "db backup prune");
    }
    let mut body = serde_json::Map::new();
    if let Some(n) = keep_latest {
        body.insert("keepLatest".to_string(), json!(n));
    }
    if let Some(d) = retention_days {
        body.insert("retentionDays".to_string(), json!(d));
    }
    let body = Value::Object(body);
    match rt.delete_json_body("/api/db-backups", &body).await {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.db.backup.prune", payload)?;
            } else {
                let result = payload.get("result").cloned().unwrap_or(Value::Null);
                let deleted = result
                    .get("deletedFiles")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let kept = result
                    .get("keptFiles")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                humanln(ctx, format!("pruned {deleted} backup(s); {kept} kept"));
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_export(
    rt: &Runtime,
    ctx: OutputCtx,
    out: Option<PathBuf>,
    password: Option<String>,
) -> anyhow::Result<i32> {
    let extra = password_headers(password.as_deref());
    match rt.get_bytes("/api/db-backups/export", &extra).await {
        Ok((bytes, _content_type, disposition)) => {
            let filename = filename_from_disposition(disposition.as_deref())
                .unwrap_or_else(|| "openproxy-backup.json".to_string());
            if let Some(path) = out {
                let target = if path.is_dir() {
                    path.join(&filename)
                } else {
                    path
                };
                if let Err(e) = std::fs::write(&target, &bytes) {
                    return Ok(emit_error(
                        ctx,
                        "other",
                        &format!("write {}: {}", target.display(), e),
                    )?);
                }
                if ctx.is_robot() {
                    emit_robot(
                        "openproxy.v1.db.backup.export",
                        json!({
                            "written": target.to_string_lossy(),
                            "filename": filename,
                            "bytes": bytes.len(),
                        }),
                    )?;
                } else {
                    humanln(
                        ctx,
                        format!("exported {} bytes to {}", bytes.len(), target.display()),
                    );
                }
            } else if ctx.is_robot() {
                // Emit the snapshot itself as `data`, same contract as
                // `db export` without `--out`.
                let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                emit_robot("openproxy.v1.db.backup.export", payload)?;
            } else {
                // Human mode: pretty-print the snapshot to stdout.
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(v) => println!(
                        "{}",
                        serde_json::to_string_pretty(&v).unwrap_or_default()
                    ),
                    Err(_) => {
                        use std::io::Write;
                        let mut stdout = std::io::stdout().lock();
                        let _ = stdout.write_all(&bytes);
                        let _ = stdout.flush();
                    }
                }
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_import(
    rt: &Runtime,
    ctx: OutputCtx,
    path: String,
    password: Option<String>,
    yes: bool,
) -> anyhow::Result<i32> {
    if !yes {
        return confirm_or_error(ctx, "db backup import");
    }
    let bytes = match read_input_bytes(&path) {
        Ok(b) => b,
        Err(e) => {
            return Ok(emit_error(
                ctx,
                "usage",
                &format!("cannot read {path}: {e}"),
            )?);
        }
    };
    if bytes.len() > 100 * 1024 * 1024 {
        return Ok(emit_error(
            ctx,
            "validation",
            "import file exceeds the server's 100 MB limit",
        )?);
    }
    // Pre-validate JSON so a corrupt upload fails fast client-side (the
    // server would reject it anyway after taking its pre-import snapshot).
    if serde_json::from_slice::<Value>(&bytes).is_err() {
        return Ok(emit_error(
            ctx,
            "validation",
            "import file is not valid JSON",
        )?);
    }
    let filename = PathBuf::from(&path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "backup.json".to_string());
    let extra = password_headers(password.as_deref());
    match rt
        .post_multipart("/api/db-backups/import", "file", &filename, bytes, &extra)
        .await
    {
        Ok(payload) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.db.backup.import", payload)?;
            } else {
                humanln(ctx, "db backup import: ok");
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

/// `x-op-password` header pair for the dashboard-password re-auth, or an
/// empty list when no password was supplied.
fn password_headers(password: Option<&str>) -> Vec<(String, String)> {
    password
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| ("x-op-password".to_string(), p.to_string()))
        .into_iter()
        .collect()
}

/// Extract `filename="..."` from a `Content-Disposition` header value.
fn filename_from_disposition(disposition: Option<&str>) -> Option<String> {
    let value = disposition?;
    for part in value.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename=") {
            let name = rest.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Minimal percent-encoding for a single path segment (backup ids are
/// `db_<ts>_<reason>.json` — only `_`/`.`/`-`/digits, but encode defensively).
fn urlencoding(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn read_input_bytes(spec: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    if spec == "-" {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf)?;
        Ok(buf)
    } else {
        std::fs::read(PathBuf::from(spec))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_from_disposition_parses_attachment() {
        assert_eq!(
            filename_from_disposition(Some(
                "attachment; filename=\"openproxy-export-2026.json\""
            )),
            Some("openproxy-export-2026.json".to_string())
        );
        assert_eq!(filename_from_disposition(None), None);
        assert_eq!(
            filename_from_disposition(Some("attachment")),
            None
        );
    }

    #[test]
    fn urlencoding_leaves_safe_chars() {
        assert_eq!(
            urlencoding("db_2026-01-01T00-00-00-000Z_manual.json"),
            "db_2026-01-01T00-00-00-000Z_manual.json"
        );
        assert_eq!(urlencoding("a/b"), "a%2Fb");
    }
}
