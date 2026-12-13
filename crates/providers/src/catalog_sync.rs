//! Catalog-sync route pure cores (summary + response bodies) plus
//! the GET handler, which reads the on-disk catalog and restores
//! the sync state from it (`sync.js` `restoreEtag`, `getSyncState`).
//! POST is wired live in the server
//! (`crates/server/src/models_extra_routes.rs::catalog_sync_post`:
//! fetch `https://models.dev/api.json`, build via
//! `openproxy_core::models_catalog::build_catalog`, write atomically
//! with the slim raw copy); duplicating that fetch/build/write flow
//! here would be a second implementation of the same module, so
//! `post` points at it instead of re-implementing it.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// `CATALOG_URL` (`sync.js:15`).
pub const CATALOG_SYNC_URL: &str = "https://models.dev/api.json";
/// `SYNC_INTERVAL_MS` (`sync.js:18`): 24h in ms.
pub const CATALOG_SYNC_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

/// Default catalog file (`sync.js` `CATALOG_FILE`):
/// `<DATA_DIR>/model-catalog.json`.
pub fn default_catalog_file() -> PathBuf {
    openproxy_db::sqlite_store::data_dir().join("model-catalog.json")
}

/// Fresh `getSyncState()` (`sync.js:42-47`) before any sync/restore.
pub fn default_sync_state(file: &Path) -> Value {
    json!({
        "running": false,
        "lastSync": Value::Null,
        "lastError": Value::Null,
        "lastResult": Value::Null,
        "etag": Value::Null,
        "fileVersion": Value::Null,
        "file": file.display().to_string(),
        "url": CATALOG_SYNC_URL,
        "intervalMs": CATALOG_SYNC_INTERVAL_MS,
    })
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `(state, catalog summary)` for GET: restore `etag` /
/// `fileVersion` / `lastSync` from the catalog file like
/// `restoreEtag` (`sync.js:165-175`); any read/parse/stat failure
/// leaves the default state and a `null` catalog (the route's
/// catch, `route.js:18-20`).
pub fn sync_state_for(file: &Path) -> (Value, Option<Value>) {
    let default = default_sync_state(file);
    let Ok(text) = std::fs::read_to_string(file) else {
        return (default, None);
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return (default, None);
    };
    let Ok(meta) = std::fs::metadata(file) else {
        return (default, None);
    };
    let mut state = default;
    if let Some(obj) = state.as_object_mut() {
        let etag = parsed
            .get("etag")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or(Value::Null);
        obj.insert("etag".into(), etag);
        // `state.fileVersion = parsed.v || 1` (`sync.js:169`).
        let file_version = parsed
            .get("v")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(1));
        obj.insert("fileVersion".into(), file_version);
        if let Ok(mtime) = meta.modified()
            && let Ok(d) = mtime.duration_since(std::time::UNIX_EPOCH)
        {
            obj.insert("lastSync".into(), json!(d.as_millis() as u64));
        }
    }
    let summary = catalog_summary(&parsed, meta.len());
    (state, Some(summary))
}

/// GET handler over an explicit catalog file
/// (`catalog-sync/route.js:7-22`): `{...getSyncState(), catalog}`
/// where `catalog` is the on-disk summary or `null`.
pub fn get_from(file: &Path) -> Value {
    let (state, summary) = sync_state_for(file);
    get_body(&state, summary.as_ref())
}

/// GET handler (`catalog-sync/route.js:7-22`) over the default
/// catalog file.
pub async fn get() -> Result<Value, String> {
    Ok(get_from(&default_catalog_file()))
}

/// Catalog summary (`route.js:11-17`): `syncedAt` passes through;
/// `models`/`providers` count the keys of the parsed objects
/// (`Object.keys(parsed.models || {}).length`); `bytes` is the file
/// size, passed in.
pub fn catalog_summary(parsed: &Value, bytes: u64) -> Value {
    let count = |k: &str| {
        parsed
            .get(k)
            .and_then(Value::as_object)
            .map(|o| o.len())
            .unwrap_or(0)
    };
    json!({
        "syncedAt": parsed.get("syncedAt").cloned().unwrap_or(Value::Null),
        "models": count("models"),
        "providers": count("providers"),
        "bytes": bytes,
    })
}

/// GET body (`route.js:21`): `{ ...state, catalog }` — the sync state
/// spread with the catalog summary (or null) winning on key collision.
pub fn get_body(state: &Value, catalog: Option<&Value>) -> Value {
    let mut out = state.as_object().cloned().unwrap_or_default();
    out.insert("catalog".into(), catalog.cloned().unwrap_or(Value::Null));
    Value::Object(out)
}

/// POST success body (`route.js:30`).
pub fn post_success_body(result: &Value) -> Value {
    json!({ "success": true, "result": result })
}

/// POST busy body (`route.js:28`): `{ error: getSyncState().lastError ||
/// "sync in progress" }` — the caller supplies the last error ("" when
/// unset, which falls back to "sync in progress").
pub fn post_busy_body(last_error: &str) -> Value {
    let msg = if last_error.is_empty() {
        "sync in progress"
    } else {
        last_error
    };
    json!({ "error": msg })
}

/// POST handler — wired live in the server
/// (`crates/server/src/models_extra_routes.rs::catalog_sync_post`);
/// this crate does not re-implement the fetch/build/write flow
/// (see the module doc). Use that route.
pub async fn post() -> Result<Value, String> {
    Err("catalog sync POST is wired in the server (crates/server/src/models_extra_routes.rs::catalog_sync_post)".to_string())
}
