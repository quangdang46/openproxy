//! CLI API-key resolution shared by the per-tool settings routes.
//!
//! Port of `js/9router/src/app/api/cli-tools/resolveApiKey.js`
//! (`resolveCliApiKey`): CLI tool cards send an empty string when no
//! key is explicitly selected, so the route resolves one instead.
//!
//! Resolution order (JS `resolveApiKey.js:11-33`):
//! 1. The key supplied by the caller (non-empty after trimming, and
//!    never the literal placeholder `"sk_9router"`).
//! 2. The first active key in the dashboard's `apiKeys` table
//!    (`SqliteStore::get_api_keys`, `isActive` rows in stored order).
//! 3. Empty string — the route writes no Authorization header value,
//!    which is fine for `requireApiKey=false` deployments. A DB read
//!    failure also falls back to `""` (JS `catch { return "" }`).

use openproxy_db::sqlite_store::SqliteStore;
use std::path::PathBuf;

/// The placeholder that must never be written (`resolveApiKey.js:29`).
pub const PLACEHOLDER_KEY: &str = "sk_9router";

/// `resolveCliApiKey(callerKey)` — `store` is `None` when no database
/// is available, in which case only the caller branch applies and the
/// DB fallback yields `""`.
pub fn resolve_cli_api_key(caller_key: Option<&str>, store: Option<&SqliteStore>) -> String {
    if let Some(k) = caller_key {
        let t = k.trim();
        if !t.is_empty() && t != PLACEHOLDER_KEY {
            return t.to_string();
        }
    }
    let Some(store) = store else {
        return String::new();
    };
    store
        .get_api_keys()
        .ok()
        .and_then(|keys| {
            keys.into_iter().find_map(|k| {
                let active = k
                    .get("isActive")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let key = k
                    .get("key")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .trim();
                if active && !key.is_empty() {
                    Some(key.to_string())
                } else {
                    None
                }
            })
        })
        .unwrap_or_default()
}

/// Canonical database path for the settings routes (mirrors
/// `crates/server/src/main.rs` `resolve_db_path`): `DATA_DIR` env or
/// `~/.openproxy` / `~/.9router` (compat) / `~/.openproxy`, then
/// `openproxy.db`, falling back to the JS layout `db/data.sqlite`
/// when that file already exists.
pub fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DATA_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        let openproxy = home.join(".openproxy");
        if openproxy.exists() {
            return openproxy;
        }
        let nine_router = home.join(".9router");
        if nine_router.exists() {
            return nine_router;
        }
        return openproxy;
    }
    PathBuf::from(".openproxy")
}

/// `resolve_db_path` (server `main.rs`): preferred
/// `<data_dir>/openproxy.db`, else existing `<data_dir>/db/data.sqlite`.
pub fn default_db_path() -> PathBuf {
    let dir = default_data_dir();
    let preferred = dir.join("openproxy.db");
    if preferred.exists() {
        return preferred;
    }
    let js_layout = dir.join("db").join("data.sqlite");
    if js_layout.exists() {
        return js_layout;
    }
    preferred
}

/// Open the default store; `None` when the database cannot be opened
/// (callers fall back to the empty-key branch, as JS does on DB error).
pub fn default_store() -> Option<SqliteStore> {
    SqliteStore::open(&default_db_path()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mem_store_with_keys() -> SqliteStore {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = openproxy_db::sqlite_store::now_iso_ms();
        let id = openproxy_db::sqlite_store::new_uuid_v4();
        store
            .create_api_key(&json!("first"), "m1", "sk-live-first", &id, &now, 0, "[]")
            .unwrap();
        store
    }

    #[test]
    fn caller_key_wins_and_is_trimmed() {
        let store = mem_store_with_keys();
        assert_eq!(
            resolve_cli_api_key(Some("  sk-caller  "), Some(&store)),
            "sk-caller"
        );
    }

    #[test]
    fn placeholder_falls_through_to_first_active_key() {
        let store = mem_store_with_keys();
        assert_eq!(
            resolve_cli_api_key(Some("sk_9router"), Some(&store)),
            "sk-live-first"
        );
        assert_eq!(
            resolve_cli_api_key(Some("   "), Some(&store)),
            "sk-live-first"
        );
        assert_eq!(resolve_cli_api_key(None, Some(&store)), "sk-live-first");
    }

    #[test]
    fn no_store_or_no_keys_yields_empty() {
        assert_eq!(resolve_cli_api_key(None, None), "");
        let empty = SqliteStore::open_in_memory().unwrap();
        assert_eq!(resolve_cli_api_key(None, Some(&empty)), "");
    }

    #[test]
    fn inactive_keys_are_skipped() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = openproxy_db::sqlite_store::now_iso_ms();
        let id = openproxy_db::sqlite_store::new_uuid_v4();
        store
            .create_api_key(&json!("off"), "m1", "sk-off", &id, &now, 0, "[]")
            .unwrap();
        store.update_api_key(&id, Some(0), None, None).unwrap();
        assert_eq!(resolve_cli_api_key(None, Some(&store)), "");
    }
}
