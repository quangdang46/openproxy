#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `normalize(value)`: non-strings pass through; a string that
/// JSON-parses to a string unwraps one level; anything else
/// (parse failure, non-string JSON) stays as-is.
pub fn normalize(value: &Value) -> Value {
    let Some(s) = value.as_str() else {
        return value.clone();
    };
    match serde_json::from_str::<Value>(s) {
        Ok(Value::String(inner)) => Value::String(inner),
        _ => value.clone(),
    }
}

/// CLI variant (`route.js:121`): trims first, then the same unwrap.
pub fn normalize_trimmed(raw: &str) -> String {
    let trimmed = raw.trim();
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::String(inner)) => inner,
        _ => trimmed.to_string(),
    }
}

const ACCESS_TOKEN_KEYS: [&str; 2] = ["cursorAuth/accessToken", "cursorAuth/token"];
const MACHINE_ID_KEYS: [&str; 3] = [
    "storage.serviceMachineId",
    "storage.machineId",
    "telemetry.machineId",
];

/// Candidate `state.vscdb` paths by platform (`route.js:16-52`).
pub fn candidate_paths() -> Vec<std::path::PathBuf> {
    // Windows usually has no HOME; the profile dir is USERPROFILE
    // (the APPDATA/LOCALAPPDATA fallbacks below join onto it).
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    if cfg!(target_os = "macos") {
        vec![
            home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb"),
            home.join(
                "Library/Application Support/Cursor - Insiders/User/globalStorage/state.vscdb",
            ),
        ]
    } else if cfg!(windows) {
        let app_data = std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"));
        let local = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"));
        vec![
            app_data.join("Cursor/User/globalStorage/state.vscdb"),
            app_data.join("Cursor - Insiders/User/globalStorage/state.vscdb"),
            local.join("Cursor/User/globalStorage/state.vscdb"),
            local.join("Programs/Cursor/User/globalStorage/state.vscdb"),
        ]
    } else {
        vec![
            home.join(".config/Cursor/User/globalStorage/state.vscdb"),
            home.join(".config/cursor/User/globalStorage/state.vscdb"),
        ]
    }
}

/// Extract `{accessToken, machineId}` from a Cursor `state.vscdb`
/// (read-only SQLite, the better-sqlite3 strategy).
pub fn extract_tokens(db_path: &std::path::Path) -> Result<(Option<Value>, Option<Value>), String> {
    let conn =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
    let query = |key: &str| -> Option<Value> {
        conn.query_row(
            "SELECT value FROM itemTable WHERE key=?1 LIMIT 1",
            [key],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| normalize(&Value::String(s)))
    };
    let access = ACCESS_TOKEN_KEYS.iter().find_map(|k| query(k));
    let machine = MACHINE_ID_KEYS.iter().find_map(|k| query(k));
    Ok((access, machine))
}

/// GET core over explicit candidate paths (injectable for tests).
pub fn get_with_candidates(candidates: &[std::path::PathBuf]) -> Value {
    let Some(db_path) = candidates.iter().find(|p| p.exists()) else {
        let checked = candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return json!({
            "found": false,
            "error": format!(
                "Cursor database not found. Checked locations:\n{checked}\n\nMake sure Cursor IDE is installed and opened at least once."
            ),
        });
    };
    if cfg!(target_os = "linux") && !linux_cursor_installed() {
        return json!({
            "found": false,
            "error": "Cursor config files found but Cursor IDE does not appear to be installed. Skipping auto-import.",
        });
    }
    match extract_tokens(db_path) {
        Ok((Some(access), Some(machine))) => json!({
            "found": true, "accessToken": access, "machineId": machine,
        }),
        _ => json!({
            "found": false, "windowsManual": true,
            "dbPath": db_path.display().to_string(),
        }),
    }
}

fn linux_cursor_installed() -> bool {
    let on_path = std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join("cursor").exists()));
    if on_path {
        return true;
    }
    std::env::var_os("HOME").is_some_and(|home| {
        std::path::PathBuf::from(home)
            .join(".local/share/applications/cursor.desktop")
            .exists()
    })
}

/// GET handler — real filesystem/SQLite detection.
pub async fn get() -> Result<Value, String> {
    Ok(get_with_candidates(&candidate_paths()))
}
