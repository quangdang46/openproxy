//! System-Chrome resolution and host-error classification — port of
//! `open-sse/executors/browserExecutableCheck.js` (9router), scoped to the
//! system-browser path only: OpenProxy never downloads a bundled Chromium
//! (owner decision §9.6).

use std::path::{Path, PathBuf};

/// `resolveSystemChromeExecutable` (browserExecutableCheck.js:24-39) with the
/// OpenProxy env names: `OPENPROXY_BROWSER_BIN` first (9router's
/// `NINEROUTER_BROWSER_BIN` equivalent), then `CHROME_PATH` (shared with
/// 9router so existing setups keep working), then platform well-known paths.
pub fn resolve_system_chrome_executable() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    for var in ["OPENPROXY_BROWSER_BIN", "CHROME_PATH"] {
        if let Ok(value) = std::env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                candidates.push(PathBuf::from(trimmed));
            }
        }
    }

    #[cfg(target_os = "macos")]
    candidates.push(PathBuf::from(
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ));

    #[cfg(target_os = "linux")]
    for path in [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ] {
        candidates.push(PathBuf::from(path));
    }

    #[cfg(target_os = "windows")]
    {
        // JS reads PROGRAMFILES / PROGRAMFILES(X86) / LOCALAPPDATA. Rust's
        // env lookup on Windows is case-insensitive but the "(X86)" name
        // needs both spellings tried on non-Windows hosts for tests.
        for var in [
            "PROGRAMFILES",
            "ProgramFiles",
            "PROGRAMFILES(X86)",
            "ProgramFiles(x86)",
            "LOCALAPPDATA",
            "LocalAppData",
        ] {
            if let Ok(root) = std::env::var(var) {
                let root = root.trim();
                if !root.is_empty() {
                    candidates.push(
                        Path::new(root)
                            .join("Google")
                            .join("Chrome")
                            .join("Application")
                            .join("chrome.exe"),
                    );
                }
            }
        }
    }

    candidates.into_iter().find(|path| path.is_file())
}

/// `isMissingBrowserExecutable` (browserExecutableCheck.js:9-18): the
/// browser binary is absent or unusable — a host/config problem, never a
/// transient upstream fault, so it must not trip provider circuit breakers.
pub fn is_missing_browser_executable(message: &str) -> bool {
    if message.is_empty() {
        return false;
    }
    let lower = message.to_lowercase();
    lower.contains("executable doesn't exist")
        || lower.contains("executablenotfound")
        || lower.contains("playwright install")
        || (lower.contains("chromium") && lower.contains("download"))
        || lower.contains("no such file or directory")
}

/// `isMissingDisplay` (browserExecutableCheck.js:61-70): a headed browser
/// launched on a host with no X server / display dies at launch. Same
/// classification rule — host problem, not retryable.
pub fn is_missing_display(message: &str) -> bool {
    if message.is_empty() {
        return false;
    }
    let lower = message.to_lowercase();
    lower.contains("xserver")
        || lower.contains("x server")
        || lower.contains("headed browser without")
        || lower.contains("$display")
        || lower.contains("cannot open display")
        || lower.contains("missing x server")
}

/// Classify a launch failure into the stable error strings the session
/// reports. Order matters: a missing binary is checked before display so a
/// "cannot execute: required file not found" spawn error lands correctly.
pub fn classify_launch_error(message: &str) -> &'static str {
    if is_missing_browser_executable(message) {
        "missing-browser"
    } else if is_missing_display(message) {
        "missing-display"
    } else {
        "launch-failed"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_executable_classification() {
        assert!(is_missing_browser_executable(
            "chromium.launch: Executable doesn't exist at /foo"
        ));
        assert!(is_missing_browser_executable("ExecutableNotFound"));
        assert!(is_missing_browser_executable(
            "looks like Playwright Test or it needs `playwright install`"
        ));
        assert!(!is_missing_browser_executable(
            "net::ERR_CONNECTION_REFUSED"
        ));
        assert!(!is_missing_browser_executable(""));
    }

    #[test]
    fn missing_display_classification() {
        assert!(is_missing_display("Missing X server or $DISPLAY"));
        assert!(is_missing_display(
            "The platform failed to initialize: xserver"
        ));
        assert!(is_missing_display("cannot open display: :0"));
        assert!(!is_missing_display("Target closed"));
        assert!(!is_missing_display(""));
    }

    #[test]
    fn classify_prefers_executable_over_display() {
        assert_eq!(
            classify_launch_error("Executable doesn't exist and no X server"),
            "missing-browser"
        );
        assert_eq!(
            classify_launch_error("no x server available"),
            "missing-display"
        );
        assert_eq!(classify_launch_error("boom"), "launch-failed");
    }
}
