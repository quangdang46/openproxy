#![forbid(unsafe_code)]

use serde_json::Value;
use std::path::{Path, PathBuf};

/// `candidateDevinPaths()` (`route.js:14`): platform/env-conditional
/// candidate install locations, in JS order. `home` and `platform`
/// are parameters so the helper stays pure; `local_app_data` is the
/// `LOCALAPPDATA` fallback (`home/AppData/Local`) when unset.
pub fn candidate_devin_paths(
    home: &Path,
    is_windows: bool,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let local_app_data = local_app_data
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join("AppData").join("Local"));
    let j = |parts: &[&str]| parts.iter().fold(PathBuf::new(), |acc, p| acc.join(p));
    if is_windows {
        vec![
            j(&[
                local_app_data.to_str().unwrap_or_default(),
                "devin",
                "cli",
                "bin",
                "devin.exe",
            ]),
            home.join(".local").join("bin").join("devin.exe"),
            home.join("scoop").join("shims").join("devin.exe"),
            j(&[
                local_app_data.to_str().unwrap_or_default(),
                "Programs",
                "devin",
                "devin.exe",
            ]),
        ]
    } else {
        vec![
            home.join(".local")
                .join("share")
                .join("devin")
                .join("bin")
                .join("devin"),
            home.join(".devin").join("bin").join("devin"),
            home.join(".local").join("bin").join("devin"),
            PathBuf::from("/opt/homebrew/bin/devin"),
            PathBuf::from("/usr/local/bin/devin"),
            PathBuf::from("/usr/bin/devin"),
        ]
    }
}

fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HOME")
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    if let Ok(h) = std::env::var("USERPROFILE")
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    PathBuf::new()
}

/// `checkDevinInstalled` — PATH lookup first, then known installers.
fn check_devin_installed() -> Option<String> {
    let cmd = if cfg!(windows) { "where" } else { "which" };
    let found = std::process::Command::new(cmd)
        .arg("devin")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if found {
        return Some("path".to_string());
    }
    let local_app_data = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    for candidate in candidate_devin_paths(&home_dir(), cfg!(windows), local_app_data.as_deref()) {
        if candidate.exists() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// `readDevinVersion` — first line of `devin --version`, or null.
fn read_devin_version() -> Option<String> {
    let out = std::process::Command::new("devin")
        .arg("--version")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// GET (`route.js`): install detection only — no config to write.
pub async fn get() -> Result<Value, String> {
    let Some(source) = check_devin_installed() else {
        return Ok(serde_json::json!({
            "installed": false,
            "message": "Devin CLI is not installed. Install it from https://cli.devin.ai and run `devin auth login`.",
            "installUrl": "https://cli.devin.ai",
        }));
    };
    Ok(serde_json::json!({
        "installed": true,
        "source": source,
        "version": read_devin_version(),
        "message": "Devin CLI detected. Make sure `devin auth login` has been run.",
    }))
}

/// POST handler — the JS route defines no POST (detection only), so this
/// is a real 405, matching a Next.js route with only `GET` exported.
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Ok(serde_json::json!({"error": "Method Not Allowed", "status": 405}))
}

/// DELETE handler — the JS route defines no DELETE (detection only): 405.
pub async fn delete() -> Result<Value, String> {
    Ok(serde_json::json!({"error": "Method Not Allowed", "status": 405}))
}
