//! `/api/db-backups*` route handlers.
//!
//! Oracle note: there is no `js/9router/src/app/api/db-backups/*` route in
//! this checkout's 9router oracle (`js/9router/src/app/api` has no
//! `db-backups` dir). The contract here follows the OpenProxy reference
//! implementation (`reference/openproxy/src/server/api/db_backups.rs`) and the
//! OpenProxy UI (`web/src/components/DbBackupsPageClient.tsx`).
//!
//! Filesystem-backed snapshots under `<data_dir>/db_backups/` (reference
//! `BackupManager`), named `db_<utc-no-colons>_<reason>.json` containing a
//! JSON dump of the SQLite store tables. list/create/export/cleanup/delete
//! are implemented against that directory. restore/import are transactional
//! via `replace_snapshot`; reload reports honest counts (SQLite-per-request).

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::AppState;

const DEFAULT_MAX_FILES: usize = 20;
const DEFAULT_RETENTION_DAYS: u64 = 0;

/// Snapshot format version stamped by `dump_store_snapshot`.
/// Backups written before versioning have no field and are read as
/// v1; a snapshot stamped with a newer version is refused rather
/// than half-applied by an older binary.
const SNAPSHOT_SCHEMA_VERSION: u64 = 1;

/// Integrity gate for restore/import. `replace_snapshot` deletes
/// every table and re-inserts whatever buckets are present, so a
/// corrupt-but-valid-JSON payload (`{}`, `[]`, a truncated dump
/// missing its arrays, duplicate/empty row ids that
/// `INSERT OR REPLACE` would silently collapse) would wipe the
/// store and report success. A real dump always carries a settings
/// object plus all five row arrays; require exactly that shape
/// before anything is touched.
pub(crate) fn validate_snapshot_shape(snapshot: &Value) -> Result<(), String> {
    let obj = snapshot
        .as_object()
        .ok_or_else(|| "invalid backup: snapshot is not a JSON object".to_string())?;
    if let Some(version) = obj.get("schemaVersion") {
        match version.as_u64() {
            Some(v) if v <= SNAPSHOT_SCHEMA_VERSION => {}
            _ => {
                return Err(format!(
                    "invalid backup: unsupported schemaVersion {version}"
                ));
            }
        }
    }
    if !obj.get("settings").is_some_and(Value::is_object) {
        return Err("invalid backup: missing settings object".into());
    }
    for bucket in [
        "apiKeys",
        "combos",
        "providerConnections",
        "providerNodes",
        "proxyPools",
    ] {
        let rows = obj
            .get(bucket)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("invalid backup: missing {bucket} array"))?;
        let mut ids = std::collections::HashSet::new();
        for row in rows {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("invalid backup: {bucket} row without an id"))?;
            if !ids.insert(id) {
                return Err(format!("invalid backup: duplicate {bucket} id {id:?}"));
            }
        }
    }
    // Secondary UNIQUE columns: `INSERT OR REPLACE` silently
    // collapses rows that collide on apiKeys.key / combos.name
    // (and rows missing them collapse onto the empty string), so
    // duplicates there are the same silent-loss shape as duplicate
    // ids. A real dump always carries both fields.
    for (bucket, field) in [("apiKeys", "key"), ("combos", "name")] {
        let rows = obj[bucket].as_array().expect("checked above");
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            let value = row
                .get(field)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("invalid backup: {bucket} row without a {field}"))?;
            if !seen.insert(value) {
                return Err(format!(
                    "invalid backup: duplicate {bucket} {field} {value:?}"
                ));
            }
        }
    }
    if let Some(kv) = obj.get("kv") {
        let scopes = kv
            .as_object()
            .ok_or_else(|| "invalid backup: kv is not an object".to_string())?;
        // replace_snapshot silently drops non-object scopes; a
        // corrupt scope would wipe that kv data and report success.
        for (scope, entries) in scopes {
            if !entries.is_object() {
                return Err(format!(
                    "invalid backup: kv scope {scope:?} is not an object"
                ));
            }
        }
    }
    Ok(())
}

/// Largest backup snapshot accepted on restore/import, aligned with
/// the guard's client-body cap. A real dump is settings + tokens
/// (KBs to a few MB); the cap bounds the read of a planted or
/// corrupt multi-GB file in the backup directory.
const MAX_BACKUP_BYTES: u64 = 128 * 1024 * 1024;

/// Parse a backup snapshot from raw bytes: size + JSON-depth caps
/// run *before* serde_json, whose workspace-wide `unbounded_depth`
/// would otherwise recurse (parser, then `Value` drop) on a
/// `[[[[…]]]]` payload and abort the process. The guard's depth
/// check does not cover multipart import or on-disk restore files.
fn parse_snapshot_bytes(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() as u64 > MAX_BACKUP_BYTES {
        return Err("invalid backup: snapshot too large".into());
    }
    openproxy_core::json_depth::check_json_depth(bytes)
        .map_err(|_| "invalid backup: JSON nesting too deep".to_string())?;
    serde_json::from_slice(bytes).map_err(|e| format!("invalid backup json: {e}"))
}

/// Adapt the settings exportDb payload (JS `db/index.js:77-96` shape:
/// top-level settings/apiKeys/combos/providerConnections/providerNodes/
/// proxyPools/modelAliases/customModels/mitmAlias/pricing) into the
/// backup snapshot shape consumed by `SqliteStore::replace_snapshot`
/// (arrays + `kv.{scope}`). modelAliases/mitmAlias/pricing customs go to
/// kv scopes; customModels ride as a kv scope too.
pub fn settings_import_to_snapshot(payload: &Value) -> Value {
    let mut snap = serde_json::Map::new();
    for k in [
        "settings",
        "apiKeys",
        "combos",
        "providerConnections",
        "providerNodes",
        "proxyPools",
    ] {
        if let Some(v) = payload.get(k) {
            snap.insert(k.to_string(), v.clone());
        }
    }
    let mut kv = serde_json::Map::new();
    for (payload_key, scope) in [
        ("modelAliases", "modelAliases"),
        ("mitmAlias", "mitmAlias"),
        ("pricing", "pricing"),
    ] {
        if let Some(v) = payload.get(payload_key) {
            if let Some(o) = v.as_object() {
                kv.insert(scope.to_string(), Value::Object(o.clone()));
            }
        }
    }
    if let Some(cm) = payload.get("customModels") {
        kv.insert("customModels".to_string(), json!({"_customModels": cm}));
    }
    if let Some(existing) = payload.get("kv") {
        if let Some(o) = existing.as_object() {
            for (k, v) in o {
                kv.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    snap.insert("kv".to_string(), Value::Object(kv));
    Value::Object(snap)
}

fn parse_bool_env(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn env_max_files() -> usize {
    std::env::var("DB_BACKUP_MAX_FILES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_FILES)
}

fn env_retention_days() -> u64 {
    std::env::var("DB_BACKUP_RETENTION_DAYS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

fn env_auto_disabled() -> bool {
    parse_bool_env(std::env::var("DISABLE_AUTO_BACKUP").ok().as_deref())
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBody {
    #[serde(default)]
    backup_id: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CleanupBody {
    keep_latest: Option<usize>,
    retention_days: Option<u64>,
}

fn normalize_cleanup(body: CleanupBody) -> (usize, u64) {
    let max_files = body.keep_latest.unwrap_or_else(env_max_files).max(1);
    let retention_days = body.retention_days.unwrap_or_else(env_retention_days);
    (max_files, retention_days)
}

fn backup_dir(state: &AppState) -> std::path::PathBuf {
    state.data_dir_or_default().join("db_backups")
}
fn is_backup_filename(name: &str) -> bool {
    name.starts_with("db_") && name.ends_with(".json")
}
fn validate_backup_id(id: &str) -> Result<(), String> {
    // Colon: NTFS alternate-data-stream spelling (`db_x:evil.json`
    // addresses a stream of `db_x`, not a backup file) — never in a
    // generated backup name. Controls/NUL likewise.
    if !is_backup_filename(id)
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.contains(':')
        || id.chars().any(char::is_control)
    {
        return Err("Invalid backup id".into());
    }
    Ok(())
}
fn parse_reason_from_filename(name: &str) -> String {
    let stem = name.trim_end_matches(".json");
    if let Some(rest) = stem.strip_prefix("db_") {
        if let Some(idx) = rest.rfind('_') {
            let candidate = &rest[idx + 1..];
            if ["auto", "manual", "pre-restore", "pre-import"].contains(&candidate) {
                return candidate.to_string();
            }
        }
    }
    "unknown".into()
}
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}
fn iso_now_utc() -> String {
    let ms = now_millis() as i64;
    let days = ms.div_euclid(86_400_000);
    let t = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = t / 3_600_000;
    let mm = (t % 3_600_000) / 60_000;
    let ss = (t % 60_000) / 1000;
    let mmm = t % 1000;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{mmm:03}Z")
}
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}
fn parse_iso_to_ms(s: &str) -> Option<i64> {
    if s.len() < 20 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    let mmm: i64 = s.get(20..23).and_then(|x| x.parse().ok()).unwrap_or(0);
    Some(days_from_civil(y, mo, d) * 86_400_000 + hh * 3_600_000 + mi * 60_000 + ss * 1000 + mmm)
}
fn dump_store_snapshot(
    store: &openproxy_db::sqlite_store::SqliteStore,
) -> Result<serde_json::Value, String> {
    // One consistent point-in-time read (see
    // `SqliteStore::dump_snapshot`): captures the latest committed
    // state including uncheckpointed WAL frames, never a torn mix
    // of tables, and errors instead of degrading to empty arrays
    // a later restore would apply as a wipe. The kv scope list
    // must cover every config scope `replace_snapshot` would
    // otherwise delete without restoring (modelAliases /
    // mitmAlias / customModels / disabledModels are live config,
    // written by the models/mitm routes); usageDetails rides
    // along as before, raw kv rows only.
    let mut snapshot = store.dump_snapshot(&[
        "usageDetails",
        "webLogin",
        "providerOverrides",
        "pricing",
        "catalogSync",
        "modelAliases",
        "mitmAlias",
        "customModels",
        "disabledModels",
    ])?;
    if let Some(obj) = snapshot.as_object_mut() {
        obj.insert("schemaVersion".to_string(), json!(SNAPSHOT_SCHEMA_VERSION));
        obj.insert("exportedAt".to_string(), json!(iso_now_utc()));
    }
    Ok(snapshot)
}
fn count_objects(v: &serde_json::Value) -> (usize, usize, usize) {
    let c = |k: &str| {
        v.get(k)
            .and_then(serde_json::Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0)
    };
    (c("providerConnections"), c("combos"), c("apiKeys"))
}
fn describe_backup(path: &std::path::Path, filename: &str) -> Option<serde_json::Value> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let days = mtime.div_euclid(86_400_000);
    let t = mtime.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = t / 3_600_000;
    let mm = (t % 3_600_000) / 60_000;
    let ss = (t % 60_000) / 1000;
    let mmm = t % 1000;
    let created_at = format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{mmm:03}Z");
    let reason = parse_reason_from_filename(filename);
    // Counts only: never read an oversized or deeply-nested file
    // just to list it (see parse_snapshot_bytes).
    let (provider_count, combo_count, api_key_count) = if meta.len() > MAX_BACKUP_BYTES {
        (0, 0, 0)
    } else {
        std::fs::read(path)
            .ok()
            .and_then(|b| parse_snapshot_bytes(&b).ok())
            .map(|v| count_objects(&v))
            .unwrap_or((0, 0, 0))
    };
    Some(
        json!({"id":filename,"filename":filename,"createdAt":created_at,"size":meta.len(),"reason":reason,"providerCount":provider_count,"comboCount":combo_count,"apiKeyCount":api_key_count}),
    )
}
fn list_backups(dir: &std::path::Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_backup_filename(name_str) {
            continue;
        }
        if let Some(info) = describe_backup(&e.path(), name_str) {
            out.push(info);
        }
    }
    out.sort_by(|a, b| {
        b.get("createdAt")
            .and_then(serde_json::Value::as_str)
            .cmp(&a.get("createdAt").and_then(serde_json::Value::as_str))
    });
    out
}

/// Unique backup filename. The timestamp alone has millisecond
/// resolution: parallel creates (or a create racing a pre-restore
/// snapshot) in the same millisecond would collide on one path and
/// silently overwrite each other. The pid+counter infix keeps the
/// `db_…_<reason>.json` shape `parse_reason_from_filename` reads.
fn backup_filename(reason: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ts = iso_now_utc().replace([':', '.'], "-");
    format!("db_{ts}_{}-{seq}_{reason}.json", std::process::id())
}

/// Write a snapshot file owner-only: dumps contain the password
/// hash, provider tokens and plaintext API keys, so the default
/// umask mode (world-readable) is not acceptable at rest. The
/// backup directory is tightened to 0700 on creation, best-effort
/// (a pre-existing directory keeps operator-chosen permissions).
fn write_snapshot_file(dir: &std::path::Path, filename: &str, bytes: &[u8]) -> Result<(), String> {
    // Only the unix permission tightening below reads this;
    // ungated it is an unused variable on Windows.
    #[cfg(unix)]
    let existed = dir.exists();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(filename);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|e| e.to_string())?;
    use std::io::Write as _;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    // A backup that only reached the page cache is not a backup:
    // fsync the file before reporting success, so an OS crash /
    // power loss right after "created" cannot leave a missing or
    // truncated snapshot as the newest restore point. The
    // directory entry gets the same treatment on Unix,
    // best-effort (some filesystems reject directory fsync).
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    #[cfg(unix)]
    if let Ok(dir_file) = std::fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

/// GET /api/db-backups — list real snapshot files from `<data_dir>/db_backups/`.
pub async fn list_handler(State(state): State<AppState>, _headers: HeaderMap) -> Response {
    let backups = list_backups(&backup_dir(&state));
    Json(json!({"backups": backups, "maxFiles": env_max_files(), "retentionDays": env_retention_days(), "autoDisabled": env_auto_disabled()})).into_response()
}

/// PUT /api/db-backups — write a manual snapshot JSON to db_backups/.
pub async fn create_handler(State(state): State<AppState>, _headers: HeaderMap) -> Response {
    let dir = backup_dir(&state);
    let snapshot = match dump_store_snapshot(&state.store) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
    };
    let bytes = match serde_json::to_vec_pretty(&snapshot) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if bytes.len() < 3 {
        return Json(json!({"created": false, "message": "Backup skipped (snapshot too small)"}))
            .into_response();
    }
    let filename = backup_filename("manual");
    let path = dir.join(&filename);
    if let Err(e) = write_snapshot_file(&dir, &filename, &bytes) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
    }
    let info =
        describe_backup(&path, &filename).unwrap_or(json!({"id": filename, "filename": filename}));
    Json(json!({"created": true, "backup": info})).into_response()
}

fn write_backup_file(state: &AppState, reason: &str, snapshot: &Value) -> Result<String, String> {
    let dir = backup_dir(state);
    let bytes = serde_json::to_vec_pretty(snapshot).map_err(|e| e.to_string())?;
    let filename = backup_filename(reason);
    write_snapshot_file(&dir, &filename, &bytes)?;
    Ok(filename)
}

fn count_snapshot(v: &Value) -> (usize, usize, usize) {
    count_objects(v)
}

/// POST /api/db-backups/restore — create pre-restore backup, then
/// replace store contents from named backup snapshot (transactional).
pub async fn restore_handler(
    State(state): State<AppState>,
    _headers: HeaderMap,
    body: Result<Json<RestoreBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(payload) = match body {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Missing or invalid backupId" })),
            )
                .into_response();
        }
    };
    let id = payload.backup_id.trim();
    if id.is_empty() || validate_backup_id(id).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing or invalid backupId" })),
        )
            .into_response();
    }
    let path = backup_dir(&state).join(id);
    let bytes = {
        use std::io::Read as _;
        let read = std::fs::File::open(&path).and_then(|f| {
            let mut buf = Vec::new();
            f.take(MAX_BACKUP_BYTES + 1).read_to_end(&mut buf)?;
            Ok(buf)
        });
        match read {
            Ok(b) => b,
            Err(_) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "backup not found" })),
                )
                    .into_response();
            }
        }
    };
    let snapshot: Value = match parse_snapshot_bytes(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response();
        }
    };
    if let Err(e) = validate_snapshot_shape(&snapshot) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response();
    }
    // pre-restore safety snapshot (best-effort)
    if let Ok(cur) = dump_store_snapshot(&state.store) {
        let _ = write_backup_file(&state, "pre-restore", &cur);
    }
    if let Err(e) = state.store.replace_snapshot(&snapshot) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
    }
    let (provider_count, combo_count, api_key_count) = count_snapshot(&snapshot);
    Json(json!({"restored": true, "backupId": id, "providerCount": provider_count, "comboCount": combo_count, "apiKeyCount": api_key_count})).into_response()
}

/// DELETE /api/db-backups — prune by keep-latest + retention (keep newest).
pub async fn cleanup_handler(
    State(state): State<AppState>,
    _headers: HeaderMap,
    body: Result<Json<CleanupBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let (max_files, retention_days) = normalize_cleanup(body);
    let dir = backup_dir(&state);
    let entries = list_backups(&dir);
    let total = entries.len();
    let cutoff_ms: Option<i64> = if retention_days > 0 {
        Some(now_millis() as i64 - (retention_days as i64 * 86_400_000))
    } else {
        None
    };
    let mut deleted = 0usize;
    for (idx, info) in entries.iter().enumerate() {
        let exceeds = idx >= max_files;
        let expired = cutoff_ms
            .map(|cut| {
                let created = info.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");
                parse_iso_to_ms(created).map(|ms| ms < cut).unwrap_or(false)
            })
            .unwrap_or(false);
        if !exceeds && !expired {
            continue;
        }
        if idx == 0 {
            continue; // keep newest
        }
        if let Some(id) = info.get("id").and_then(|v| v.as_str()) {
            if validate_backup_id(id).is_ok() && std::fs::remove_file(dir.join(id)).is_ok() {
                deleted += 1;
            }
        }
    }
    Json(json!({
        "deletedFiles": deleted,
        "keptFiles": total.saturating_sub(deleted),
        "maxFiles": max_files,
        "retentionDays": retention_days,
    }))
    .into_response()
}

/// DELETE /api/db-backups/{id} — delete a single snapshot file.
pub async fn delete_one_handler(
    State(state): State<AppState>,
    _headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if id.trim().is_empty() || validate_backup_id(&id).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid backup id" })),
        )
            .into_response();
    }
    let path = backup_dir(&state).join(&id);
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

/// Re-auth gate for export/import when login is required. Mirrors the
/// web client's expectation: when `requireLogin !== false` and a password
/// is set, the request must carry `x-op-password` matching the stored
/// bcrypt hash. Returns Some(resp) when access is denied (caller returns as-is).
fn db_backup_reauth(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
    if !require_login {
        return None;
    }
    let password_hash = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("");
    if password_hash.is_empty() {
        return None;
    }
    let provided = headers
        .get("x-op-password")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if openproxy_auth::password::verify_password(provided, password_hash) {
        return None;
    }
    Some((StatusCode::UNAUTHORIZED, Json(json!({"error": "Invalid or missing x-op-password (re-auth required for db export/import)"}))).into_response())
}

/// GET /api/db-backups/export — JSON attachment dump of the store.
pub async fn export_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(denial) = db_backup_reauth(&state, &headers) {
        return denial;
    }
    let snapshot = match dump_store_snapshot(&state.store) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
    };
    let bytes = match serde_json::to_vec_pretty(&snapshot) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let ts = iso_now_utc().replace([':', '.'], "-");
    let filename = format!("openproxy-db-export-{ts}.json");
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    if let Ok(v) =
        axum::http::HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
    {
        resp.headers_mut()
            .insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    resp
}

/// POST /api/db-backups/import — multipart: extract `file` part (or raw
/// JSON fallback if no boundary), pre-import backup, replace store.
pub async fn import_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(denial) = db_backup_reauth(&state, &headers) {
        return denial;
    }
    let snapshot: Value = match extract_import_json(&headers, &body) {
        Some(v) => v,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"no file part or invalid json"})),
            )
                .into_response();
        }
    };
    if let Err(e) = validate_snapshot_shape(&snapshot) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response();
    }
    // pre-import safety snapshot (best-effort), only once the
    // payload is known-good so garbage uploads don't litter (or
    // prune-rotate) the backup directory.
    if let Ok(cur) = dump_store_snapshot(&state.store) {
        let _ = write_backup_file(&state, "pre-import", &cur);
    }
    if let Err(e) = state.store.replace_snapshot(&snapshot) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
    }
    let (provider_count, combo_count, api_key_count) = count_snapshot(&snapshot);
    Json(json!({"imported": true, "providerCount": provider_count, "comboCount": combo_count, "apiKeyCount": api_key_count})).into_response()
}

fn extract_import_json(headers: &HeaderMap, body: &[u8]) -> Option<Value> {
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // raw JSON fallback
    if ct.contains("application/json") {
        if let Ok(v) = parse_snapshot_bytes(body) {
            return Some(v);
        }
    }
    // multipart: find boundary
    let bnd = ct.split("boundary=").nth(1)?.trim().trim_matches('"');
    if bnd.is_empty() {
        return None;
    }
    let delim = format!("--{bnd}");
    let text = String::from_utf8_lossy(body);
    // split parts; take part whose headers contain name="file" (or first json-looking part)
    for part in text.split(&delim) {
        if part.contains("name=\"file\"") || part.contains("filename=") {
            if let Some(pos) = part.find("\r\n\r\n") {
                let payload = &part[pos + 4..];
                let trimmed = payload.trim_end_matches("\r\n");
                if let Ok(v) = parse_snapshot_bytes(trimmed.as_bytes()) {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// POST /api/db/reload — this server reads SQLite per-request (no snapshot
/// to reload); return honest current counts.
pub async fn reload_handler(State(state): State<AppState>, _headers: HeaderMap) -> Response {
    let snapshot = dump_store_snapshot(&state.store).unwrap_or(json!({}));
    Json(json!({
        "reloaded": true,
        "note": "server reads SQLite per request; no in-memory snapshot to reload",
        "providers": snapshot.get("providerConnections").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
        "nodes": snapshot.get("providerNodes").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
        "combos": snapshot.get("combos").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
        "proxyPools": snapshot.get("proxyPools").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
        "apiKeys": snapshot.get("apiKeys").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_backup_reauth_helper_gates_when_password_set() {
        // Build a tiny temp store with requireLogin=true and a bcrypt hash.
        let td = std::env::temp_dir().join(format!("op-dbre-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let _ = std::fs::create_dir_all(&td);
        let store = openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap();
        let hash = openproxy_auth::password::hash_password("secret123").unwrap();
        store
            .update_settings(&serde_json::json!({"requireLogin": true, "password": hash}))
            .unwrap();
        let state = crate::AppState {
            store: std::sync::Arc::new(store),
            data_dir: Some(td.clone()),
        };
        let mut h = axum::http::HeaderMap::new();
        // no header -> denied
        assert!(db_backup_reauth(&state, &h).is_some());
        // wrong password -> denied
        h.insert("x-op-password", "wrong".parse().unwrap());
        assert!(db_backup_reauth(&state, &h).is_some());
        // correct password -> allowed
        h.insert("x-op-password", "secret123".parse().unwrap());
        assert!(db_backup_reauth(&state, &h).is_none());
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn db_backup_reauth_skipped_when_login_not_required() {
        let td = std::env::temp_dir().join(format!("op-dbre-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let _ = std::fs::create_dir_all(&td);
        let store = openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap();
        store
            .update_settings(&serde_json::json!({"requireLogin": false, "password": "unused"}))
            .unwrap();
        let state = crate::AppState {
            store: std::sync::Arc::new(store),
            data_dir: Some(td.clone()),
        };
        let h = axum::http::HeaderMap::new();
        assert!(db_backup_reauth(&state, &h).is_none());
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn parse_bool_env_accepts_truthy_values() {
        assert!(parse_bool_env(Some("1")));
        assert!(parse_bool_env(Some("true")));
        assert!(parse_bool_env(Some("YES")));
        assert!(parse_bool_env(Some("on")));
        assert!(!parse_bool_env(Some("0")));
        assert!(!parse_bool_env(Some("false")));
        assert!(!parse_bool_env(None));
    }

    #[test]
    fn normalize_cleanup_uses_defaults_and_clamps_max_files() {
        let (max_files, retention_days) = normalize_cleanup(CleanupBody {
            keep_latest: Some(0),
            retention_days: Some(7),
        });
        assert_eq!(max_files, 1);
        assert_eq!(retention_days, 7);
    }

    #[test]
    fn normalize_cleanup_keeps_explicit_values() {
        let (max_files, retention_days) = normalize_cleanup(CleanupBody {
            keep_latest: Some(5),
            retention_days: Some(30),
        });
        assert_eq!(max_files, 5);
        assert_eq!(retention_days, 30);
    }

    #[test]
    fn restore_body_defaults_empty_backup_id() {
        let body: RestoreBody = serde_json::from_value(json!({})).unwrap();
        assert_eq!(body.backup_id, "");
    }

    #[test]
    fn validate_backup_id_rejects_traversal() {
        assert!(validate_backup_id("../x.json").is_err());
        assert!(validate_backup_id("foo.json").is_err());
        assert!(validate_backup_id("db_ok_manual.json").is_ok());
        // NTFS ADS / control spellings are not backup filenames.
        assert!(validate_backup_id("db_x:evil.json").is_err());
        assert!(validate_backup_id("db_x\u{0}.json").is_err());
    }

    fn temp_state(tag: &str) -> (crate::AppState, std::path::PathBuf) {
        let td = std::env::temp_dir().join(format!(
            "op-dbbak-{tag}-{}-{}",
            std::process::id(),
            now_millis()
        ));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let store = openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap();
        // Seed one API key so a wipe is observable.
        store
            .create_api_key(
                &json!("seed"),
                "machine",
                "sk-seed-key",
                "seed-key-id",
                "2026-12-13T00:00:00.000Z",
                0,
                "[]",
            )
            .unwrap();
        (
            crate::AppState {
                store: std::sync::Arc::new(store),
                data_dir: Some(td.clone()),
            },
            td,
        )
    }

    fn valid_snapshot() -> Value {
        json!({
            "schemaVersion": 1,
            "settings": {"requireLogin": false},
            "apiKeys": [{"id": "k1", "key": "sk-imported", "name": "imp"}],
            "combos": [],
            "providerConnections": [],
            "providerNodes": [],
            "proxyPools": [],
            "kv": {}
        })
    }

    #[test]
    fn validate_snapshot_shape_rejects_corrupt_and_partial() {
        assert!(validate_snapshot_shape(&valid_snapshot()).is_ok());
        // Pre-versioning backups (no schemaVersion) still restore.
        let mut legacy = valid_snapshot();
        legacy.as_object_mut().unwrap().remove("schemaVersion");
        assert!(validate_snapshot_shape(&legacy).is_ok());
        for bad in [
            json!({}),
            json!([]),
            json!("nope"),
            json!({"settings": {}}), // truncated: arrays missing
            json!({"settings": "x", "apiKeys": [], "combos": [],
                   "providerConnections": [], "providerNodes": [], "proxyPools": []}),
        ] {
            assert!(validate_snapshot_shape(&bad).is_err(), "{bad}");
        }
        let mut dup = valid_snapshot();
        dup["apiKeys"] = json!([{"id": "k1", "key": "a"}, {"id": "k1", "key": "b"}]);
        assert!(validate_snapshot_shape(&dup).is_err());
        let mut no_id = valid_snapshot();
        no_id["combos"] = json!([{"name": "x"}]);
        assert!(validate_snapshot_shape(&no_id).is_err());
        let mut future = valid_snapshot();
        future["schemaVersion"] = json!(99);
        assert!(validate_snapshot_shape(&future).is_err());
    }

    #[tokio::test]
    async fn import_corrupt_snapshot_is_400_and_store_survives() {
        let (state, td) = temp_state("import");
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        for payload in ["{}", "[]", r#"{"settings":{}}"#] {
            let resp = import_handler(
                State(state.clone()),
                headers.clone(),
                axum::body::Bytes::from(payload),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{payload}");
            // The seeded key must survive every rejected import.
            assert_eq!(state.store.get_api_keys().unwrap().len(), 1);
        }
        // A well-formed snapshot imports and replaces.
        let resp = import_handler(
            State(state.clone()),
            headers,
            axum::body::Bytes::from(valid_snapshot().to_string()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let keys = state.store.get_api_keys().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0]["id"], json!("k1"));
        let _ = std::fs::remove_dir_all(&td);
    }

    #[tokio::test]
    async fn restore_corrupt_backup_file_is_400_and_store_survives() {
        let (state, td) = temp_state("restore");
        let dir = td.join("db_backups");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("db_corrupt_manual.json"), b"{\"settings\":{}}").unwrap();
        std::fs::write(dir.join("db_truncated_manual.json"), b"{\"settings\":{").unwrap();
        for id in ["db_corrupt_manual.json", "db_truncated_manual.json"] {
            let resp = restore_handler(
                State(state.clone()),
                HeaderMap::new(),
                Ok(Json(RestoreBody {
                    backup_id: id.to_string(),
                })),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{id}");
            assert_eq!(state.store.get_api_keys().unwrap().len(), 1);
        }
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn validate_snapshot_shape_rejects_secondary_unique_collisions() {
        // Duplicate apiKeys.key / combos.name (distinct ids) would
        // silently collapse under INSERT OR REPLACE.
        let mut dup_key = valid_snapshot();
        dup_key["apiKeys"] = json!([
            {"id": "k1", "key": "sk-same"},
            {"id": "k2", "key": "sk-same"},
        ]);
        assert!(validate_snapshot_shape(&dup_key).is_err());
        let mut dup_name = valid_snapshot();
        dup_name["combos"] = json!([
            {"id": "c1", "name": "same", "models": []},
            {"id": "c2", "name": "same", "models": []},
        ]);
        assert!(validate_snapshot_shape(&dup_name).is_err());
        // Missing key/name collapses onto "" the same way.
        let mut no_key = valid_snapshot();
        no_key["apiKeys"] = json!([{"id": "k1"}]);
        assert!(validate_snapshot_shape(&no_key).is_err());
        let mut no_name = valid_snapshot();
        no_name["combos"] = json!([{"id": "c1", "models": []}]);
        assert!(validate_snapshot_shape(&no_name).is_err());
        // Non-object kv scope would be silently dropped on replace.
        let mut bad_kv = valid_snapshot();
        bad_kv["kv"] = json!({"modelAliases": "garbage"});
        assert!(validate_snapshot_shape(&bad_kv).is_err());
    }

    #[tokio::test]
    async fn import_and_restore_deep_nesting_is_400_and_store_survives() {
        // serde_json unbounded_depth: a deeply nested snapshot must
        // be rejected by the pre-parse depth scan, not recurse in
        // the parser/drop and abort. Multipart import and on-disk
        // restore bypass the guard's JSON depth check.
        let (state, td) = temp_state("deep");
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let boundary = "fuzzboundary";
        let multipart = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"b.json\"\r\n\r\n{deep}\r\n--{boundary}--\r\n"
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            format!("multipart/form-data; boundary={boundary}")
                .parse()
                .unwrap(),
        );
        let resp = import_handler(
            State(state.clone()),
            headers,
            axum::body::Bytes::from(multipart),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(state.store.get_api_keys().unwrap().len(), 1);

        let dir = td.join("db_backups");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("db_deep_manual.json"), &deep).unwrap();
        let resp = restore_handler(
            State(state.clone()),
            HeaderMap::new(),
            Ok(Json(RestoreBody {
                backup_id: "db_deep_manual.json".to_string(),
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(state.store.get_api_keys().unwrap().len(), 1);
        // Listing a directory containing the deep file must not
        // parse it either (counts read as 0).
        let listed = list_backups(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["apiKeyCount"], json!(0));
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn dump_covers_config_kv_scopes_without_synthetic_usage_rows() {
        // replace_snapshot deletes the whole kv table, so every
        // live config scope must be in the dump or a restore
        // silently drops it; synthetic usageHistory rows must not
        // be materialized (they would duplicate per cycle).
        let (state, td) = temp_state("dump-scopes");
        for scope in [
            "modelAliases",
            "mitmAlias",
            "customModels",
            "disabledModels",
        ] {
            state.store.kv_set(scope, "k", &json!("v")).unwrap();
        }
        state
            .store
            .insert_usage_history_compat(&json!({
                "timestamp": "2026-12-13T00:00:00.000Z",
                "provider": "openai", "model": "gpt-x",
                "promptTokens": 10, "completionTokens": 5, "cost": 0.01,
            }))
            .unwrap();
        let dump = dump_store_snapshot(&state.store).unwrap();
        for scope in [
            "modelAliases",
            "mitmAlias",
            "customModels",
            "disabledModels",
        ] {
            assert_eq!(dump["kv"][scope]["k"], json!("v"), "{scope} missing");
        }
        assert!(
            dump["kv"].get("usageDetails").is_none(),
            "synthetic usageHistory rows leaked into backup: {}",
            dump["kv"]
        );
        // And a restore of that dump keeps the config scopes.
        state.store.replace_snapshot(&dump).unwrap();
        for scope in [
            "modelAliases",
            "mitmAlias",
            "customModels",
            "disabledModels",
        ] {
            assert_eq!(state.store.kv_get(scope, "k").unwrap(), Some(json!("v")));
        }
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn parallel_backup_writes_never_collide_and_are_owner_only() {
        let (state, td) = temp_state("parallel");
        let state = std::sync::Arc::new(state);
        let snapshot = dump_store_snapshot(&state.store).unwrap();
        assert_eq!(snapshot["schemaVersion"], json!(SNAPSHOT_SCHEMA_VERSION));
        // 16 writers racing in the same millisecond window: every
        // snapshot must land in its own file (no silent overwrite).
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let state = state.clone();
                let snapshot = snapshot.clone();
                std::thread::spawn(move || write_backup_file(&state, "manual", &snapshot))
            })
            .collect();
        let mut names = std::collections::HashSet::new();
        for h in handles {
            let name = h.join().unwrap().unwrap();
            assert!(names.insert(name.clone()), "duplicate backup {name}");
            assert_eq!(parse_reason_from_filename(&name), "manual");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(td.join("db_backups").join(&name))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600, "{name} mode {mode:o}");
            }
        }
        assert_eq!(list_backups(&td.join("db_backups")).len(), 16);
        let _ = std::fs::remove_dir_all(&td);
    }
}
