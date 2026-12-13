//! Pure cores ported from `src/app/api/headroom/extras/route.js`
//! (`?log=1` mode check, extras body shaping, error-code → HTTP
//! status mapping); install/uninstall process IO stays unwired.
//! The GET status probe runs a local `pip list` subprocess.

use serde_json::{Value, json};
use std::process::{Command, Stdio};

/// `HEADROOM_COMPRESSION_EXTRAS = ["code", "ml"]` (`detect.js:9`).
pub const HEADROOM_COMPRESSION_EXTRAS: &[&str] = &["code", "ml"];

/// Marker packages per extra (`detect.js:13-16`).
const EXTRA_MARKERS: &[(&str, &[&str])] = &[
    ("code", &["tree-sitter", "tree-sitter-language-pack"]),
    ("ml", &["torch", "huggingface-hub"]),
];

/// `?log=1` test (`route.js:10`): exact string `"1"`.
pub fn is_log_mode(log_param: Option<&str>) -> bool {
    log_param == Some("1")
}

/// POST/DELETE body shaping (`route.js:25,37`):
/// `Array.isArray(body?.extras) ? body.extras : []`.
pub fn requested_extras(body: &Value) -> Vec<Value> {
    match body.get("extras") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    }
}

/// POST error mapping (`route.js:30`): NOT_INSTALLED/NO_PYTHON → 400.
pub fn post_error_status(code: Option<&str>) -> u16 {
    match code {
        Some("NOT_INSTALLED") | Some("NO_PYTHON") => 400,
        _ => 500,
    }
}

/// DELETE error mapping (`route.js:42`): NO_PYTHON/INVALID_EXTRAS → 400.
pub fn delete_error_status(code: Option<&str>) -> u16 {
    match code {
        Some("NO_PYTHON") | Some("INVALID_EXTRAS") => 400,
        _ => 500,
    }
}

/// Error envelope `{error, code: code || null}` (`route.js:31,43`).
pub fn error_envelope(message: &str, code: Option<&str>) -> Value {
    json!({"error": message, "code": code})
}

fn extended_path() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    if cfg!(windows) {
        base
    } else {
        format!(
            "/usr/local/bin:/opt/homebrew/bin:/Library/Frameworks/Python.framework/Versions/3.13/bin:/Library/Frameworks/Python.framework/Versions/3.12/bin:/Library/Frameworks/Python.framework/Versions/3.11/bin:/Library/Frameworks/Python.framework/Versions/3.10/bin:{base}"
        )
    }
}

/// `which headroom` (`detect.js:53-63`).
fn find_headroom_binary() -> Option<String> {
    let which = if cfg!(windows) { "where" } else { "which" };
    let out = Command::new(which)
        .arg("headroom")
        .env("PATH", extended_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `findPython310` (`detect.js:98-121`): first python ≥3.10 (prefers one
/// that sees `headroom-ai`; falls back to the first eligible candidate).
/// ponytail: only the headroom-bin sibling + PATH names are probed in
/// `pythonCandidates` order minus the EXTRA_BINS fan-out; add the full
/// candidate list if dashboard installs mis-detect the interpreter.
fn find_python310() -> Option<String> {
    let mut fallback: Option<String> = None;
    let mut candidates: Vec<String> = Vec::new();
    if let Some(bin) = find_headroom_binary() {
        let dir = std::path::Path::new(&bin).parent().map(|p| p.to_path_buf());
        if let Some(dir) = dir {
            for name in ["python3", "python3.13", "python"] {
                candidates.push(dir.join(name).to_string_lossy().into_owned());
            }
        }
    }
    for name in [
        "python3.13",
        "python3.12",
        "python3.11",
        "python3.10",
        "python3",
        "python",
    ] {
        candidates.push(name.to_string());
    }
    for candidate in candidates {
        let out = Command::new(&candidate)
            .arg("--version")
            .env("PATH", extended_path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        let Ok(out) = out else { continue };
        if !out.status.success() {
            continue;
        }
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let eligible = text
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|p| p.parse::<u32>().ok())
            .collect::<Vec<_>>();
        let Some((major, minor)) = eligible
            .split_first()
            .map(|(m, rest)| (*m, rest.first().copied().unwrap_or(0)))
        else {
            continue;
        };
        if !(major > 3 || (major == 3 && minor >= 10)) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(candidate.clone());
        }
        let sees = Command::new(&candidate)
            .args(["-m", "pip", "show", "headroom-ai"])
            .env("PATH", extended_path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if sees.is_ok_and(|s| s.success()) {
            return Some(candidate);
        }
    }
    fallback
}

/// `getInstalledHeadroomExtras` (`detect.js:162-185`): one
/// `pip list --format=json` call shapes `{installed, version, extras}`.
fn installed_extras(python: Option<String>) -> Value {
    let absent =
        || json!({"installed": false, "version": null, "extras": {"code": false, "ml": false}});
    let owned = python.or_else(find_python310);
    let Some(py) = owned.as_deref() else {
        return absent();
    };
    let out = Command::new(py)
        .args([
            "-m",
            "pip",
            "list",
            "--format=json",
            "--disable-pip-version-check",
        ])
        .env("PATH", extended_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out else { return absent() };
    if !out.status.success() {
        return absent();
    }
    let Ok(packages) = serde_json::from_slice::<Value>(&out.stdout) else {
        return absent();
    };
    let Some(items) = packages.as_array() else {
        return absent();
    };
    let mut names: Vec<String> = Vec::new();
    let mut version: Option<String> = None;
    for p in items {
        let Some(name) = p.get("name").and_then(Value::as_str) else {
            continue;
        };
        let lower = name.to_lowercase();
        if lower == "headroom-ai" {
            version = p.get("version").and_then(Value::as_str).map(str::to_string);
        }
        names.push(lower);
    }
    if !names.iter().any(|n| n == "headroom-ai") {
        return absent();
    }
    let mut extras = serde_json::Map::new();
    for &(extra, markers) in EXTRA_MARKERS {
        extras.insert(
            extra.to_string(),
            json!(
                markers
                    .iter()
                    .any(|m| names.iter().any(|n| n.as_str() == *m))
            ),
        );
    }
    json!({"installed": true, "version": version, "extras": extras})
}

/// `getInstallLogTail` (`process.js:254-260`): last 15 non-empty lines of
/// `<DATA_DIR>/headroom/install.log`.
fn install_log_tail() -> String {
    let path = crate::tailscale::data_dir()
        .join("headroom")
        .join("install.log");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(15);
    lines[start..].join("\n")
}

/// Pull `?log=` out of a request Value (`{url}` / `{log}` / query object).
fn log_param_of(request: &Value) -> Option<String> {
    if let Some(v) = request.get("log").and_then(Value::as_str) {
        return Some(v.to_string());
    }
    if let Some(url) = request.get("url").and_then(Value::as_str)
        && let Some(q) = url.split('?').nth(1)
    {
        for pair in q.split('&') {
            if let Some(v) = pair.strip_prefix("log=") {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// GET handler (`route.js:8-22`): `?log=1` returns the log tail;
/// otherwise `{available, ...status}` from the local pip probe.
pub async fn get(request: Value) -> Result<Value, String> {
    if is_log_mode(log_param_of(&request).as_deref()) {
        return Ok(json!({"log": install_log_tail()}));
    }
    let python = find_python310();
    let status = installed_extras(python);
    let mut out = serde_json::Map::new();
    out.insert(
        "available".to_string(),
        json!(
            HEADROOM_COMPRESSION_EXTRAS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        ),
    );
    if let Value::Object(st) = status {
        for (k, v) in st {
            out.insert(k, v);
        }
    }
    Ok(Value::Object(out))
}

/// POST handler — unwired: install spawns the pip installer process
/// (`process.js:installHeadroomExtras`).
#[deprecated(
    note = "server-wired: crates/server/src/misc2_routes.rs headroom_extras_post implements pip install"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements POST /api/headroom/extras".to_string())
}

/// DELETE handler — unwired: uninstall spawns the pip uninstaller process
/// (`process.js:uninstallHeadroomExtras`).
#[deprecated(
    note = "server-wired: crates/server/src/misc2_routes.rs headroom_extras_delete implements pip uninstall"
)]
pub async fn delete(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements DELETE /api/headroom/extras".to_string())
}
