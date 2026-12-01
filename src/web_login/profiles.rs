//! Browser-profile directory management — port of the profile helpers in
//! `open-sse/services/webLogin.js` (`profileDir`, `sanitizeProfileName`,
//! `listWebLoginProfiles`) and `open-sse/services/browserProfileCache.js`
//! (`pruneProfileCaches`, `formatBytes`).
//!
//! Profiles live at `<DATA_DIR>/browser-profiles/<name>` and are shared
//! across providers: one Google login makes every "Continue with Google"
//! provider a single click. The directory contains live session state
//! (cookies, Local Storage) — it is secret material, same as the DB.

use std::path::{Path, PathBuf};

/// `sanitizeProfileName` (webLogin.js:135-138): trim, replace every
/// non `[a-zA-Z0-9_-]` char with `-`, cap at 40 chars, fall back to
/// `"default"`. This is also the path-traversal guard — the result can never
/// contain a separator.
pub fn sanitize_profile_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned: String = cleaned.chars().take(40).collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

/// Root directory holding every web-login browser profile.
pub fn profiles_root(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-profiles")
}

/// `profileDir(profileName)` (webLogin.js:26-28).
pub fn profile_dir(data_dir: &Path, profile_name: &str) -> PathBuf {
    profiles_root(data_dir).join(sanitize_profile_name(profile_name))
}

/// `listWebLoginProfiles` (webLogin.js:115-125): directory names under
/// `browser-profiles/`, excluding the legacy `web-login` subdir, sorted.
/// Missing root yields an empty list.
pub fn list_profiles(data_dir: &Path) -> Vec<String> {
    let root = profiles_root(data_dir);
    let mut names: Vec<String> = match std::fs::read_dir(&root) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name != "web-login")
            .collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// browserProfileCache.js port
// ---------------------------------------------------------------------------

/// `CACHE_DIRS` (browserProfileCache.js:18-29): directories Chrome can
/// rebuild on its own. Everything holding session state (Cookies, Local
/// Storage, IndexedDB, Login Data, Preferences) is deliberately absent.
const CACHE_DIRS: &[&str] = &[
    "Default/Cache",
    "Default/Code Cache",
    "Default/GPUCache",
    "Default/DawnWebGPUCache",
    "Default/DawnGraphiteCache",
    "Default/GrShaderCache",
    "Default/ShaderCache",
    "Default/Service Worker/CacheStorage",
    "Default/Service Worker/ScriptCache",
    "GraphiteDawnCache",
];

fn directory_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => total += directory_size(&path),
            Ok(_) => total += entry.metadata().map(|m| m.len()).unwrap_or(0),
            Err(_) => {}
        }
    }
    total
}

/// Result of [`prune_profile_caches`] — mirrors `{freedBytes, removed}`.
#[derive(Debug, Default)]
pub struct PruneResult {
    pub freed_bytes: u64,
    pub removed: Vec<String>,
}

/// `pruneProfileCaches(profileDir)` (browserProfileCache.js:57-73): delete
/// the rebuildable caches inside one profile directory. Safe only while the
/// browser is closed; callers prune from their `finally`.
pub fn prune_profile_caches(profile_dir: &Path) -> PruneResult {
    let mut result = PruneResult::default();
    for relative in CACHE_DIRS {
        let target = profile_dir.join(relative);
        if !target.exists() {
            continue;
        }
        let before = directory_size(&target);
        // `rm -rf` equivalent; a locked file just stays for next time.
        if std::fs::remove_dir_all(&target).is_ok() {
            result.removed.push((*relative).to_string());
            result.freed_bytes += before;
        }
    }
    result
}

/// `formatBytes` (browserProfileCache.js:76-86) for logs.
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 10.0 || unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_matches_js_rules() {
        assert_eq!(sanitize_profile_name(""), "default");
        assert_eq!(sanitize_profile_name("   "), "default");
        assert_eq!(sanitize_profile_name("my profile!"), "my-profile-");
        assert_eq!(sanitize_profile_name("a/b\\c"), "a-b-c");
        assert_eq!(sanitize_profile_name("under_score-1"), "under_score-1");
        assert_eq!(sanitize_profile_name(&"x".repeat(50)).len(), 40);
        assert_eq!(sanitize_profile_name("  spaced  "), "spaced");
    }

    #[test]
    fn profile_dir_uses_data_dir() {
        let dir = profile_dir(Path::new("/data"), "Work Profile");
        assert_eq!(dir, PathBuf::from("/data/browser-profiles/Work-Profile"));
    }

    #[test]
    fn list_profiles_sorted_and_filtered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = profiles_root(tmp.path());
        std::fs::create_dir_all(root.join("beta")).unwrap();
        std::fs::create_dir_all(root.join("alpha")).unwrap();
        std::fs::create_dir_all(root.join("web-login")).unwrap();
        std::fs::write(root.join("not-a-dir.txt"), b"x").unwrap();
        assert_eq!(list_profiles(tmp.path()), vec!["alpha", "beta"]);
        // Missing root → empty, not an error.
        assert!(list_profiles(Path::new("/nonexistent-op")).is_empty());
    }

    #[test]
    fn prune_removes_only_cache_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("p1");
        let cache = profile.join("Default/Cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("blob"), vec![0u8; 100]).unwrap();
        // Session state must survive.
        let cookies = profile.join("Default/Cookies");
        std::fs::create_dir_all(cookies.parent().unwrap()).unwrap();
        std::fs::write(&cookies, b"session").unwrap();

        let result = prune_profile_caches(&profile);
        assert_eq!(result.freed_bytes, 100);
        assert!(!cache.exists());
        assert!(cookies.exists());
    }

    #[test]
    fn format_bytes_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    }
}
