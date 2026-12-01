//! Headed-Chrome launch + harvest poll loop — Rust port of `runLogin`
//! and `launchLoginBrowser` in `open-sse/services/webLogin.js` (9router),
//! driving Chrome over CDP via `chromiumoxide` instead of Playwright.
//!
//! Equivalent of `chromium.launchPersistentContext(<profile>, {headless:
//! false})`: we spawn the system Chrome ourselves with
//! `--user-data-dir=<profile> --remote-debugging-port=0`, parse the
//! `DevTools listening on ws://…` endpoint from stderr (ephemeral port —
//! the CDP socket is loopback-only and never exposed), attach with
//! `Browser::connect`, and reuse the default browser context, which is
//! exactly what a persistent context gives Playwright.
//!
//! NOTE: this path cannot be exercised by unit tests — it needs a real
//! display + Chrome. Manual E2E on a desktop (or Xvfb) host is required;
//! see docs/design/web-login-service.md §8.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chromiumoxide::browser::Browser;
use chromiumoxide::cdp::browser_protocol::network::Cookie;
use futures_util::StreamExt;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

use crate::web_login::chrome;
use crate::web_login::config::{CredentialFrom, SourceType, WebLoginConfig};
use crate::web_login::harvest::{self, CookieRecord};
use crate::web_login::profiles;
use crate::web_login::session::{
    Session, SessionStatus, WebLoginService, LOGIN_TIMEOUT, NAVIGATION_TIMEOUT, POLL_INTERVAL,
};

/// How long to wait for Chrome to print its DevTools websocket endpoint.
const DEVTOOLS_ENDPOINT_TIMEOUT: Duration = Duration::from_secs(30);
/// Grace period for a clean Chrome shutdown before we kill it.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// stderr tail kept for launch-error classification / diagnostics.
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// `DevTools listening on ws://…` — Chrome prints this on stderr once the
/// DevTools endpoint is up (port 0 → OS-assigned port).
fn parse_devtools_ws_url(line: &str) -> Option<String> {
    let marker = "DevTools listening on ";
    let idx = line.find(marker)?;
    let url = line[idx + marker.len()..].trim();
    if url.starts_with("ws://") || url.starts_with("wss://") {
        Some(url.to_string())
    } else {
        None
    }
}

fn push_stderr_tail(tail: &mut String, line: &str) {
    tail.push_str(line);
    tail.push('\n');
    if tail.len() > STDERR_TAIL_BYTES {
        let cut = tail.len() - STDERR_TAIL_BYTES;
        // Keep on a char boundary.
        let cut = tail.ceil_char_boundary(cut);
        tail.drain(..cut);
    }
}

/// Spawn system Chrome on the profile dir and wait for its CDP endpoint.
/// Returns `(child, ws_url, stderr_tail_on_failure)`.
async fn spawn_chrome(
    executable: &std::path::Path,
    profile_dir: &PathBuf,
) -> Result<(tokio::process::Child, String), String> {
    let mut cmd = Command::new(executable);
    cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--remote-debugging-port=0")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        // Parity with Playwright's `--disable-blink-features=AutomationControlled`.
        .arg("--disable-blink-features=AutomationControlled")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        let msg = format!("Failed to launch Chrome at {}: {e}", executable.display());
        match chrome::classify_launch_error(&msg) {
            "missing-browser" => format!(
                "No Chrome/Chromium executable found — set OPENPROXY_BROWSER_BIN or CHROME_PATH, or install Google Chrome ({msg})"
            ),
            _ => msg,
        }
    })?;

    let stderr = child.stderr.take().expect("stderr piped");
    let mut lines = BufReader::new(stderr).lines();
    let mut tail = String::new();

    let ws_url = loop {
        match timeout(DEVTOOLS_ENDPOINT_TIMEOUT, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                push_stderr_tail(&mut tail, &line);
                if let Some(url) = parse_devtools_ws_url(&line) {
                    break url;
                }
            }
            Ok(Ok(None)) => {
                // EOF — Chrome exited before DevTools came up.
                let kind = chrome::classify_launch_error(&tail);
                let base = match kind {
                    "missing-display" => "Headed Chrome cannot start on this host — no display/X server found. Run OpenProxy under a desktop session, Xvfb, or RDP (or paste the cookie manually instead).",
                    "missing-browser" => "Chrome exited during startup — the executable may be missing or unusable.",
                    _ => "Chrome exited before the DevTools endpoint was ready",
                };
                let detail = tail.trim();
                return Err(if detail.is_empty() {
                    base.to_string()
                } else {
                    format!("{base}: {detail}")
                });
            }
            Ok(Err(e)) => return Err(format!("Failed reading Chrome stderr: {e}")),
            Err(_) => {
                let _ = child.start_kill();
                return Err(format!(
                    "Timed out waiting for Chrome DevTools endpoint ({}s)",
                    DEVTOOLS_ENDPOINT_TIMEOUT.as_secs()
                ));
            }
        }
    };

    // Keep draining stderr so the pipe never fills; the tail is only needed
    // pre-connect, after which Chrome's chatter is irrelevant.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });

    Ok((child, ws_url))
}

/// One poll iteration's harvest input, gathered over CDP.
struct HarvestInput {
    /// name → value for cookies matching `config.cookie_domain`.
    jar: HashMap<String, String>,
    /// Domain-filtered cookies (for the sorted `name=value; …` header).
    domain_cookies: Vec<CookieRecord>,
    /// name → value read from localStorage on http(s) pages.
    local_storage: HashMap<String, String>,
}

fn cookie_to_record(cookie: &Cookie) -> CookieRecord {
    CookieRecord {
        name: cookie.name.clone(),
        value: cookie.value.clone(),
        domain: cookie.domain.clone(),
    }
}

/// `Storage.getCookies` (browser.get_cookies) → domain-filtered jar +
/// records — the `context.cookies()` + `matchesDomain` half of `harvest()`.
async fn collect_cookies(
    browser: &Browser,
    config: &WebLoginConfig,
) -> Result<HarvestInput, String> {
    let cookies = browser
        .get_cookies()
        .await
        .map_err(|e| format!("Failed to read browser cookies: {e}"))?;

    let domain_cookies: Vec<CookieRecord> = cookies
        .iter()
        .map(cookie_to_record)
        .filter(|c| harvest::matches_domain(config.cookie_domain, &c.domain))
        .collect();
    let jar: HashMap<String, String> = domain_cookies
        .iter()
        .map(|c| (c.name.clone(), c.value.clone()))
        .collect();

    Ok(HarvestInput {
        jar,
        domain_cookies,
        local_storage: HashMap::new(),
    })
}

/// localStorage names the config asks for (JS `type:"localStorage"` sources).
fn local_storage_names(config: &WebLoginConfig) -> Vec<String> {
    config
        .token_sources
        .iter()
        .filter(|s| s.source_type == SourceType::LocalStorage)
        .map(|s| s.name.clone())
        .collect()
}

/// JS evaluated on each http(s) page — `page.evaluate((names) => …)` from
/// webLogin.js:69-78. Names are config constants (never user input), so
/// embedding them as JSON in the expression is safe.
fn local_storage_probe_expression(names: &[String]) -> String {
    let names_json = serde_json::to_string(names).unwrap_or_else(|_| "[]".to_string());
    format!(
        "(() => {{ const names = {names_json}; const out = {{}}; \
         try {{ for (const n of names) {{ const v = window.localStorage && window.localStorage.getItem(n); \
         if (v) out[n] = v; }} }} catch (e) {{}} return JSON.stringify(out); }})()"
    )
}

/// Read localStorage on every http(s) page — the `context.pages()` loop in
/// `harvest()`. Per-page failures are skipped (page mid-navigation),
/// matching the JS `catch {}`.
async fn collect_local_storage(
    browser: &Browser,
    config: &WebLoginConfig,
    out: &mut HashMap<String, String>,
) {
    let names = local_storage_names(config);
    if names.is_empty() {
        return;
    }
    let expression = local_storage_probe_expression(&names);
    let pages = match browser.pages().await {
        Ok(pages) => pages,
        Err(_) => return,
    };
    for page in pages {
        // JS: `if (localStorageValues[config.tokenSources[0]?.name]) break;`
        // — stop once the first localStorage source has a value.
        if let Some(first) = config.token_sources.first() {
            if first.source_type == SourceType::LocalStorage && out.contains_key(&first.name) {
                break;
            }
        }
        let url = match page.url().await {
            Ok(Some(url)) => url,
            _ => continue,
        };
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            continue;
        }
        let mut eval_params =
            chromiumoxide::cdp::js_protocol::runtime::EvaluateParams::new(expression.clone());
        eval_params.return_by_value = Some(true);
        let result = page.evaluate(eval_params).await;
        if let Ok(result) = result {
            if let Ok(json) = result.into_value::<String>() {
                if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&json) {
                    out.extend(map);
                }
            }
        }
    }
}

/// `clearStaleSingletonLocks` (webLogin.js:165-169) — Chromium leaves
/// Singleton* lock files when a launch is killed; a stale lock makes the
/// next launch fail with "ProcessSingleton".
fn clear_stale_singleton_locks(dir: &std::path::Path) {
    for name in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// The full `runLogin` body. Returns `Ok(())` on success/cancel/timeout —
/// those set the session status themselves — and `Err(message)` for hard
/// failures, which the caller turns into `status: "error"`.
async fn login_attempt(
    service: &Arc<WebLoginService>,
    session: &Arc<Session>,
    config: &'static WebLoginConfig,
) -> Result<(), String> {
    let executable = chrome::resolve_system_chrome_executable().ok_or_else(|| {
        "No Chrome/Chromium executable found — set OPENPROXY_BROWSER_BIN or CHROME_PATH, or install Google Chrome".to_string()
    })?;

    let profile_dir = profiles::profile_dir(service.data_dir(), &session.profile);
    std::fs::create_dir_all(&profile_dir)
        .map_err(|e| format!("Failed to create browser profile dir: {e}"))?;

    // `launchLoginBrowser` parity: on a ProcessSingleton/SingletonLock
    // failure, clear stale locks and retry exactly once.
    let (child, ws_url) = match spawn_chrome(&executable, &profile_dir).await {
        Ok(launched) => launched,
        Err(first_error) => {
            if !first_error.to_lowercase().contains("singleton")
                && !first_error.to_lowercase().contains("processsingleton")
            {
                return Err(first_error);
            }
            clear_stale_singleton_locks(&profile_dir);
            spawn_chrome(&executable, &profile_dir).await?
        }
    };
    session.set_child(child);

    // Attach to the browser-level websocket endpoint Chrome printed.
    // `Browser::connect` handles a `ws://` URL directly.
    let (browser, mut handler) = Browser::connect(ws_url)
        .await
        .map_err(|e| format!("Failed to connect to Chrome DevTools: {e}"))?;
    let handler_task = tokio::spawn(async move {
        while let Some(event) = handler.next().await {
            if event.is_err() {
                break;
            }
        }
    });

    let mut browser = browser;
    let result = async {
        // `context.pages()[0] || context.newPage()` parity.
        let page = match browser.pages().await {
            Ok(mut pages) if !pages.is_empty() => pages.remove(0),
            _ => browser
                .new_page("")
                .await
                .map_err(|e| format!("Failed to open a browser page: {e}"))?,
        };

        // `page.goto(config.loginUrl, {waitUntil:"domcontentloaded", timeout:60000}).catch(() => {})`
        // — navigation failure is tolerated (the page may still be usable).
        let _ = timeout(NAVIGATION_TIMEOUT, page.goto(config.login_url)).await;

        let deadline = Instant::now() + LOGIN_TIMEOUT;
        loop {
            if session.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                session.set_terminal(SessionStatus::Cancelled, None);
                return Ok(());
            }
            tokio::time::sleep(POLL_INTERVAL).await;
            if Instant::now() >= deadline {
                session.set_terminal(
                    SessionStatus::Timeout,
                    Some("Login window timed out after 5 minutes — try again".to_string()),
                );
                return Ok(());
            }

            let mut input = collect_cookies(&browser, config).await?;
            collect_local_storage(&browser, config, &mut input.local_storage).await;

            let found = harvest::evaluate_harvest(
                config,
                &input.jar,
                &input.domain_cookies,
                &input.local_storage,
            );
            if !found.ready {
                continue;
            }

            let credential = match config.credential_from {
                CredentialFrom::CookieHeader => {
                    if found.cookie_header.is_empty() {
                        continue;
                    }
                    found.cookie_header
                }
                CredentialFrom::LocalStorageValue => {
                    match harvest::local_storage_credential(&input.local_storage, config) {
                        Some(value) => value,
                        None => continue,
                    }
                }
            };
            session.set_success(credential);
            return Ok(());
        }
    }
    .await;

    // `finally { await context.close() }` parity — ask Chrome to shut down
    // cleanly so the profile's cookies/localStorage are flushed to disk.
    let _ = browser.close().await;
    handler_task.abort();
    drop(browser);

    result
}

/// `runLogin(session, config)` (webLogin.js:191-244) — entry point spawned
/// by [`WebLoginService::start`]. Owns the whole lifecycle including the
/// `finally` cleanup: close browser, clear Singleton locks, prune caches.
pub async fn run_login(
    service: &Arc<WebLoginService>,
    session: Arc<Session>,
    config: &'static WebLoginConfig,
) {
    let profile_dir = profiles::profile_dir(service.data_dir(), &session.profile);
    let outcome = login_attempt(service, &session, config).await;

    if let Err(error) = outcome {
        if session.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            session.set_terminal(SessionStatus::Cancelled, None);
        } else {
            session.set_running_error(error);
        }
    }

    // Reap the Chrome child: it was asked to close via Browser.close; give
    // it a moment, then kill. `take_child` also covers the spawn-failure
    // path where the child was never stored.
    if let Some(mut child) = session.take_child() {
        match timeout(SHUTDOWN_TIMEOUT, child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }

    // `finally` parity (webLogin.js:234-242): clear stale locks, then prune
    // rebuildable Chrome caches while the profile is closed.
    clear_stale_singleton_locks(&profile_dir);
    let dir = profile_dir.clone();
    let pruned = tokio::task::spawn_blocking(move || profiles::prune_profile_caches(&dir))
        .await
        .unwrap_or_default();
    if pruned.freed_bytes > 0 {
        tracing::info!(
            profile = %session.profile,
            freed = %profiles::format_bytes(pruned.freed_bytes),
            "[web_login] pruned browser profile caches"
        );
    }
}
