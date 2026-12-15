//! Handlers for the missing `/api` families that do not belong to an
//! existing route file: MITM start/stop + config, observability logs,
//! quota auto-ping tick, TTS voice lists, the headroom reverse proxy, and
//! the translator console-log SSE stream.
//!
//! Oracles (9router JS):
//! - `js/9router/src/app/api/media-providers/tts/voices/route.js`
//! - `js/9router/src/app/api/media-providers/tts/{deepgram,elevenlabs,inworld,minimax}/voices/route.js`
//! - `js/9router/src/app/api/headroom/proxy/[...path]/route.js`
//! - `js/9router/src/app/api/translator/console-logs/stream/route.js`
//! - `js/9router/src/lib/ttsVoices.js` (`listTtsVoices`)
//! - `js/9router/src/shared/services/quotaAutoPing.js`
//! - `js/9router/src/mitm/manager.js` (MITM_PORT = 443)
//!
//! Web callers: `web/src/shared/utils/backendApi.ts` (`getMitmConfig`,
//! `startMitm`, `stopMitm`, `getConsoleLogs`, `runQuotaAutoPingTick`),
//! `web/src/components/TokenSaverPageClient.tsx:446` (headroom proxy link).
//!
//! MITM start/stop are real and Node-free: pure-Rust Root
//! CA, in-process rustls TLS proxy (feature `mitm-tls`), pid file,
//! DNS cleanup; privilege/trust/DNS steps that this process cannot
//! perform return precise runtime errors + manual instructions.
//! GET `/api/mitm-config`: `enabled` means any `mitmAlias` KV entry
//! is non-empty (per `initializeApp.ts`), port is 443.
//! NOTE duplication: cli-tools antigravity-mitm routes (other owner)
//! still 501/static-shape; they can adopt this implementation.
//! - `/api/observability/logs` and the translator log stream return the
//!   empty shape: this server has no log-capture pipeline (same contract
//!   as the existing `translator_console_logs_get`).
//! - `/api/quota/auto-ping/tick` runs one real tick: opted-in
//!   Claude/Codex OAuth accounts get the synthetic warm ping when
//!   their 5h window resets / schedule slot is due
//!   Token refresh before ping is not done
//!   here; an expired token
//!   surfaces as a failed ping + failure cooldown.
//! - Language/region display names use a small built-in table (no ICU in
//!   Rust); unknown codes fall back to the code itself, matching the JS
//!   `Intl.DisplayNames` fallback.

use openproxy_core::upstream_body::{
    read_body_capped, read_json_capped, read_text_capped, MAX_UPSTREAM_BODY_BYTES,
    MAX_UPSTREAM_MEDIA_BYTES,
};
use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Json, Response,
    },
};
use futures_util::stream::{self, StreamExt};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn internal_error(msg: &str) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, msg)
}

fn active_connection_key(state: &AppState, provider: &str) -> Option<String> {
    let conns = state
        .store
        .get_provider_connections(Some(provider), Some(true))
        .ok()?;
    conns.into_iter().find_map(|c| {
        c.get("apiKey")
            .and_then(Value::as_str)
            .filter(|k| !k.trim().is_empty())
            .map(str::to_string)
    })
}

async fn http_client(timeout_secs: u64) -> Result<reqwest::Client, Response> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| internal_error(&e.to_string()))
}

// ===========================================================================
// MITM
// ===========================================================================

/// GET /api/mitm-config — `{enabled, port}`. `enabled` means any
/// `mitmAlias` KV entry is non-empty (`initializeApp.ts`); MITM port is
/// 443 (`mitm/manager.js:41`).
pub async fn mitm_config_get(State(state): State<AppState>) -> Response {
    let enabled = state
        .store
        .kv_get_all("mitmAlias")
        .map(|rows| {
            rows.iter().any(|(_, v)| match v {
                Value::String(s) => !s.trim().is_empty(),
                Value::Null => false,
                _ => true,
            })
        })
        .unwrap_or(false);
    Json(json!({ "enabled": enabled, "port": 443 })).into_response()
}

// ===========================================================================
// Observability logs / quota auto-ping tick
// ===========================================================================

/// GET /api/observability/logs — `{logs: []}`. No log-capture pipeline
/// exists in this server (same contract as `translator_console_logs_get`).
pub async fn observability_logs_get() -> Response {
    Json(json!({ "logs": [] })).into_response()
}

// ===========================================================================
// MITM start/stop — round 3: in-process Rust TLS proxy, no Node.
//
// Oracle `src/mitm/manager.js:startServer/stopServer` spawned
// `node src/mitm/server.js`. The Rust server now terminates TLS
// itself (rustls, SNI leaf certs signed by the pure-Rust Root CA in
// `openproxy_core::antigravity_mitm`), routes via
// `openproxy_gateway::mitm::mitm_decision`, forwards intercepts to
// the router and passes everything else through to the real
// upstream (DNS via 8.8.8.8 so hosts entries cannot loop).
// TLS termination needs the `mitm-tls` cargo feature (rustls +
// tokio-rustls, already in Cargo.lock via reqwest); without it
// start returns a precise MITM_TLS_NOT_COMPILED error — see
// C3-routes.txt for the exact Cargo.toml lines the coordinator adds.
// Privilege: binding 443 as non-root returns PRIVILEGE_REQUIRED;
// with a sudo password the server re-execs itself via sudo with the
// hidden `__mitm-proxy` subcommand (main.rs dispatch in snippet).
// ===========================================================================

fn mitm_pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .map(|o| {
                o.status.success()
                    || String::from_utf8_lossy(&o.stderr).contains("Operation not permitted")
            })
            .unwrap_or(false)
    }
}

/// MITM port: oracle-fixed 443, `MITM_PORT` override for
/// unprivileged/test deployments (hosts entries then need a
/// port-forward; documented in instructions).
fn mitm_port() -> u16 {
    std::env::var("MITM_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(443)
}

#[derive(Clone)]
pub struct MitmProxyConfig {
    pub router_base: String,
    pub api_key: String,
    /// tool -> {model -> mapped model} from `mitmAlias` KV.
    pub aliases: std::collections::HashMap<String, serde_json::Map<String, Value>>,
    pub ca_cert_pem: String,
    pub ca_key_pem: String,
}

struct MitmRunning {
    port: u16,
    shutdown: tokio::sync::oneshot::Sender<()>,
    join: tokio::task::JoinHandle<()>,
}

static MITM_PROXY: std::sync::Mutex<Option<MitmRunning>> = std::sync::Mutex::new(None);

fn mitm_in_process_running() -> Option<u16> {
    let guard = MITM_PROXY.lock().ok()?;
    guard.as_ref().map(|r| r.port)
}

fn mitm_status_body(state: &AppState) -> Value {
    let dir = openproxy_core::antigravity_mitm::mitm_dir(&state.data_dir_or_default());
    let in_process = mitm_in_process_running();
    let pid = if in_process.is_some() {
        Some(std::process::id() as i64)
    } else {
        std::fs::read_to_string(dir.join(".mitm.pid"))
            .ok()
            .and_then(|t| t.trim().parse::<i64>().ok())
            .filter(|p| mitm_pid_alive(*p))
    };
    let hosts_path = if cfg!(windows) {
        std::path::PathBuf::from(r"C:\Windows\System32\drivers\etc\hosts")
    } else {
        std::path::PathBuf::from("/etc/hosts")
    };
    let hosts = std::fs::read_to_string(&hosts_path).unwrap_or_default();
    let trust = openproxy_core::antigravity_mitm::cert_trust_status(&dir.join("rootCA.crt"));
    json!({
        "running": pid.is_some(),
        "pid": pid,
        "port": in_process.unwrap_or_else(mitm_port),
        "mode": if in_process.is_some() { "rust-in-process" } else { "rust" },
        "certExists": dir.join("rootCA.crt").is_file(),
        "certPath": dir.join("rootCA.crt").to_string_lossy(),
        "certExpired": trust.get("certExpired").cloned().unwrap_or(Value::Null),
        "certSha256Fingerprint": trust.get("certSha256Fingerprint").cloned().unwrap_or(Value::Null),
        "dnsStatus": openproxy_core::antigravity_mitm::dns_status_from_hosts(&hosts),
    })
}

/// Aliases snapshot from `mitmAlias` KV (tool -> model map; values
/// may be objects or JSON strings depending on writer).
fn mitm_aliases(
    state: &AppState,
) -> std::collections::HashMap<String, serde_json::Map<String, Value>> {
    let mut out = std::collections::HashMap::new();
    if let Ok(rows) = state.store.kv_get_all("mitmAlias") {
        for (tool, value) in rows {
            let map = match &value {
                Value::Object(m) => Some(m.clone()),
                Value::String(s) => serde_json::from_str::<Value>(s)
                    .ok()
                    .and_then(|v| v.as_object().cloned()),
                _ => None,
            };
            if let Some(map) = map {
                out.insert(tool, map);
            }
        }
    }
    out
}

/// POST /api/mitm/start — Root CA (pure Rust), bind, serve the
/// in-process TLS proxy. Body (optional):
/// `{apiKey, sudoPassword, mitmRouterBaseUrl}`.
pub async fn mitm_start_post(State(state): State<AppState>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let data_dir = state.data_dir_or_default();
    let dir = openproxy_core::antigravity_mitm::mitm_dir(&data_dir);
    // Reuse in-process proxy.
    if mitm_in_process_running().is_some() {
        let _ = state.store.update_settings(&json!({"mitmEnabled": true}));
        let mut out = mitm_status_body(&state);
        out["alreadyRunning"] = json!(true);
        return Json(out).into_response();
    }
    // Reuse a live external (sudo child / legacy) pid.
    if let Ok(text) = std::fs::read_to_string(dir.join(".mitm.pid")) {
        if let Ok(pid) = text.trim().parse::<i64>() {
            if pid != std::process::id() as i64 && mitm_pid_alive(pid) {
                let _ = state.store.update_settings(&json!({"mitmEnabled": true}));
                let mut out = mitm_status_body(&state);
                out["alreadyRunning"] = json!(true);
                return Json(out).into_response();
            }
        }
    }
    // Step 1: Root CA (pure Rust; no openssl/Node).
    let (cert_path, key_path, cert_generated) =
        match openproxy_core::antigravity_mitm::ensure_root_ca(&dir) {
            Ok(v) => v,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };
    let instructions = openproxy_core::antigravity_mitm::mitm_manual_instructions(&cert_path);
    let trust = openproxy_core::antigravity_mitm::cert_trust_status(&cert_path);
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let router_base = body
        .get("mitmRouterBaseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| settings.get("mitmRouterBaseUrl").and_then(Value::as_str))
        .unwrap_or("http://localhost:20128")
        .trim_end_matches('/')
        .to_string();
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            state.store.get_api_keys().ok().and_then(|keys| {
                keys.into_iter().find_map(|k| {
                    k.get("key")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
            })
        })
        .unwrap_or_else(|| "sk_9router".to_string());
    let aliases = mitm_aliases(&state);
    let port = mitm_port();
    // Step 2: bind (privilege / in-use detection with precise codes).
    let listener = match std::net::TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": format!("Port {port} is already in use."),
                    "code": "PORT_443_BUSY",
                    "certGenerated": cert_generated,
                    "instructions": instructions,
                    "trust": trust,
                })),
            )
                .into_response();
        }
        Err(e) => {
            // Privileged re-exec via sudo when a password was given.
            let sudo_password = body
                .get("sudoPassword")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            // Windows has no sudo and no password-based elevation
            // path: a supplied sudoPassword must not fall through
            // to spawning a nonexistent `sudo`. Precise honest
            // error in the same PRIVILEGE_REQUIRED envelope (and
            // Administrator wording as cli-tools antigravity-mitm).
            if cfg!(windows) && sudo_password.is_some() {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": format!("Cannot bind port {port} ({e}). Administrator required — restart OpenProxy as Administrator; sudoPassword elevation is not supported on Windows."),
                        "code": "PRIVILEGE_REQUIRED",
                        "certGenerated": cert_generated,
                        "instructions": instructions,
                        "trust": trust,
                    })),
                )
                    .into_response();
            }
            if let Some(pwd) = sudo_password {
                return mitm_start_via_sudo(
                    &state,
                    &data_dir,
                    &dir,
                    port,
                    &router_base,
                    &api_key,
                    &aliases,
                    &pwd,
                    cert_generated,
                    instructions,
                    trust,
                )
                .await;
            }
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": if cfg!(windows) {
                        format!("Cannot bind port {port} ({e}). Administrator required — restart OpenProxy as Administrator.")
                    } else {
                        format!("Cannot bind port {port} ({e}). Root or sudo password required to start MITM.")
                    },
                    "code": "PRIVILEGE_REQUIRED",
                    "certGenerated": cert_generated,
                    "instructions": instructions,
                    "trust": trust,
                })),
            )
                .into_response();
        }
    };
    // Step 3: serve in-process (TLS).
    let config = MitmProxyConfig {
        router_base,
        api_key,
        aliases,
        ca_cert_pem: std::fs::read_to_string(&cert_path).unwrap_or_default(),
        ca_key_pem: std::fs::read_to_string(&key_path).unwrap_or_default(),
    };
    match spawn_mitm_proxy(listener, config, crate::serve::ServeConfig::from_env()) {
        Ok(running) => {
            let bound_port = running.port;
            if let Ok(mut guard) = MITM_PROXY.lock() {
                *guard = Some(running);
            }
            let _ = std::fs::write(dir.join(".mitm.pid"), std::process::id().to_string());
            // Health: TCP accept on the bound port.
            let healthy = std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], bound_port)),
                std::time::Duration::from_millis(500),
            )
            .is_ok();
            if !healthy {
                let _ = mitm_stop_in_process();
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "MITM proxy failed health check after bind",
                );
            }
            let _ = state.store.update_settings(&json!({
                "mitmEnabled": true, "mitmCertInstalled": true,
            }));
            let mut out = mitm_status_body(&state);
            out["certGenerated"] = json!(cert_generated);
            out["instructions"] = instructions;
            out["trust"] = trust;
            Json(out).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": e,
                "code": "MITM_TLS_NOT_COMPILED",
                "certGenerated": cert_generated,
                "instructions": instructions,
                "trust": trust,
            })),
        )
            .into_response(),
    }
}

/// Sudo re-exec: `sudo -S -E <current_exe> __mitm-proxy` with the
/// proxy config in env (aliases as JSON). The child is this same
/// Rust binary — no Node. Requires the `__mitm-proxy` dispatch in
/// main.rs (C3-routes.txt snippet).
#[allow(clippy::too_many_arguments)]
async fn mitm_start_via_sudo(
    state: &AppState,
    data_dir: &std::path::Path,
    dir: &std::path::Path,
    port: u16,
    router_base: &str,
    api_key: &str,
    aliases: &std::collections::HashMap<String, serde_json::Map<String, Value>>,
    sudo_password: &str,
    cert_generated: bool,
    instructions: Value,
    trust: Value,
) -> Response {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let log_path = dir.join("mitm.log");
    let aliases_json = serde_json::to_string(aliases).unwrap_or_else(|_| "{}".into());
    let mut cmd = std::process::Command::new("sudo");
    cmd.args(["-S", "-E"])
        .arg(&exe)
        .arg("__mitm-proxy")
        .env("DATA_DIR", data_dir)
        .env("MITM_PORT", port.to_string())
        .env("MITM_ROUTER_BASE", router_base)
        .env("ROUTER_API_KEY", api_key)
        .env("MITM_ALIASES_JSON", aliases_json)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    openproxy_gateway::proc_util::own_process_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to spawn MITM proxy via sudo: {e}"),
            );
        }
    };
    // Disk-bounded mitm.log via drained pipes, not append fd.
    openproxy_gateway::proc_util::drain_to_bounded_log(
        child.stdout.take(),
        child.stderr.take(),
        log_path.clone(),
        openproxy_gateway::proc_util::MAX_SIDECAR_LOG_BYTES,
        openproxy_gateway::proc_util::SIDECAR_LOG_KEEP_BYTES,
    );
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = writeln!(stdin, "{sudo_password}");
    }
    let pid = child.id() as i64;
    let _ = std::fs::write(dir.join(".mitm.pid"), pid.to_string());
    let mut healthy = false;
    for _ in 0..16 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::time::Duration::from_millis(300),
        )
        .is_ok()
        {
            healthy = true;
            break;
        }
    }
    if !healthy {
        openproxy_gateway::proc_util::kill_child_tree(&mut child, true);
        let _ = child.wait();
        let _ = std::fs::remove_file(dir.join(".mitm.pid"));
        let tail = openproxy_gateway::proc_util::read_tail_capped(&log_path, 64 * 1024);
        let last = tail.lines().last().unwrap_or("").to_string();
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": format!("MITM server failed to start. Check sudo password or port {port} access. {last}"),
                "code": "MITM_START_FAILED",
                "certGenerated": cert_generated,
                "instructions": instructions,
                "trust": trust,
            })),
        )
            .into_response();
    }
    // Detached sidecar, reaped on exit (no zombie) — this path
    // previously dropped the handle unreaped.
    openproxy_gateway::proc_util::reap_detached(child);
    let _ = state.store.update_settings(&json!({
        "mitmEnabled": true, "mitmCertInstalled": true,
    }));
    let mut out = mitm_status_body(state);
    out["certGenerated"] = json!(cert_generated);
    out["instructions"] = instructions;
    out["trust"] = trust;
    Json(out).into_response()
}

fn mitm_stop_in_process() -> bool {
    let running = MITM_PROXY.lock().ok().and_then(|mut g| g.take());
    match running {
        Some(r) => {
            let _ = r.shutdown.send(());
            r.join.abort();
            true
        }
        None => false,
    }
}

/// POST /api/mitm/stop — stop the in-process proxy (and any legacy
/// pid-file process), remove tool DNS entries from hosts when
/// writable (else precise manual-cleanup note), clear pid/lock.
pub async fn mitm_stop_post(State(state): State<AppState>, body: Option<Json<Value>>) -> Response {
    let _ = body;
    let dir = openproxy_core::antigravity_mitm::mitm_dir(&state.data_dir_or_default());
    let mut stopped = mitm_stop_in_process();
    let pid = std::fs::read_to_string(dir.join(".mitm.pid"))
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok());
    if let Some(pid) = pid {
        if pid > 1 && pid != std::process::id() as i64 && mitm_pid_alive(pid) {
            // Tree kill: sudo's child (the proxy) and any
            // grandchildren get the signal, not just sudo.
            // KILL is unconditional after grace so a
            // TERM-ignoring grandchild cannot outlive the leader.
            openproxy_gateway::proc_util::kill_process_tree(pid as u32, false);
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            openproxy_gateway::proc_util::kill_process_tree(pid as u32, true);
            stopped = true;
        }
    }
    let hosts_path = if cfg!(windows) {
        std::path::PathBuf::from(r"C:\Windows\System32\drivers\etc\hosts")
    } else {
        std::path::PathBuf::from("/etc/hosts")
    };
    let mut dns_cleaned = false;
    let mut dns_note: Option<String> = None;
    if let Ok(content) = std::fs::read_to_string(&hosts_path) {
        let cleaned = openproxy_core::antigravity_mitm::remove_tool_hosts_from_hosts(&content);
        if cleaned != content {
            match openproxy_core::antigravity_mitm::write_hosts_file(&hosts_path, &cleaned) {
                Ok(()) => dns_cleaned = true,
                Err(e) => dns_note = Some(e),
            }
        } else {
            dns_cleaned = true;
        }
    }
    let _ = std::fs::remove_file(dir.join(".mitm.pid"));
    let _ = std::fs::remove_file(dir.join(".mitm.lock"));
    let _ = state.store.update_settings(&json!({"mitmEnabled": false}));
    Json(json!({
        "running": false,
        "pid": Value::Null,
        "stopped": stopped,
        "dnsCleaned": dns_cleaned,
        "dnsNote": dns_note,
    }))
    .into_response()
}

/// Hidden subcommand entry (`__mitm-proxy`, sudo child): config from
/// env, serve until SIGTERM/SIGINT. Wired in main.rs per snippet.
pub async fn run_mitm_proxy_cli() -> i32 {
    let data_dir = std::env::var_os("DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(".openproxy"));
    let dir = openproxy_core::antigravity_mitm::mitm_dir(&data_dir);
    let (cert_path, key_path, _) = match openproxy_core::antigravity_mitm::ensure_root_ca(&dir) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mitm-proxy: {}", openproxy_core::redact::redact_secrets(&e));
            return 1;
        }
    };
    let aliases: std::collections::HashMap<String, serde_json::Map<String, Value>> =
        std::env::var("MITM_ALIASES_JSON")
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
    let config = MitmProxyConfig {
        router_base: std::env::var("MITM_ROUTER_BASE")
            .unwrap_or_else(|_| "http://localhost:20128".into())
            .trim_end_matches('/')
            .to_string(),
        api_key: std::env::var("ROUTER_API_KEY").unwrap_or_else(|_| "sk_9router".into()),
        aliases,
        ca_cert_pem: std::fs::read_to_string(&cert_path).unwrap_or_default(),
        ca_key_pem: std::fs::read_to_string(&key_path).unwrap_or_default(),
    };
    let port = mitm_port();
    let listener = match std::net::TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "mitm-proxy: bind {port}: {}",
                openproxy_core::redact::redact_secrets(&e.to_string())
            );
            return 1;
        }
    };
    match spawn_mitm_proxy(listener, config, crate::serve::ServeConfig::from_env()) {
        Ok(running) => {
            println!("mitm-proxy listening on :{}", running.port);
            let _ = tokio::signal::ctrl_c().await;
            let _ = running.shutdown.send(());
            running.join.abort();
            0
        }
        Err(e) => {
            eprintln!("mitm-proxy: {}", openproxy_core::redact::redact_secrets(&e));
            1
        }
    }
}

// --- Proxy serving (TLS termination cfg-gated; request handling
// transport-agnostic and unit-tested over plain duplex streams). ---
//
// Slowloris hardening mirrors the main listener (`crate::serve`,
// round 18): the same `ServeConfig::from_env()` budget (header-read
// timeout 30 s, connection cap 1024, same env knobs). The deadline
// starts at accept and covers the TLS handshake plus the request
// head — previously both waited forever and connections spawned
// without bound. Once the head is parsed the deadline is gone:
// request bodies and streamed responses are never cut by it (the
// forwarder's own 600 s upstream timeout still applies), and
// connections count against the cap for their whole lifetime.

#[cfg(feature = "mitm-tls")]
fn spawn_mitm_proxy(
    listener: std::net::TcpListener,
    config: MitmProxyConfig,
    limits: crate::serve::ServeConfig,
) -> Result<MitmRunning, String> {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(443);
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
    let acceptor = mitm_tls_acceptor(&config)?;
    let semaphore = (limits.max_connections > 0)
        .then(|| std::sync::Arc::new(tokio::sync::Semaphore::new(limits.max_connections)));
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let join = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            // Same Nagle/delayed-ACK stall as the main
                            // listener (see `crate::serve`): streamed
                            // MITM responses would otherwise wait ~40ms
                            // per small write on keep-alive connections.
                            let _ = stream.set_nodelay(true);
                            // Over-cap connections are closed
                            // immediately, not queued (as in
                            // `crate::serve`).
                            let permit = match &semaphore {
                                Some(sem) => match sem.clone().try_acquire_owned() {
                                    Ok(permit) => Some(permit),
                                    Err(_) => {
                                        drop(stream);
                                        continue;
                                    }
                                },
                                None => None,
                            };
                            let head_deadline = limits
                                .header_read_timeout
                                .map(|budget| tokio::time::Instant::now() + budget);
                            let acceptor = acceptor.clone();
                            let config = config.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                let handshake = acceptor.accept(stream);
                                let accepted = match head_deadline {
                                    Some(deadline) => {
                                        tokio::time::timeout_at(deadline, handshake).await
                                    }
                                    None => Ok(handshake.await),
                                };
                                match accepted {
                                    Ok(Ok(tls)) => {
                                        let _ = handle_mitm_connection(
                                            tls,
                                            &config,
                                            head_deadline,
                                        )
                                        .await;
                                    }
                                    Ok(Err(e)) => eprintln!(
                                        "mitm tls accept: {}",
                                        openproxy_core::redact::redact_secrets(&e.to_string())
                                    ),
                                    // Handshake slowloris: drop
                                    // silently, as `crate::serve`
                                    // does for header timeouts.
                                    Err(_elapsed) => {}
                                }
                            });
                        }
                        Err(e) => {
                            eprintln!(
                                "mitm accept: {}",
                                openproxy_core::redact::redact_secrets(&e.to_string())
                            );
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        }
                    }
                }
            }
        }
    });
    Ok(MitmRunning {
        port,
        shutdown: shutdown_tx,
        join,
    })
}

#[cfg(not(feature = "mitm-tls"))]
fn spawn_mitm_proxy(
    _listener: std::net::TcpListener,
    _config: MitmProxyConfig,
    _limits: crate::serve::ServeConfig,
) -> Result<MitmRunning, String> {
    Err(
        "MITM TLS proxy is not compiled into this binary (cargo feature `mitm-tls` / \
         rustls dependency missing). Root CA was generated; no proxy was started and no \
         Node.js fallback is used. Rebuild with --features mitm-tls."
            .to_string(),
    )
}

/// SNI cert resolver: per-host leaf signed by the Root CA, cached.
#[cfg(feature = "mitm-tls")]
// rustls 0.23.49 deprecates the ring provider (no post-quantum groups);
// ring is the only provider enabled here and MITM leaf signing needs it.
#[allow(deprecated)]
fn mitm_tls_acceptor(config: &MitmProxyConfig) -> Result<tokio_rustls::TlsAcceptor, String> {
    use std::sync::Arc;

    #[derive(Debug)]
    struct LeafResolver {
        ca_cert_pem: String,
        ca_key_pem: String,
        cache: std::sync::Mutex<std::collections::HashMap<String, Arc<rustls::sign::CertifiedKey>>>,
    }

    impl LeafResolver {
        fn certified_key(&self, host: &str) -> Option<Arc<rustls::sign::CertifiedKey>> {
            if let Ok(cache) = self.cache.lock() {
                if let Some(k) = cache.get(host) {
                    return Some(k.clone());
                }
            }
            let (leaf_pem, leaf_key_pem) =
                openproxy_core::antigravity_mitm::generate_leaf_cert_pem(
                    host,
                    &self.ca_cert_pem,
                    &self.ca_key_pem,
                )
                .ok()?;
            let cert_der = pem_der(&leaf_pem)?;
            let ca_der = pem_der(&self.ca_cert_pem)?;
            let key_der = pem_der(&leaf_key_pem)?;
            let signing_key = rustls::crypto::ring::sign::any_supported_type(
                &rustls::pki_types::PrivateKeyDer::Pkcs8(key_der.into()),
            )
            .ok()?;
            let certified = Arc::new(rustls::sign::CertifiedKey::new(
                vec![
                    rustls::pki_types::CertificateDer::from(cert_der),
                    rustls::pki_types::CertificateDer::from(ca_der),
                ],
                signing_key,
            ));
            if let Ok(mut cache) = self.cache.lock() {
                cache.insert(host.to_string(), certified.clone());
            }
            Some(certified)
        }
    }

    impl rustls::server::ResolvesServerCert for LeafResolver {
        fn resolve(
            &self,
            client_hello: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            let host = client_hello
                .server_name()
                .unwrap_or("daily-cloudcode-pa.googleapis.com")
                .to_string();
            self.certified_key(&host)
        }
    }

    fn pem_der(pem: &str) -> Option<Vec<u8>> {
        use base64::Engine as _;
        let body: String = pem
            .lines()
            .filter(|l| !l.contains("-----"))
            .collect::<Vec<_>>()
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        base64::engine::general_purpose::STANDARD.decode(body).ok()
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server_config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(LeafResolver {
            ca_cert_pem: config.ca_cert_pem.clone(),
            ca_key_pem: config.ca_key_pem.clone(),
            cache: std::sync::Mutex::new(std::collections::HashMap::new()),
        }));
    server_config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(server_config)))
}

/// Handle one decrypted HTTP/1.1 request (oracle server.js handler).
/// `head_deadline` bounds only the request-head read (it starts at
/// accept, covering the TLS handshake); the body read and the
/// streamed response below are deliberately not timed out by it.
#[allow(dead_code)] // used by mitm-tls serving + unit tests
async fn handle_mitm_connection<S>(
    mut stream: S,
    config: &MitmProxyConfig,
    head_deadline: Option<tokio::time::Instant>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncReadExt;
    // Read head + body (content-length or chunked, 64 MiB cap).
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16384];
    let read_head = async {
        loop {
            if let Some(parsed) = openproxy_gateway::mitm::parse_http_head(&buf) {
                return Ok(Some(parsed));
            }
            if buf.len() > 1_048_576 {
                return Err("request head too large".to_string());
            }
            let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
            if n == 0 {
                return Ok(None);
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    };
    let parsed = match head_deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, read_head)
            .await
            .map_err(|_| "request head timeout".to_string())??,
        None => read_head.await?,
    };
    let Some((head, head_len)) = parsed else {
        return Ok(());
    };
    let mut body: Vec<u8> = buf[head_len..].to_vec();
    if head.chunked {
        loop {
            if let Some(decoded) = openproxy_gateway::mitm::decode_chunked(&body) {
                body = decoded;
                break;
            }
            if body.len() > 67_108_864 {
                return Err("request body too large".into());
            }
            let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
    } else {
        while body.len() < head.content_length {
            if body.len() > 67_108_864 {
                return Err("request body too large".into());
            }
            let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(head.content_length);
    }
    let host = head
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let aliases = config.aliases.clone();
    let decision = openproxy_gateway::mitm::mitm_decision(
        &host,
        &head.target,
        &head.headers,
        &body,
        &|tool: &str| aliases.get(tool).cloned(),
    );
    use openproxy_gateway::mitm::MitmDecision;
    match decision {
        MitmDecision::Health => {
            let payload = json!({"ok": true, "pid": std::process::id()}).to_string();
            write_simple_response(&mut stream, 200, "application/json", payload.as_bytes()).await
        }
        MitmDecision::CursorNotImplemented => {
            let payload = json!({"error": {"message": "Cursor MITM support is coming soon.", "type": "not_implemented"}})
                .to_string();
            write_simple_response(&mut stream, 501, "application/json", payload.as_bytes()).await
        }
        MitmDecision::Intercept {
            tool,
            mapped_model,
            router_path,
        } if tool == "kiro" => {
            // Kiro intercept (oracle handlers/kiro.js): CodeWhisperer
            // body → OpenAI body to the router, OpenAI SSE response
            // re-encoded as AWS EventStream frames for the IDE.
            let openai_body =
                match openproxy_gateway::mitm_kiro::kiro_openai_body(&body, &mapped_model) {
                    Ok(b) => b,
                    Err(message) => {
                        let payload = openproxy_gateway::mitm_kiro::kiro_mitm_error_body(&message)
                            .to_string();
                        return write_simple_response(
                            &mut stream,
                            500,
                            "application/json",
                            payload.as_bytes(),
                        )
                        .await;
                    }
                };
            let url = format!("{}{}", config.router_base, router_path);
            forward_kiro_intercept(
                &mut stream,
                &url,
                &head.headers,
                openai_body.to_string().into_bytes(),
                &config.api_key,
                &mapped_model,
            )
            .await
        }
        MitmDecision::Intercept {
            mapped_model,
            router_path,
            ..
        } => {
            // Model swap + forward JSON to router (antigravity/copilot handlers).
            let mut json_body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            if let Some(obj) = json_body.as_object_mut() {
                obj.insert("model".into(), json!(mapped_model));
            }
            let url = format!("{}{}", config.router_base, router_path);
            forward_and_stream(
                &mut stream,
                reqwest::Method::POST,
                &url,
                &head.headers,
                Some(json_body.to_string().into_bytes()),
                Some(&config.api_key),
                None,
            )
            .await
        }
        MitmDecision::Passthrough { .. } => {
            let target_host = openproxy_gateway::mitm::passthrough_target_host(&host, &head.target);
            // Antigravity IDE version override (oracle passthrough).
            let (body, headers) = if target_host.contains("cloudcode-pa") {
                apply_version_override(body, head.headers.clone(), &head.target)
            } else {
                (body, head.headers.clone())
            };
            let url = format!("https://{target_host}{}", head.target);
            let method =
                reqwest::Method::from_bytes(head.method.as_bytes()).unwrap_or(reqwest::Method::GET);
            forward_and_stream(
                &mut stream,
                method,
                &url,
                &headers,
                Some(body),
                None,
                Some(target_host),
            )
            .await
        }
    }
}

#[allow(dead_code)] // used by mitm-tls serving + unit tests
fn apply_version_override(
    body: Vec<u8>,
    headers: Vec<(String, String)>,
    url: &str,
) -> (Vec<u8>, Vec<(String, String)>) {
    let mut header_map = serde_json::Map::new();
    for (k, v) in &headers {
        header_map.insert(k.to_ascii_lowercase(), json!(v));
    }
    let body_marker = json!({"$buffer": body.iter().map(|b| json!(b)).collect::<Vec<_>>()});
    match openproxy_gateway::mitm::apply_antigravity_ide_version_override(
        body_marker,
        Value::Object(header_map),
        json!(url),
    ) {
        Ok(out) => {
            let new_body = out
                .pointer("/bodyBuffer/$buffer")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                        .collect::<Vec<u8>>()
                })
                .unwrap_or(body);
            let new_headers = out
                .get("headers")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect::<Vec<_>>()
                })
                .unwrap_or(headers);
            (new_body, new_headers)
        }
        Err(_) => (body, headers),
    }
}

#[allow(dead_code)] // used by mitm-tls serving + unit tests
async fn write_simple_response<S>(
    stream: &mut S,
    status: u16,
    content_type: &str,
    payload: &[u8],
) -> Result<(), String>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status_text(status),
        payload.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    stream.write_all(payload).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        _ => "Status",
    }
}

/// Forward via reqwest and stream the response back chunked.
/// `resolve_host`: pin DNS to the 8.8.8.8-resolved IP (passthrough,
/// bypasses /etc/hosts loop; oracle `rejectUnauthorized: false`).
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // used by mitm-tls serving + unit tests
async fn forward_and_stream<S>(
    stream: &mut S,
    method: reqwest::Method,
    url: &str,
    client_headers: &[(String, String)],
    body: Option<Vec<u8>>,
    bearer: Option<&str>,
    resolve_host: Option<String>,
) -> Result<(), String>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    // Streamed forwarder: same socket tuning as the shared chat
    // client (explicit NODELAY + 60 s TCP keepalive under the
    // 600 s stream budget; see `crate::upstream_client_builder`).
    let mut builder = crate::upstream_client_builder(600);
    if let Some(host) = &resolve_host {
        let host_clone = host.clone();
        let ip = tokio::task::spawn_blocking(move || {
            openproxy_gateway::mitm::resolve_upstream_ip(&host_clone)
        })
        .await
        .map_err(|e| e.to_string())??;
        builder = builder
            .resolve(host, std::net::SocketAddr::from((ip, 443)))
            .danger_accept_invalid_certs(true);
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let mut req = client.request(method, url);
    const STRIP: &[&str] = &[
        "host",
        "content-length",
        "connection",
        "transfer-encoding",
        "proxy-connection",
        "keep-alive",
    ];
    for (k, v) in client_headers {
        let lk = k.to_ascii_lowercase();
        if STRIP.contains(&lk.as_str()) {
            continue;
        }
        if bearer.is_some() && (lk == "authorization" || lk == "content-type") {
            continue;
        }
        req = req.header(k, v);
    }
    if let Some(host) = &resolve_host {
        req = req.header("host", host);
    }
    if let Some(key) = bearer {
        req = req
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {key}"));
    }
    if let Some(bytes) = body {
        if !bytes.is_empty() {
            req = req.body(bytes);
        }
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let payload =
                json!({"error": {"message": e.to_string(), "type": "mitm_error"}}).to_string();
            return write_simple_response(stream, 502, "application/json", payload.as_bytes())
                .await;
        }
    };
    let status = resp.status().as_u16();
    let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status));
    for (k, v) in resp.headers() {
        let lk = k.as_str().to_ascii_lowercase();
        if [
            "connection",
            "transfer-encoding",
            "content-length",
            "keep-alive",
        ]
        .contains(&lk.as_str())
        {
            continue;
        }
        if let Ok(v) = v.to_str() {
            head.push_str(&format!("{}: {v}\r\n", k.as_str()));
        }
    }
    head.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut body_stream = resp.bytes_stream();
    while let Some(chunk) = body_stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if chunk.is_empty() {
            continue;
        }
        stream
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stream.write_all(&chunk).await.map_err(|e| e.to_string())?;
        stream.write_all(b"\r\n").await.map_err(|e| e.to_string())?;
        stream.flush().await.map_err(|e| e.to_string())?;
    }
    stream
        .write_all(b"0\r\n\r\n")
        .await
        .map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

/// Kiro intercept forward (oracle `handlers/kiro.js:intercept` +
/// `base.js:fetchRouter`/`pipeTransformedEventStream`): POST the
/// rewritten OpenAI body to the router, stream its SSE back through
/// the EventStream encoder. Oracle always answers 200
/// `application/vnd.amazon.eventstream` once the router responds.
#[allow(dead_code)] // used by mitm-tls serving + unit tests
async fn forward_kiro_intercept<S>(
    stream: &mut S,
    url: &str,
    client_headers: &[(String, String)],
    body: Vec<u8>,
    api_key: &str,
    mapped_model: &str,
) -> Result<(), String>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.post(url);
    // base.js STRIP_HEADERS.
    const STRIP: &[&str] = &[
        "host",
        "content-length",
        "connection",
        "transfer-encoding",
        "content-type",
        "authorization",
    ];
    for (k, v) in client_headers {
        if STRIP.contains(&k.to_ascii_lowercase().as_str()) {
            continue;
        }
        req = req.header(k, v);
    }
    req = req
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {api_key}"))
        .body(body);
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let payload =
                openproxy_gateway::mitm_kiro::kiro_mitm_error_body(&e.to_string()).to_string();
            return write_simple_response(stream, 500, "application/json", payload.as_bytes())
                .await;
        }
    };
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.amazon.eventstream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut decoder = openproxy_gateway::mitm_kiro::KiroSseDecoder::new(mapped_model);
    let write_chunk = async |stream: &mut S, bytes: &[u8]| -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        stream
            .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stream.write_all(bytes).await.map_err(|e| e.to_string())?;
        stream.write_all(b"\r\n").await.map_err(|e| e.to_string())?;
        stream.flush().await.map_err(|e| e.to_string())
    };
    let mut body_stream = resp.bytes_stream();
    while let Some(chunk) = body_stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        // Oversize SSE line: error surfaces (connection ends
        // without the terminal chunk) instead of truncating.
        let frames = decoder.push(&chunk).map_err(|e| e.to_string())?;
        write_chunk(stream, &frames).await?;
    }
    let frames = decoder.finish().map_err(|e| e.to_string())?;
    write_chunk(stream, &frames).await?;
    stream
        .write_all(b"0\r\n\r\n")
        .await
        .map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

// ===========================================================================
// Quota auto-ping (oracle `src/shared/services/quotaAutoPing.js` +
// `quotaPingSchedule.js`, config `QUOTA_AUTOPING_CONFIG` config.js:66)
// ===========================================================================

const PING_LEAD_MS: i64 = 5_000;
const REFRESH_AHEAD_MS: i64 = 300_000;
const FAILURE_COOLDOWN_MS: i64 = 900_000;

struct QuotaProvider {
    id: &'static str,
    settings_key: &'static str,
    quota_key: &'static str,
    ping_model: &'static str,
    ping_when_reset_slides: bool,
    reset_drift_ms: i64,
    min_ping_interval_ms: i64,
    skip_when_blocking_exhausted: bool,
}

const QUOTA_PROVIDERS: &[QuotaProvider] = &[
    QuotaProvider {
        id: "claude",
        settings_key: "claudeAutoPing",
        quota_key: "session (5h)",
        ping_model: "claude-haiku-4-5-20251001",
        ping_when_reset_slides: false,
        reset_drift_ms: 0,
        min_ping_interval_ms: 0,
        skip_when_blocking_exhausted: false,
    },
    QuotaProvider {
        id: "codex",
        settings_key: "codexAutoPing",
        quota_key: "session",
        ping_model: "gpt-5.6-terra",
        ping_when_reset_slides: true,
        reset_drift_ms: 30_000,
        min_ping_interval_ms: 600_000,
        skip_when_blocking_exhausted: true,
    },
];

/// Upstream seam for quota usage + synthetic ping (mocked in tests).
pub trait QuotaTransport: Sync {
    /// Normalized quotas map `{name: {used,total,remaining,resetAt}}`.
    fn get_usage(
        &self,
        provider: &str,
        conn: &Value,
    ) -> impl std::future::Future<Output = Value> + Send;
    /// Send the tiny synthetic ping; true iff upstream accepted it.
    fn send_ping(
        &self,
        provider: &str,
        conn: &Value,
    ) -> impl std::future::Future<Output = bool> + Send;
}

/// Real transport: Claude OAuth usage + Messages ping; Codex wham
/// usage + Responses ping (quotaAutoPing.js sendClaudePing:133,
/// sendCodexPing:169 via the codex executor endpoint).
pub struct ReqwestQuotaTransport;

fn conn_token(conn: &Value) -> String {
    conn.get("accessToken")
        .and_then(Value::as_str)
        .or_else(|| conn.get("apiKey").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

fn codex_account_id(conn: &Value) -> Option<String> {
    let psd = conn.get("providerSpecificData")?;
    ["workspaceId", "accountId", "chatgptAccountId"]
        .iter()
        .find_map(|k| psd.get(k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Parse Claude OAuth usage (`five_hour`/`seven_day` windows).
pub fn parse_claude_quota_usage(data: &Value) -> Value {
    let mut quotas = Map::new();
    for (key, name) in [("five_hour", "session (5h)"), ("seven_day", "weekly (7d)")] {
        if let Some(w) = data.get(key) {
            if let Some(util) = w.get("utilization").and_then(Value::as_f64) {
                let used = util.clamp(0.0, 100.0);
                quotas.insert(
                    name.to_string(),
                    json!({
                        "used": used, "total": 100, "remaining": (100.0 - used).max(0.0),
                        "resetAt": w.get("resets_at").cloned().unwrap_or(Value::Null),
                        "unlimited": false,
                    }),
                );
            }
        }
    }
    Value::Object(quotas)
}

/// Parse Codex wham usage (`rate_limit.primary_window/secondary_window`).
pub fn parse_codex_quota_usage(data: &Value) -> Value {
    let rl = data
        .get("rate_limit")
        .or_else(|| data.get("rate_limits"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut quotas = Map::new();
    for (key, name) in [
        ("primary_window", "session"),
        ("secondary_window", "weekly"),
    ] {
        if let Some(w) = rl.get(key) {
            let used = w
                .get("used_percent")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .clamp(0.0, 100.0);
            quotas.insert(
                name.to_string(),
                json!({
                    "used": used, "total": 100, "remaining": (100.0 - used).max(0.0),
                    "resetAt": w.get("reset_at").or_else(|| w.get("resets_at"))
                        .cloned().unwrap_or(Value::Null),
                    "unlimited": false,
                }),
            );
        }
    }
    Value::Object(quotas)
}

/// Synthetic ping payloads (quotaAutoPing.js:143-147 claude,
/// :180-191 codex). Public for tests.
pub fn quota_ping_body(provider: &str) -> Value {
    let model = QUOTA_PROVIDERS
        .iter()
        .find(|p| p.id == provider)
        .map(|p| p.ping_model)
        .unwrap_or("");
    if provider == "claude" {
        json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "hi"}],
        })
    } else {
        json!({
            "model": model,
            "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "hi"}]}],
            "instructions": "Reply with OK.",
            "reasoning": {"effort": "none", "summary": "auto"},
            "store": false,
            "stream": true,
        })
    }
}

impl QuotaTransport for ReqwestQuotaTransport {
    async fn get_usage(&self, provider: &str, conn: &Value) -> Value {
        let token = conn_token(conn);
        if token.is_empty() {
            return json!({});
        }
        let client = match reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
        {
            Ok(c) => c,
            Err(_) => return json!({}),
        };
        if provider == "claude" {
            let resp = client
                .get("https://api.anthropic.com/api/oauth/usage?cedar_ember=1")
                .header("Authorization", format!("Bearer {token}"))
                .header("anthropic-beta", "oauth-2025-04-20")
                .header("anthropic-version", "2023-06-01")
                .header("User-Agent", "claude-cli/2.1.322 (external, cli)")
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let data: Value = read_json_capped(r, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or(Value::Null);
                    parse_claude_quota_usage(&data)
                }
                _ => json!({}),
            }
        } else {
            let mut req = client
                .get("https://chatgpt.com/backend-api/wham/usage")
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json");
            if let Some(id) = codex_account_id(conn) {
                req = req.header("ChatGPT-Account-ID", id);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => {
                    let data: Value = read_json_capped(r, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or(Value::Null);
                    parse_codex_quota_usage(&data)
                }
                _ => json!({}),
            }
        }
    }

    async fn send_ping(&self, provider: &str, conn: &Value) -> bool {
        let token = conn_token(conn);
        if token.is_empty() {
            return false;
        }
        let client = match reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
        {
            Ok(c) => c,
            Err(_) => return false,
        };
        if provider == "claude" {
            // CLAUDE_CLI_SPOOF_HEADERS (providers/shared.js:39) subset
            // + Bearer OAuth token (quotaAutoPing.js:135).
            let resp = client
                .post("https://api.anthropic.com/v1/messages?beta=true")
                .header("Authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("Anthropic-Version", "2023-06-01")
                .header(
                    "Anthropic-Beta",
                    "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14",
                )
                .header("User-Agent", "claude-cli/2.1.322 (external, sdk-cli)")
                .header("X-App", "cli")
                .json(&quota_ping_body("claude"))
                .send()
                .await;
            matches!(resp, Ok(r) if r.status().is_success())
        } else {
            let mut req = client
                .post("https://chatgpt.com/backend-api/codex/responses")
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header("originator", "codex_cli_rs")
                .header(
                    "session_id",
                    conn.get("id").and_then(Value::as_str).unwrap_or("default"),
                )
                .json(&quota_ping_body("codex"));
            if let Some(id) = codex_account_id(conn) {
                req = req.header("ChatGPT-Account-ID", id);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => {
                    // Codex starts the window only after the stream
                    // completes — drain it (quotaAutoPing.js:200).
                    let _ = read_text_capped(r, MAX_UPSTREAM_BODY_BYTES).await;
                    true
                }
                _ => false,
            }
        }
    }
}

fn reset_at_ms(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => crate::usage_routes::parse_iso_ms(s),
        Value::Number(n) => {
            let x = n.as_f64()?;
            // epoch seconds vs ms
            Some(if x > 1e12 {
                x as i64
            } else {
                (x * 1000.0) as i64
            })
        }
        _ => None,
    }
}

fn normalize_reset_key(ms: i64) -> i64 {
    (ms / 60_000) * 60_000
}

fn quota_exhausted(quota: &Value) -> bool {
    if quota.get("unlimited").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if let Some(remaining) = quota.get("remaining").and_then(Value::as_f64) {
        return remaining <= 0.0;
    }
    let used = quota.get("used").and_then(Value::as_f64);
    let total = quota.get("total").and_then(Value::as_f64);
    matches!((used, total), (Some(u), Some(t)) if t > 0.0 && u >= t)
}

/// Anchored schedule: real IANA/DST
/// handling via `openproxy_usage::quota_schedule` (system TZif
/// zoneinfo, embedded tzdb fallback where none exists, e.g. Windows),
/// replacing the former UTC/fixed-offset fallback (D3).
use openproxy_usage::quota_schedule::{
    due_ping_slot, normalize_ping_schedule, PingSchedule, SLOT_GRACE_MS,
};

fn normalize_schedule(raw: &Value) -> Option<PingSchedule> {
    normalize_ping_schedule(raw)
}

/// Most recent due slot within grace: `(key, at_ms)`.
fn due_slot(schedule: &PingSchedule, now_ms: i64) -> Option<(String, i64)> {
    due_ping_slot(schedule, now_ms, SLOT_GRACE_MS).map(|slot| (slot.key, slot.at_ms))
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn iso_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let tod = ms.rem_euclid(86_400_000);
    let (y, mo, d) = civil_from_days(days);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        tod / 3_600_000,
        (tod % 3_600_000) / 60_000,
        (tod % 60_000) / 1000,
        tod % 1000
    )
}

type QuotaCache = std::sync::Mutex<HashMap<String, i64>>;
fn reset_cache() -> &'static QuotaCache {
    static C: std::sync::OnceLock<QuotaCache> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}
fn failure_cache() -> &'static QuotaCache {
    static C: std::sync::OnceLock<QuotaCache> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// One auto-ping tick over an injected transport
/// (`runQuotaAutoPingTick`, quotaAutoPing.js:300). Account selection:
/// active OAuth connections opted in via
/// `settings.{claude,codex}AutoPing.connections[id]` or an enabled
/// anchored schedule. Returns a summary; `ticked` lists accounts
/// actually pinged.
pub async fn quota_tick_with_transport<T: QuotaTransport>(
    state: &AppState,
    transport: &T,
    now_ms: i64,
) -> Value {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let mut ticked: Vec<Value> = Vec::new();
    let mut checked = 0usize;
    for provider in QUOTA_PROVIDERS {
        let cfg = settings
            .get(provider.settings_key)
            .cloned()
            .unwrap_or(Value::Null);
        let enabled_map = cfg.get("connections").cloned().unwrap_or(Value::Null);
        let schedule_map = cfg.get("schedules").cloned().unwrap_or(Value::Null);
        let has_enabled = enabled_map.as_object().is_some_and(|o| !o.is_empty());
        let has_schedules = schedule_map.as_object().is_some_and(|o| !o.is_empty());
        if !has_enabled && !has_schedules {
            continue;
        }
        let conns = state
            .store
            .get_provider_connections(Some(provider.id), Some(true))
            .unwrap_or_default();
        for conn in conns {
            if conn.get("authType").and_then(Value::as_str) != Some("oauth") {
                continue;
            }
            let Some(conn_id) = conn.get("id").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let reactive = enabled_map.get(&conn_id).and_then(Value::as_bool) == Some(true);
            let schedule = schedule_map.get(&conn_id).and_then(normalize_schedule);
            if !reactive && schedule.is_none() {
                continue;
            }
            checked += 1;
            if ping_connection(
                state,
                provider,
                &conn,
                &conn_id,
                reactive,
                schedule.as_ref(),
                transport,
                now_ms,
            )
            .await
            {
                ticked.push(json!({
                    "provider": provider.id, "connectionId": conn_id,
                }));
            }
        }
    }
    json!({
        "success": true,
        "ticked": ticked,
        "checked": checked,
        "enabled": ["claude", "codex"],
        "warmPing": "wired",
    })
}

/// `pingConnection` (quotaAutoPing.js:210): decide + ping + persist
/// `lastPingAt/lastPingedResetKey/lastPingedSlotKey`. True iff pinged.
#[allow(clippy::too_many_arguments)]
async fn ping_connection<T: QuotaTransport>(
    state: &AppState,
    provider: &QuotaProvider,
    conn: &Value,
    conn_id: &str,
    reactive: bool,
    schedule: Option<&PingSchedule>,
    transport: &T,
    now_ms: i64,
) -> bool {
    let key = format!("{}:{conn_id}", provider.id);
    let cached_reset = reset_cache().lock().ok().and_then(|c| c.get(&key).copied());
    if schedule.is_none() && !provider.ping_when_reset_slides {
        if let Some(cached) = cached_reset {
            if now_ms < cached - REFRESH_AHEAD_MS {
                return false;
            }
        }
    }
    if let Ok(failures) = failure_cache().lock() {
        if let Some(at) = failures.get(&key) {
            if now_ms - at < FAILURE_COOLDOWN_MS {
                return false;
            }
        }
    }
    let quotas = transport.get_usage(provider.id, conn).await;
    let quota = quotas
        .get(provider.quota_key)
        .cloned()
        .unwrap_or(Value::Null);
    let mut reset_ms = quota.get("resetAt").and_then(reset_at_ms);
    if let Some(r) = reset_ms {
        if let Ok(mut c) = reset_cache().lock() {
            c.insert(key.clone(), r);
        }
    }
    if provider.skip_when_blocking_exhausted {
        if let Some(obj) = quotas.as_object() {
            let blocking = obj.iter().any(|(name, q)| {
                name != provider.quota_key
                    && !name.to_lowercase().contains("session")
                    && quota_exhausted(q)
            });
            if blocking {
                return false;
            }
        }
    }
    if quota_exhausted(&quota) {
        return false;
    }
    let last_ping_ms = conn.get("lastPingAt").and_then(reset_at_ms);
    let was_recent = provider.min_ping_interval_ms > 0
        && last_ping_ms.is_some_and(|t| now_ms - t < provider.min_ping_interval_ms);

    let due = schedule.and_then(|s| due_slot(s, now_ms));
    let slot_pending = due.as_ref().is_some_and(|(slot_key, _)| {
        conn.get("lastPingedSlotKey").and_then(Value::as_str) != Some(slot_key.as_str())
    });
    let mut reset_key: Option<i64> = reset_ms.map(normalize_reset_key);
    if slot_pending {
        if was_recent {
            return false;
        }
    } else {
        if !reactive {
            return false;
        }
        let Some(current_reset) = reset_ms else {
            return false;
        };
        let last_pinged_key = conn
            .get("lastPingedResetKey")
            .and_then(reset_at_ms)
            .map(normalize_reset_key)
            .or_else(|| {
                conn.get("lastPingedResetAt")
                    .and_then(reset_at_ms)
                    .map(normalize_reset_key)
            });
        // Catch up a missed cached deadline (claude).
        if !provider.ping_when_reset_slides {
            if let Some(cached) = cached_reset {
                if last_pinged_key != Some(normalize_reset_key(cached))
                    && now_ms >= cached - PING_LEAD_MS
                    && cached != current_reset
                {
                    reset_ms = Some(cached);
                    reset_key = Some(normalize_reset_key(cached));
                }
            }
        }
        let should = if provider.ping_when_reset_slides {
            cached_reset.is_some_and(|cached| current_reset - cached >= provider.reset_drift_ms)
        } else {
            reset_ms.is_some_and(|r| now_ms >= r - PING_LEAD_MS)
        };
        if !should || was_recent {
            return false;
        }
        if last_pinged_key.is_some() && last_pinged_key == reset_key {
            return false;
        }
    }

    if !transport.send_ping(provider.id, conn).await {
        if let Ok(mut f) = failure_cache().lock() {
            f.insert(key, now_ms);
        }
        return false;
    }
    if let Ok(mut f) = failure_cache().lock() {
        f.remove(&key);
    }
    let pinged_at = iso_from_ms(now_ms);
    let mut update = json!({"lastPingAt": pinged_at, "updatedAt": pinged_at});
    if let Some(r) = reset_ms {
        update["lastPingedResetAt"] = json!(iso_from_ms(r));
        update["lastPingedResetKey"] = json!(iso_from_ms(reset_key.unwrap_or(r)));
    }
    if slot_pending {
        if let Some((slot_key, _)) = &due {
            update["lastPingedSlotKey"] = json!(slot_key);
        }
    }
    let _ = state.store.update_provider_connection(conn_id, &update);
    true
}

/// POST /api/quota/auto-ping/tick — one real scheduler tick
/// (quotaAutoPing.js `runQuotaAutoPingTick`): opted-in Claude/Codex
/// OAuth accounts whose 5h window just reset (or whose anchored
/// schedule slot is due) receive the synthetic 1-token warm ping.
pub async fn quota_auto_ping_tick_post(State(state): State<AppState>) -> Response {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let summary = quota_tick_with_transport(&state, &ReqwestQuotaTransport, now_ms).await;
    Json(summary).into_response()
}

// ===========================================================================
// TTS voices
// ===========================================================================

/// Small built-in ISO 639-1 language names (no ICU in Rust). Unknown codes
/// fall back to the code itself — the JS `Intl.DisplayNames` fallback.
fn lang_name(code: &str) -> String {
    let base = code.split(['-', '_']).next().unwrap_or(code);
    let name = match base {
        "en" => "English",
        "es" => "Spanish",
        "fr" => "French",
        "de" => "German",
        "it" => "Italian",
        "pt" => "Portuguese",
        "ru" => "Russian",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh" => "Chinese",
        "ar" => "Arabic",
        "hi" => "Hindi",
        "nl" => "Dutch",
        "sv" => "Swedish",
        "no" => "Norwegian",
        "da" => "Danish",
        "fi" => "Finnish",
        "pl" => "Polish",
        "tr" => "Turkish",
        "uk" => "Ukrainian",
        "vi" => "Vietnamese",
        "th" => "Thai",
        "id" => "Indonesian",
        "ms" => "Malay",
        "cs" => "Czech",
        "sk" => "Slovak",
        "hu" => "Hungarian",
        "ro" => "Romanian",
        "el" => "Greek",
        "he" => "Hebrew",
        "fa" => "Persian",
        "bn" => "Bengali",
        "ta" => "Tamil",
        "te" => "Telugu",
        "mr" => "Marathi",
        "ur" => "Urdu",
        "sw" => "Swahili",
        "af" => "Afrikaans",
        "ca" => "Catalan",
        "hr" => "Croatian",
        "sr" => "Serbian",
        "bg" => "Bulgarian",
        "lt" => "Lithuanian",
        "lv" => "Latvian",
        "et" => "Estonian",
        "sl" => "Slovenian",
        "is" => "Icelandic",
        "ga" => "Irish",
        "eu" => "Basque",
        "gl" => "Galician",
        "cy" => "Welsh",
        "mt" => "Maltese",
        _ => return code.to_string(),
    };
    name.to_string()
}

fn region_name(code: &str) -> String {
    let name = match code.to_uppercase().as_str() {
        "US" => "United States",
        "GB" => "United Kingdom",
        "AU" => "Australia",
        "CA" => "Canada",
        "IN" => "India",
        "IE" => "Ireland",
        "NZ" => "New Zealand",
        "ZA" => "South Africa",
        "NG" => "Nigeria",
        "KE" => "Kenya",
        "GH" => "Ghana",
        "PH" => "Philippines",
        "SG" => "Singapore",
        "MY" => "Malaysia",
        "ID" => "Indonesia",
        "JP" => "Japan",
        "KR" => "South Korea",
        "CN" => "China",
        "TW" => "Taiwan",
        "HK" => "Hong Kong",
        "DE" => "Germany",
        "FR" => "France",
        "ES" => "Spain",
        "IT" => "Italy",
        "PT" => "Portugal",
        "BR" => "Brazil",
        "MX" => "Mexico",
        "AR" => "Argentina",
        "CL" => "Chile",
        "CO" => "Colombia",
        "PE" => "Peru",
        "NL" => "Netherlands",
        "BE" => "Belgium",
        "CH" => "Switzerland",
        "AT" => "Austria",
        "SE" => "Sweden",
        "NO" => "Norway",
        "DK" => "Denmark",
        "FI" => "Finland",
        "PL" => "Poland",
        "RU" => "Russia",
        "UA" => "Ukraine",
        "TR" => "Turkey",
        "IL" => "Israel",
        "AE" => "United Arab Emirates",
        "SA" => "Saudi Arabia",
        "EG" => "Egypt",
        "GR" => "Greece",
        "CZ" => "Czechia",
        "HU" => "Hungary",
        "RO" => "Romania",
        "TH" => "Thailand",
        "VN" => "Vietnam",
        _ => return code.to_string(),
    };
    name.to_string()
}

/// Group flat `{id, name, locale, lang, country, countryName, langName,
/// gender}` voices into the `listTtsVoices` shape `{voices, languages,
/// byLang}` with an optional lang filter.
fn group_flat_voices(mut voices: Vec<Value>, lang_filter: Option<&str>) -> Value {
    if let Some(lang) = lang_filter.filter(|l| !l.is_empty()) {
        voices.retain(|v| v.get("lang").and_then(Value::as_str) == Some(lang));
    }
    let mut by_lang: Map<String, Value> = Map::new();
    for v in &voices {
        let key = v
            .get("lang")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let entry = by_lang.entry(key.clone()).or_insert_with(|| {
            json!({
                "code": key,
                "name": v.get("langName").and_then(Value::as_str).unwrap_or(&key),
                "voices": [],
            })
        });
        if let Some(list) = entry.get_mut("voices").and_then(Value::as_array_mut) {
            list.push(v.clone());
        }
    }
    let mut languages: Vec<Value> = by_lang.values().cloned().collect();
    languages.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.get("name").and_then(Value::as_str).unwrap_or_default())
    });
    json!({ "voices": voices, "languages": languages, "byLang": by_lang })
}

/// Cached edge-tts voice list: `(fetched_at, voices)`.
type EdgeTtsCache = std::sync::Mutex<Option<(std::time::Instant, Vec<Value>)>>;

static EDGE_TTS_VOICES_CACHE: std::sync::OnceLock<EdgeTtsCache> = std::sync::OnceLock::new();

fn edge_tts_cache() -> &'static EdgeTtsCache {
    EDGE_TTS_VOICES_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

async fn fetch_edge_tts_voices(client: &reqwest::Client) -> Result<Vec<Value>, String> {
    if let Ok(guard) = edge_tts_cache().lock() {
        if let Some((at, voices)) = guard.as_ref() {
            if at.elapsed() < std::time::Duration::from_secs(24 * 3600) {
                return Ok(voices.clone());
            }
        }
    }
    let url = "https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4";
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Edge TTS voice list fetch failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Edge TTS voice list HTTP {}", resp.status()));
    }
    let raw: Vec<Value> = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let voices: Vec<Value> = raw
        .iter()
        .map(|v| {
            let locale = v.get("Locale").and_then(Value::as_str).unwrap_or("");
            let mut parts = locale.splitn(2, '-');
            let lang = parts.next().unwrap_or("").to_string();
            let country = parts.next().unwrap_or("").to_string();
            let short = v.get("ShortName").and_then(Value::as_str).unwrap_or("");
            let friendly = v
                .get("FriendlyName")
                .and_then(Value::as_str)
                .unwrap_or(short)
                .replace("Microsoft ", "")
                .replace(" Online (Natural) - ", " (");
            json!({
                "id": short,
                "name": friendly,
                "locale": locale,
                "lang": lang,
                "country": country,
                "countryName": region_name(if country.is_empty() { &lang } else { &country }),
                "langName": lang_name(&lang),
                "gender": v.get("Gender").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    if let Ok(mut guard) = edge_tts_cache().lock() {
        *guard = Some((std::time::Instant::now(), voices.clone()));
    }
    Ok(voices)
}

#[derive(Deserialize)]
pub struct TtsVoicesQuery {
    pub provider: Option<String>,
    pub lang: Option<String>,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
}

/// GET /api/media-providers/tts/voices — generic `listTtsVoices` shape.
/// `?provider=edge-tts|local-device|elevenlabs|gemini` (default
/// `edge-tts`), `?lang=` filter, `?apiKey=` for elevenlabs. Unknown
/// provider → 400; elevenlabs without a key → 400; local-device lists
/// host voices (`local_device_voices`: macOS `say`, Windows SAPI,
/// Linux espeak-ng/espeak when installed, else empty).
pub async fn tts_voices_get(
    State(state): State<AppState>,
    Query(q): Query<TtsVoicesQuery>,
) -> Response {
    let provider = q.provider.as_deref().unwrap_or("edge-tts");
    let lang_filter = q.lang.as_deref();
    match provider {
        "edge-tts" => {
            let client = match http_client(15).await {
                Ok(c) => c,
                Err(r) => return r,
            };
            match fetch_edge_tts_voices(&client).await {
                Ok(voices) => Json(group_flat_voices(voices, lang_filter)).into_response(),
                Err(e) => internal_error(&e),
            }
        }
        "local-device" => {
            // Host voice enumeration spawns a subprocess
            // (say / PowerShell SAPI / espeak); keep it off the
            // async worker. Same voice JSON shape as edge-tts.
            let voices = tokio::task::spawn_blocking(
                openproxy_providers::precise_media::local_device_voices,
            )
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|v| {
                json!({
                    "id": v.id,
                    "name": v.name,
                    "locale": v.locale,
                    "lang": v.lang,
                    "country": v.country,
                    "countryName": region_name(if v.country.is_empty() {
                        &v.lang
                    } else {
                        &v.country
                    }),
                    "langName": lang_name(&v.lang),
                    "gender": v.gender,
                })
            })
            .collect();
            Json(group_flat_voices(voices, lang_filter)).into_response()
        }
        "elevenlabs" => {
            let key = q
                .api_key
                .clone()
                .or_else(|| active_connection_key(&state, "elevenlabs"));
            let Some(key) = key.filter(|k| !k.trim().is_empty()) else {
                return err(StatusCode::BAD_REQUEST, "ElevenLabs API key required");
            };
            match fetch_elevenlabs_voices(&key).await {
                Ok(v) => Json(v).into_response(),
                Err(r) => r,
            }
        }
        "gemini" => {
            let voices: Vec<Value> = openproxy_media::tts::gemini_voices()
                .iter()
                .map(|v| {
                    json!({
                        "id": v.voice_id,
                        "name": v.name,
                        "locale": "en",
                        "lang": "en",
                        "country": "",
                        "countryName": "",
                        "langName": "English",
                        "gender": v.gender,
                        "category": "prebuilt",
                    })
                })
                .collect();
            Json(group_flat_voices(voices, lang_filter)).into_response()
        }
        other => err(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{other}' does not support voice listing"),
        ),
    }
}

async fn fetch_elevenlabs_voices(key: &str) -> Result<Value, Response> {
    let client = http_client(15).await?;
    let resp = client
        .get("https://api.elevenlabs.io/v1/voices")
        .header("xi-api-key", key)
        .send()
        .await
        .map_err(|e| internal_error(&e.to_string()))?;
    if !resp.status().is_success() {
        return Err(err(
            StatusCode::BAD_GATEWAY,
            &format!("ElevenLabs API {}", resp.status()),
        ));
    }
    let data: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;
    let voices: Vec<Value> = data
        .get("voices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let by_lang = openproxy_media::voices::elevenlabs::group_voices(&voices, lang_name);
    let mut languages: Vec<Value> = by_lang.values().cloned().collect();
    languages.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.get("name").and_then(Value::as_str).unwrap_or_default())
    });
    Ok(json!({ "languages": languages, "byLang": by_lang }))
}

#[derive(Deserialize)]
pub struct TtsProviderVoicesQuery {
    pub lang: Option<String>,
}

/// GET /api/media-providers/tts/deepgram/voices — reads the first active
/// Deepgram connection key; 400 when none; upstream non-ok → 502.
pub async fn tts_deepgram_voices_get(
    State(state): State<AppState>,
    Query(q): Query<TtsProviderVoicesQuery>,
) -> Response {
    let Some(key) = active_connection_key(&state, "deepgram") else {
        return err(StatusCode::BAD_REQUEST, "No Deepgram connection found");
    };
    let client = match http_client(15).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let resp = match client
        .get("https://api.deepgram.com/v1/models")
        .header("Authorization", format!("Token {key}"))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return internal_error(&e.to_string()),
    };
    if !resp.status().is_success() {
        return err(
            StatusCode::BAD_GATEWAY,
            &format!("Deepgram API {}", resp.status()),
        );
    }
    let data: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => return internal_error(&e.to_string()),
    };
    let models = openproxy_media::voices::deepgram::tts_models(&data);
    let mut lang_names = Map::new();
    for m in &models {
        for code in openproxy_media::voices::deepgram::model_languages(m) {
            lang_names
                .entry(code.clone())
                .or_insert_with(|| Value::String(lang_name(&code)));
        }
    }
    let (languages, by_lang) =
        openproxy_media::voices::deepgram::group_voices(&models, &lang_names);
    Json(openproxy_media::voices::deepgram::shape_response(
        languages,
        by_lang,
        q.lang.as_deref(),
    ))
    .into_response()
}

/// GET /api/media-providers/tts/elevenlabs/voices — same grouping as the
/// generic elevenlabs path, key from the first active connection.
pub async fn tts_elevenlabs_voices_get(
    State(state): State<AppState>,
    Query(q): Query<TtsProviderVoicesQuery>,
) -> Response {
    let Some(key) = active_connection_key(&state, "elevenlabs") else {
        return err(StatusCode::BAD_REQUEST, "No ElevenLabs connection found");
    };
    match fetch_elevenlabs_voices(&key).await {
        Ok(v) => {
            let v = if let Some(lang) = q.lang.as_deref().filter(|l| !l.is_empty()) {
                let voices = v
                    .get("byLang")
                    .and_then(|b| b.get(lang))
                    .and_then(|e| e.get("voices"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                json!({ "voices": voices })
            } else {
                v
            };
            Json(v).into_response()
        }
        Err(r) => r,
    }
}

/// GET /api/media-providers/tts/inworld/voices — `GET
/// https://api.inworld.ai/tts/v1/voices`, `Authorization: Basic {key}`;
/// grouped by the `languages` array (default `["en"]`).
pub async fn tts_inworld_voices_get(
    State(state): State<AppState>,
    Query(q): Query<TtsProviderVoicesQuery>,
) -> Response {
    let Some(key) = active_connection_key(&state, "inworld") else {
        return err(StatusCode::BAD_REQUEST, "No Inworld connection found");
    };
    let client = match http_client(15).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let resp = match client
        .get("https://api.inworld.ai/tts/v1/voices")
        .header("Authorization", format!("Basic {key}"))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return internal_error(&e.to_string()),
    };
    if !resp.status().is_success() {
        return err(
            StatusCode::BAD_GATEWAY,
            &format!("Inworld API {}", resp.status()),
        );
    }
    let data: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => return internal_error(&e.to_string()),
    };
    let voices: Vec<Value> = data
        .get("voices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| data.as_array().cloned().unwrap_or_default());
    let mut by_lang: Map<String, Value> = Map::new();
    for v in &voices {
        let id = v
            .get("voiceId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            continue;
        }
        let name = v
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let gender = v
            .get("gender")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let langs: Vec<String> = v
            .get("languages")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .filter(|l: &Vec<String>| !l.is_empty())
            .unwrap_or_else(|| vec!["en".to_string()]);
        for code in langs {
            let entry = by_lang
                .entry(code.clone())
                .or_insert_with(|| json!({ "code": code, "name": lang_name(&code), "voices": [] }));
            if let Some(list) = entry.get_mut("voices").and_then(Value::as_array_mut) {
                if !list
                    .iter()
                    .any(|x| x.get("id").and_then(Value::as_str) == Some(id.as_str()))
                {
                    list.push(json!({
                        "id": id,
                        "name": name,
                        "gender": gender,
                        "lang": code,
                    }));
                }
            }
        }
    }
    let mut languages: Vec<Value> = by_lang.values().cloned().collect();
    languages.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.get("name").and_then(Value::as_str).unwrap_or_default())
    });
    let shaped =
        openproxy_media::voices::deepgram::shape_response(languages, by_lang, q.lang.as_deref());
    Json(shaped).into_response()
}

/// GET /api/media-providers/tts/minimax/voices — POST
/// `https://api.minimax.io/v1/get_voice` (or `minimaxi.com` for
/// minimax-cn), Bearer key, `{voice_type}` (default `"all"`).
pub async fn tts_minimax_voices_get(
    State(state): State<AppState>,
    Query(q): Query<TtsProviderVoicesQuery>,
) -> Response {
    let provider = "minimax";
    let Some(key) = active_connection_key(&state, provider) else {
        return err(StatusCode::BAD_REQUEST, "No minimax connection found");
    };
    let endpoint = openproxy_providers::minimax_tts_voices::endpoint_for(provider)
        .unwrap_or("https://api.minimax.io/v1/get_voice");
    let client = match http_client(15).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let resp = match client
        .post(endpoint)
        .header("Authorization", format!("Bearer {key}"))
        .json(&json!({ "voice_type": "all" }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return internal_error(&e.to_string()),
    };
    if !resp.status().is_success() {
        return err(
            StatusCode::BAD_GATEWAY,
            &format!("MiniMax API {}", resp.status()),
        );
    }
    let data: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => return internal_error(&e.to_string()),
    };
    if data
        .get("base_resp")
        .and_then(|b| b.get("status_code"))
        .and_then(Value::as_i64)
        .is_some_and(|c| c != 0)
    {
        return err(
            StatusCode::BAD_GATEWAY,
            &format!(
                "MiniMax API {}",
                data.get("base_resp")
                    .and_then(|b| b.get("status_msg"))
                    .and_then(Value::as_str)
                    .unwrap_or("error")
            ),
        );
    }
    let normalized = openproxy_providers::minimax_tts_voices::normalize_voices(&data);
    Json(openproxy_providers::minimax_tts_voices::shape_response(
        &normalized,
        q.lang.as_deref(),
    ))
    .into_response()
}

// ===========================================================================
// Headroom reverse proxy
// ===========================================================================

const DEFAULT_HEADROOM_URL: &str = "http://localhost:8787";

fn is_loopback_headroom_url(url: &str) -> bool {
    let Some((_scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let hostport = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(stripped) = hostport.strip_prefix('[') {
        stripped.split(']').next().unwrap_or(stripped)
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    };
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    match lower.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback() || v4.is_unspecified(),
        Ok(std::net::IpAddr::V6(v6)) => v6.is_loopback() || v6.is_unspecified(),
        Err(_) => lower == "::1",
    }
}

fn headroom_url_from_settings(settings: &Value) -> String {
    settings
        .get("headroomUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::env::var("HEADROOM_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_HEADROOM_URL.to_string())
        })
}

const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Enforcing CSP for third-party HTML served through the headroom
/// proxy (round 37; see `docs/headroom-isolation.md`). The proxied
/// dashboard is same-origin with the OpenProxy dashboard, so this
/// confines its network surface to the proxy subtree: `connect-src`
/// and `form-action` use a path-prefix source, so fetch/XHR/
/// EventSource/beacon and form posts can reach
/// `/api/headroom/proxy/*` (the rewritten stats/health/feed calls)
/// but not `/api/*` generally and not any external origin.
/// Subresources are same-origin/`data:`/`blob:` only, closing
/// img/script/font URL beacons. Inline script/style stay allowed
/// (the dashboard is a single-file page with inline code; the
/// fetch rewrites in `headroom_proxy` are the evidence).
///
/// This is confinement, not full isolation: while the embedding
/// iframe keeps `allow-same-origin` (required today so the
/// dashboard's fetches carry the auth cookie and pass CORS), a
/// framed script can still reach the parent DOM. The doc records
/// why opaque-origin/separate-origin isolation is deferred and
/// what it needs. Top-level navigation to the proxied dashboard
/// (the "Open Headroom Dashboard" link, no iframe sandbox) is
/// fully governed by this policy.
pub const HEADROOM_HTML_CSP: &str = "default-src 'none'; \
    script-src 'self' 'unsafe-inline'; \
    style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob:; \
    font-src 'self' data:; \
    media-src 'self' data: blob:; \
    connect-src /api/headroom/proxy/; \
    form-action /api/headroom/proxy/; \
    frame-src 'none'; \
    worker-src 'none'; \
    object-src 'none'; \
    base-uri 'none'; \
    frame-ancestors 'self'";

/// OpenProxy's own cookies, which must never be forwarded to the
/// headroom process: the dashboard JWT (`auth_token`), the OIDC
/// flow cookies, and the MiMo login session cookie. The browser
/// sends them to the proxy path because it is same-origin; the
/// guard consumes them here, headroom has no use for them, and
/// forwarding them would hand a third-party process a live
/// dashboard session (same rule as `xiaomi_mimo_routes`, which
/// never forwards the cookie header upstream). Other cookies
/// (e.g. headroom's own, if it ever sets one through some other
/// path) pass through unchanged.
const OPENPROXY_COOKIES: [&str; 5] = [
    "auth_token",
    "oidc_state",
    "oidc_nonce",
    "oidc_code_verifier",
    "9r_mimo_login",
];

/// Remove OpenProxy's own cookies from a `Cookie` header value.
/// Returns `None` when nothing remains (drop the header).
fn strip_openproxy_cookies(cookie_header: &str) -> Option<String> {
    let kept: Vec<&str> = cookie_header
        .split(';')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or_default().trim();
            !OPENPROXY_COOKIES.contains(&name)
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

fn is_html_content_type(content_type: &str) -> bool {
    content_type
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("text/html")
}

/// Isolation headers for a proxied headroom response. Mutates the
/// collected upstream headers in place:
///
/// - `Set-Cookie` is always dropped: a cookie set through the
///   proxy lands on the OpenProxy origin, so headroom (or a
///   compromised/external sidecar) could toss/overwrite
///   `auth_token` or fixate a session. Headroom's dashboard and
///   stats endpoints need no cookie on our origin.
/// - For HTML, our enforcing [`HEADROOM_HTML_CSP`] replaces any
///   upstream CSP (an upstream policy must not widen or remove
///   the confinement), the report-only slot is pinned to the
///   same policy so the edge middleware's first-party
///   report-only policy (designed for the Astro dashboard) is
///   not also applied to third-party markup, and
///   `X-Frame-Options: SAMEORIGIN` replaces any upstream value
///   (framing by the dashboard iframe stays allowed, external
///   framing does not).
fn apply_headroom_response_isolation(headers: &mut axum::http::HeaderMap, content_type: &str) {
    headers.remove(axum::http::header::SET_COOKIE);
    if is_html_content_type(content_type) {
        headers.insert(
            axum::http::header::CONTENT_SECURITY_POLICY,
            axum::http::HeaderValue::from_static(HEADROOM_HTML_CSP),
        );
        headers.insert(
            axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
            axum::http::HeaderValue::from_static(HEADROOM_HTML_CSP),
        );
        headers.insert(
            axum::http::header::X_FRAME_OPTIONS,
            axum::http::HeaderValue::from_static("SAMEORIGIN"),
        );
    }
}

/// Any-method reverse proxy for `/api/headroom/proxy/{*path}` — oracle
/// `headroom/proxy/[...path]/route.js`. Target base = settings.headroomUrl
/// (else HEADROOM_URL env, else `http://localhost:8787`); must be
/// http/https. Hop-by-hop headers are stripped; cookie/authorization are
/// stripped for non-loopback targets, OpenProxy's own cookies and
/// internal `x-9r-*` headers are never forwarded (see
/// [`strip_openproxy_cookies`]). Responses drop `Set-Cookie`, and
/// HTML responses carry the enforcing confinement policy
/// [`HEADROOM_HTML_CSP`] (see `docs/headroom-isolation.md`). For
/// the `dashboard` path with text/html,
/// `/stats|health|stats-history|transformations/feed` fetch
/// paths are rewritten to `/api/headroom/proxy...`.
pub async fn headroom_proxy(
    State(state): State<AppState>,
    Path(path): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    req: axum::http::Request<axum::body::Body>,
) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let base = headroom_url_from_settings(&settings);
    let base = base.trim_end_matches('/');
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return internal_error("Headroom URL must be http(s)");
    }
    let mut target = format!("{base}/{path}");
    if !query.is_empty() {
        let qs: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode_component(k), url_encode_component(v)))
            .collect();
        target.push('?');
        target.push_str(&qs.join("&"));
    }
    let method = req.method().clone();
    let body =
        match axum::body::to_bytes(req.into_body(), crate::guard::max_client_body_bytes()).await {
            Ok(b) => b,
            Err(e) => return internal_error(&e.to_string()),
        };
    let client = match http_client(30).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let loopback = is_loopback_headroom_url(base);
    let mut rb = client.request(method.clone(), &target);
    for (name, value) in headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        // HOP_BY_HOP is &[&str], so contains() needs &&str here;
        // clippy::needless_borrow is a false positive on this line.
        #[allow(clippy::needless_borrow)]
        if HOP_BY_HOP.contains(&lower.as_str()) || lower == "host" {
            continue;
        }
        if !loopback && (lower == "cookie" || lower == "authorization") {
            continue;
        }
        // Internal OpenProxy headers (CLI token, proxy peer
        // stamps) are for our guard, never for headroom.
        if lower.starts_with("x-9r-") {
            continue;
        }
        if lower == "cookie" {
            // The guard already consumed the dashboard session;
            // do not hand the JWT (or OIDC/MiMo flow cookies) to
            // the headroom process. Non-OpenProxy cookies pass.
            match value.to_str().ok().and_then(strip_openproxy_cookies) {
                Some(filtered) => rb = rb.header(name, filtered),
                None => continue,
            }
            continue;
        }
        rb = rb.header(name, value);
    }
    if !body.is_empty() {
        rb = rb.body(body.to_vec());
    }
    let upstream = match rb.send().await {
        Ok(r) => r,
        Err(e) => return internal_error(&e.to_string()),
    };
    let status = upstream.status();
    let mut resp_headers = axum::http::HeaderMap::new();
    let content_type = upstream
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    for (name, value) in upstream.headers().iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lower.as_str()) {
            continue;
        }
        resp_headers.append(name, value.clone());
    }
    apply_headroom_response_isolation(&mut resp_headers, &content_type);
    let bytes = match read_body_capped(upstream, MAX_UPSTREAM_MEDIA_BYTES).await {
        Ok(b) => b,
        Err(e) => return internal_error(&e.to_string()),
    };
    let mut body_bytes = bytes.to_vec();
    if path == "dashboard" && content_type.contains("text/html") {
        let text = String::from_utf8_lossy(&body_bytes).into_owned();
        let rewritten = text
            .replace("fetch('/stats", "fetch('/api/headroom/proxy/stats")
            .replace("fetch(\"/stats", "fetch(\"/api/headroom/proxy/stats")
            .replace("fetch('/health", "fetch('/api/headroom/proxy/health")
            .replace("fetch(\"/health", "fetch(\"/api/headroom/proxy/health")
            .replace(
                "fetch('/stats-history",
                "fetch('/api/headroom/proxy/stats-history",
            )
            .replace(
                "fetch(\"/stats-history",
                "fetch(\"/api/headroom/proxy/stats-history",
            )
            .replace(
                "fetch('/transformations/feed",
                "fetch('/api/headroom/proxy/transformations/feed",
            )
            .replace(
                "fetch(\"/transformations/feed",
                "fetch(\"/api/headroom/proxy/transformations/feed",
            );
        body_bytes = rewritten.into_bytes();
    }
    let mut resp = Response::builder()
        .status(status)
        .body(axum::body::Body::from(body_bytes))
        .unwrap_or_else(|_| Response::new(axum::body::Body::empty()));
    *resp.headers_mut() = resp_headers;
    resp
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ===========================================================================
// Translator console-log SSE stream
// ===========================================================================

/// GET /api/translator/console-logs/stream — oracle sends buffered logs as
/// `data: {"type":"init","logs":[...]}` on connect, then `line`/`lines`/
/// `clear` events, with `: ping` keepalive every 25s. This server has no
/// log capture, so the init frame carries `logs: []` and the stream stays
/// open with keepalive only.
pub async fn translator_console_logs_stream_get() -> Response {
    let init = Event::default().data(r#"{"type":"init","logs":[]}"#);
    let stream = stream::once(async move { Ok::<_, std::convert::Infallible>(init) })
        .chain(stream::pending::<Result<Event, std::convert::Infallible>>());
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(25))
            .text(": ping"),
    );
    let mut resp = sse.into_response();
    resp.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-accel-buffering"),
        axum::http::HeaderValue::from_static("no"),
    );
    resp
}

// ---------------------------------------------------------------------------
// POST /api/providers/{id}/test-models — oracle
// `providers/[id]/test-models/route.js`: id is a connection id, used
// only to resolve provider + model list; each model is pinged by kind
// (warm-up first model serially to trigger token refresh, the rest in
// parallel) through the same in-process ping as POST /api/models/test
// (oracle `pingModelByKind`, models_extra_routes::model_test_post).
// ---------------------------------------------------------------------------

fn test_model_kind(alias: &str, model: &Value) -> String {
    if let Some(kind) = model
        .get("kind")
        .or_else(|| model.get("type"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return kind.to_string();
    }
    let id = model.get("id").and_then(Value::as_str).unwrap_or("");
    // Static catalog rows are id-only; recover the registry kind the
    // same way /v1/models does, else the unknown-id heuristic.
    crate::v1_models_subroutes::registry_first_kind(alias, id).unwrap_or_else(|| {
        openproxy_gateway::v1_models::infer_kind_from_unknown_model_id(id).to_string()
    })
}

async fn ping_one_model(state: AppState, alias: &str, model: &Value) -> Value {
    let model_id = model
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let name = model
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&model_id)
        .to_string();
    let kind = test_model_kind(alias, model);
    let resp = crate::models_extra_routes::model_test_post(
        State(state),
        Json(json!({"model": format!("{alias}/{model_id}"), "kind": kind})),
    )
    .await;
    let bytes = axum::body::to_bytes(resp.into_body(), MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    let ping: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let mut out = Map::new();
    out.insert("modelId".into(), json!(model_id));
    out.insert("name".into(), json!(name));
    if let Some(obj) = ping.as_object() {
        for (k, v) in obj {
            out.insert(k.clone(), v.clone());
        }
    } else {
        out.insert("ok".into(), json!(false));
        out.insert("error".into(), json!("Test failed"));
    }
    Value::Object(out)
}

pub async fn provider_test_models_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let conn = match state.store.get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Test failed"),
    };
    let provider_id = conn
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let alias = openproxy_providers::handler_seam::provider_alias(&provider_id);
    let mut models = openproxy_providers::handler_seam::static_models(&alias);
    if models.is_empty() && alias != provider_id {
        models = openproxy_providers::handler_seam::static_models(&provider_id);
    }
    // Compatible providers: live model list (oracle fetches its own
    // /api/providers/{id}/models; here the handler runs in-process).
    let is_compatible = openproxy_core::constants::is_openai_compatible_provider(&provider_id)
        || openproxy_core::constants::is_anthropic_compatible_provider(&provider_id);
    if is_compatible && models.is_empty() {
        let resp = crate::provider_extras_routes::provider_models_get(
            State(state.clone()),
            Path(id.clone()),
        )
        .await;
        if resp.status().is_success() {
            let bytes = axum::body::to_bytes(resp.into_body(), MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_default();
            if let Ok(data) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(list) = data.get("models").and_then(Value::as_array) {
                    models = list
                        .iter()
                        .filter_map(|m| {
                            let mid = m
                                .get("id")
                                .and_then(Value::as_str)
                                .or_else(|| m.get("name").and_then(Value::as_str))?;
                            let name = m.get("name").and_then(Value::as_str).unwrap_or(mid);
                            Some(json!({"id": mid, "name": name}))
                        })
                        .collect();
                }
            }
        }
    }
    if models.is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "No models configured for this provider",
        );
    }
    // Warm up with the first model (token-refresh race), rest parallel.
    let (first, rest) = models.split_first().expect("non-empty checked above");
    let mut results = vec![ping_one_model(state.clone(), &alias, first).await];
    if !rest.is_empty() {
        let alias_ref = &alias;
        let state_ref = &state;
        let rest_results = futures_util::future::join_all(
            rest.iter()
                .map(|m| ping_one_model(state_ref.clone(), alias_ref, m)),
        )
        .await;
        results.extend(rest_results);
    }
    Json(json!({
        "provider": provider_id,
        "connectionId": id,
        "results": results,
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// Rewrite aliases — oracle `next.config.mjs:118-156` rewrites plus
// `api/v1/route.js` (GET /v1 re-exports the models route):
//   /v1            -> /v1/models
//   /v1/v1         -> /v1/models
//   /v1/v1/:path*  -> /v1/:path*
//   /codex/:path*  -> /v1/responses
//   /responses     -> /v1/responses
//   /systemone     -> /v1/systemone
// (/v1beta bare rewrites to /api/v1beta, which has no oracle route
// file — only models/ — so it 404s in the oracle and is not aliased.)
// The handler dispatches to the canonical handlers directly; the
// guard has already run on the alias path, and /systemone (not a
// guard prefix) gets the public-LLM check inside the handler.
// ---------------------------------------------------------------------------

/// Canonical target for an alias path, or `None` when not an alias.
pub fn rewrite_alias_path(path: &str) -> Option<String> {
    match path {
        "/v1" | "/v1/v1" => Some("/v1/models".to_string()),
        "/responses" => Some("/v1/responses".to_string()),
        "/systemone" => Some("/v1/systemone".to_string()),
        _ => {
            if let Some(rest) = path.strip_prefix("/v1/v1/") {
                if rest.is_empty() {
                    Some("/v1/models".to_string())
                } else {
                    Some(format!("/v1/{rest}"))
                }
            } else if path.starts_with("/codex/") {
                Some("/v1/responses".to_string())
            } else {
                None
            }
        }
    }
}

/// Any-method handler for the alias routes above. Dispatches to the
/// canonical `/v1/*` handlers directly (same functions lib.rs
/// registers), so alias and canonical spellings cannot drift in
/// behavior. The dashboard guard has already run on the alias path
/// (`/v1…`, `/codex…`, `/responses` are public-LLM prefixes);
/// `/systemone` is not a guard prefix in the oracle either, so this
/// handler applies the public-LLM check itself for that spelling.
pub async fn v1_alias_dispatch(
    State(state): State<AppState>,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    req: axum::extract::Request,
) -> Response {
    let path = req.uri().path().to_string();
    let Some(target) = rewrite_alias_path(&path) else {
        return err(StatusCode::NOT_FOUND, "not found");
    };
    let method = req.method().clone();
    let headers = req.headers().clone();
    let query = req.uri().query().unwrap_or("").to_string();
    let uri: axum::http::Uri = format!(
        "{target}{}",
        if query.is_empty() {
            String::new()
        } else {
            format!("?{query}")
        }
    )
    .parse()
    .unwrap_or_else(|_| axum::http::Uri::from_static("/"));

    if path == "/systemone" && method != axum::http::Method::OPTIONS {
        // Mirror guard step 3 for the canonical /v1/systemone
        // (OPTIONS preflight exempt there, so exempt here too):
        // local passes; remote needs a valid API key. Locality is
        // derived from the guard-stamped `x-9r-real-ip` (unproven
        // inbound real-ip/via-proxy are stripped and re-stamped
        // from the socket peer; a surviving `x-9r-via-proxy` means
        // a proven proxy hop, which the oracle `isLocalRequest`
        // still counts as non-local), like
        // `provider_extras_routes::request_is_local`. The peer /
        // loopback fallbacks cover bare-router oneshot tests where
        // no guard ran to stamp the header.
        let peer_ip = peer
            .as_ref()
            .map(|e| e.0 .0.ip().to_string())
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let stamped_ip = headers
            .get("x-9r-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .unwrap_or(peer_ip);
        let is_local = openproxy_core::lib_auth::is_local_request(
            headers.contains_key("x-9r-via-proxy"),
            true, // stamped IP / socket peer is the trusted source
            Some(&stamped_ip),
            headers.get("host").and_then(|v| v.to_str().ok()),
            headers.get("origin").and_then(|v| v.to_str().ok()),
        );
        if !is_local {
            let query_key = crate::key_access::query_key_owned(&uri);
            let api_key = openproxy_core::lib_auth::extract_api_key(
                headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok()),
                headers.get("x-api-key").and_then(|v| v.to_str().ok()),
                headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()),
                query_key.as_deref(),
            );
            let ok = api_key
                .as_deref()
                .is_some_and(|k| state.store.validate_api_key(k).unwrap_or(false));
            if !ok {
                return err(
                    StatusCode::UNAUTHORIZED,
                    "API key required for remote API access",
                );
            }
        }
    }

    use axum::http::Method;
    // OPTIONS spellings registered for the canonical routes.
    if method == Method::OPTIONS {
        return match target.as_str() {
            "/v1/models" | "/v1/models/info" => {
                crate::v1_models_subroutes::v1_models_subroute_options().await
            }
            t if t.starts_with("/v1/models/") => {
                crate::v1_models_subroutes::v1_models_subroute_options().await
            }
            "/v1/chat/completions" => {
                crate::v1_options(
                    openproxy_http_api::v1::options_chat(),
                    openproxy_http_api::v1::cors_headers_chat(),
                )
                .await
            }
            "/v1/responses" => {
                crate::v1_options(
                    openproxy_http_api::v1::options_responses(),
                    openproxy_http_api::v1::cors_headers_responses(),
                )
                .await
            }
            "/v1/search" => crate::v1_extra_routes::search_options().await,
            "/v1/web/fetch" => crate::v1_extra_routes::web_fetch_options().await,
            "/v1/messages" => crate::v1_extra_routes::messages_options().await,
            "/v1/messages/count_tokens" => crate::v1_extra_routes::count_tokens_options().await,
            "/v1/audio/voices" => crate::v1_extra_routes::audio_voices_options().await,
            "/v1/api/chat" => crate::v1_extra_routes::api_chat_options().await,
            "/v1/responses/compact" => crate::v1_extra_routes::responses_compact_options().await,
            // Canonical routes whose OPTIONS answer is the bare
            // CORS shape (see `crate::v1_cors_options`).
            "/v1/embeddings"
            | "/v1/audio/speech"
            | "/v1/audio/transcriptions"
            | "/v1/images/generations"
            | "/v1/systemone"
            | "/v1/videos/generations"
            | "/v1/videos/edits"
            | "/v1/videos/extensions" => crate::v1_cors_options("POST, OPTIONS").await,
            t if t.starts_with("/v1/videos/") => crate::v1_cors_options("GET, OPTIONS").await,
            _ => err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
        };
    }

    // Request-body handlers that take the raw request.
    if method == Method::POST && target == "/v1/audio/transcriptions" {
        let (mut parts, body) = req.into_parts();
        parts.uri = uri;
        return crate::v1_audio_transcriptions_post(
            State(state),
            axum::http::Request::from_parts(parts, body),
        )
        .await;
    }
    if method == Method::POST && target == "/v1/messages/count_tokens" {
        let (mut parts, body) = req.into_parts();
        parts.uri = uri;
        return crate::v1_extra_routes::count_tokens_post(axum::http::Request::from_parts(
            parts, body,
        ))
        .await;
    }
    if method == Method::POST
        && matches!(
            target.as_str(),
            "/v1/videos/generations" | "/v1/videos/edits" | "/v1/videos/extensions"
        )
    {
        let action = target.rsplit('/').next().unwrap_or("").to_string();
        let (mut parts, body) = req.into_parts();
        parts.uri = uri;
        return crate::v1_video_create_handler(
            state,
            action,
            axum::http::Request::from_parts(parts, body),
        )
        .await;
    }
    if method == Method::GET && target.starts_with("/v1/videos/") {
        let id = target["/v1/videos/".len()..].to_string();
        let (mut parts, body) = req.into_parts();
        parts.uri = uri;
        return crate::v1_video_get_handler(
            State(state),
            Path(id),
            axum::http::Request::from_parts(parts, body),
        )
        .await;
    }

    if method == Method::GET {
        return match target.as_str() {
            "/v1/models" => crate::v1_models_get(State(state), headers, uri).await,
            "/v1/models/info" => {
                let q: crate::v1_models_subroutes::ModelsInfoQuery = serde_urlencoded_parse(&query);
                crate::v1_models_subroutes::v1_models_info_get(Query(q)).await
            }
            "/v1/audio/voices" => {
                let q: HashMap<String, String> = query
                    .split('&')
                    .filter_map(|pair| pair.split_once('='))
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();
                crate::v1_extra_routes::audio_voices_get(State(state), Query(q)).await
            }
            t if t.starts_with("/v1/models/") => {
                let rest = t["/v1/models/".len()..].to_string();
                crate::v1_models_subroutes::v1_models_catchall_get(
                    State(state),
                    headers,
                    uri,
                    Path(rest),
                )
                .await
            }
            _ => err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
        };
    }

    if method != Method::POST {
        return err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let bytes =
        match axum::body::to_bytes(req.into_body(), crate::guard::max_client_body_bytes()).await {
            Ok(b) => b,
            Err(_) => return err(StatusCode::BAD_REQUEST, "invalid request body"),
        };
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            // Axum's Json extractor rejects malformed JSON before the
            // canonical handler runs; mirror with a 400.
            return err(StatusCode::BAD_REQUEST, "invalid JSON body");
        }
    };
    match target.as_str() {
        "/v1/chat/completions" => crate::v1_post_chat(State(state), headers, uri, Json(body)).await,
        "/v1/responses" => crate::v1_post_responses(State(state), headers, uri, Json(body)).await,
        "/v1/embeddings" => crate::v1_embeddings_post(State(state), headers, uri, Json(body)).await,
        "/v1/audio/speech" => {
            crate::v1_audio_speech_post(State(state), headers, uri, Json(body)).await
        }
        "/v1/images/generations" => {
            crate::v1_images_generations_post(State(state), headers, uri, Json(body)).await
        }
        "/v1/systemone" => crate::v1_systemone_post(State(state), headers, uri, Json(body)).await,
        "/v1/search" => {
            crate::v1_extra_routes::search_post(State(state), headers, uri, Json(body)).await
        }
        "/v1/web/fetch" => {
            crate::v1_extra_routes::web_fetch_post(State(state), headers, uri, Json(body)).await
        }
        "/v1/messages" => {
            crate::v1_extra_routes::messages_post(State(state), headers, uri, Json(body)).await
        }
        "/v1/responses/compact" => {
            crate::v1_extra_routes::responses_compact_post(State(state), headers, uri, Json(body))
                .await
        }
        "/v1/api/chat" => {
            crate::v1_extra_routes::api_chat_post(State(state), headers, uri, Json(body)).await
        }
        _ => err(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Minimal query parse for ModelsInfoQuery (only `id` is read).
fn serde_urlencoded_parse(query: &str) -> crate::v1_models_subroutes::ModelsInfoQuery {
    let id = query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "id").then(|| v.replace("%2F", "/").replace("%2f", "/").replace('+', " "))
    });
    let kind = query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "kind").then(|| v.to_string())
    });
    crate::v1_models_subroutes::ModelsInfoQuery { id, kind }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_cookie_filter_drops_openproxy_cookies_only() {
        // Dashboard JWT + flow cookies never reach headroom;
        // unrelated cookies pass through untouched.
        assert_eq!(
            strip_openproxy_cookies(
                "auth_token=jwt; headroom_pref=dark; oidc_state=s; \
                 oidc_nonce=n; oidc_code_verifier=v; 9r_mimo_login=m; locale=en"
            )
            .as_deref(),
            Some("headroom_pref=dark; locale=en")
        );
        // Nothing left -> header dropped entirely.
        assert_eq!(strip_openproxy_cookies("auth_token=jwt"), None);
        assert_eq!(strip_openproxy_cookies(""), None);
        // Name match is exact: a cookie merely containing the
        // name as a substring is not OpenProxy's.
        assert_eq!(
            strip_openproxy_cookies("xauth_token=keep; auth_token2=keep2").as_deref(),
            Some("xauth_token=keep; auth_token2=keep2")
        );
    }

    #[test]
    fn headroom_html_csp_confines_network_to_proxy_subtree() {
        let directives: std::collections::HashMap<&str, Vec<&str>> = HEADROOM_HTML_CSP
            .split(';')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| {
                let mut parts = d.split_whitespace();
                (parts.next().unwrap(), parts.collect())
            })
            .collect();
        // The dashboard's rewritten stats/health/feed fetches
        // stay reachable; /api/* generally and external origins
        // do not (path-prefix source, no 'self'/https: widening).
        assert_eq!(directives["connect-src"], ["/api/headroom/proxy/"]);
        assert_eq!(directives["form-action"], ["/api/headroom/proxy/"]);
        assert_eq!(directives["default-src"], ["'none'"]);
        assert_eq!(directives["object-src"], ["'none'"]);
        assert_eq!(directives["base-uri"], ["'none'"]);
        assert_eq!(directives["frame-src"], ["'none'"]);
        assert_eq!(directives["worker-src"], ["'none'"]);
        assert_eq!(directives["frame-ancestors"], ["'self'"]);
        // Single-file dashboard: inline script/style must keep
        // working, but no external script/style/img/font loads
        // (URL beacons) and no eval.
        assert_eq!(directives["script-src"], ["'self'", "'unsafe-inline'"]);
        assert_eq!(directives["style-src"], ["'self'", "'unsafe-inline'"]);
        assert!(!HEADROOM_HTML_CSP.contains("https:"));
        assert!(!HEADROOM_HTML_CSP.contains("'unsafe-eval'"));
        // No sandbox directive: opaque origin would break the
        // dashboard's authenticated fetches today (see
        // docs/headroom-isolation.md for the deferred design).
        assert!(!directives.contains_key("sandbox"));
    }

    #[test]
    fn headroom_response_isolation_strips_cookies_and_pins_html_headers() {
        use axum::http::{HeaderMap, HeaderValue};
        let mut headers = HeaderMap::new();
        headers.append(
            axum::http::header::SET_COOKIE,
            HeaderValue::from_static("auth_token=tossed; Path=/"),
        );
        headers.append(
            axum::http::header::SET_COOKIE,
            HeaderValue::from_static("other=1; Path=/"),
        );
        headers.insert(
            axum::http::header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src *"),
        );
        headers.insert(
            axum::http::header::X_FRAME_OPTIONS,
            HeaderValue::from_static("ALLOWALL"),
        );
        apply_headroom_response_isolation(&mut headers, "text/html; charset=utf-8");
        // Cookie tossing onto the OpenProxy origin is closed.
        assert!(headers.get(axum::http::header::SET_COOKIE).is_none());
        // Upstream CSP/XFO cannot widen the confinement.
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some(HEADROOM_HTML_CSP)
        );
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
                .and_then(|v| v.to_str().ok()),
            Some(HEADROOM_HTML_CSP)
        );
        assert_eq!(
            headers
                .get(axum::http::header::X_FRAME_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("SAMEORIGIN")
        );

        // Non-HTML (stats JSON): cookies still dropped, but no
        // CSP is invented for a JSON response.
        let mut headers = HeaderMap::new();
        headers.append(
            axum::http::header::SET_COOKIE,
            HeaderValue::from_static("auth_token=tossed; Path=/"),
        );
        apply_headroom_response_isolation(&mut headers, "application/json");
        assert!(headers.get(axum::http::header::SET_COOKIE).is_none());
        assert!(headers
            .get(axum::http::header::CONTENT_SECURITY_POLICY)
            .is_none());
    }

    #[test]
    fn lang_name_known_and_fallback() {
        assert_eq!(lang_name("en"), "English");
        assert_eq!(lang_name("en-US"), "English");
        assert_eq!(lang_name("xx"), "xx");
    }

    #[test]
    fn region_name_known_and_fallback() {
        assert_eq!(region_name("US"), "United States");
        assert_eq!(region_name("ZZ"), "ZZ");
    }

    #[test]
    fn group_flat_voices_filters_and_groups() {
        let voices = vec![
            json!({"id": "a", "name": "A", "locale": "en-US", "lang": "en", "country": "US", "countryName": "United States", "langName": "English", "gender": "Female"}),
            json!({"id": "b", "name": "B", "locale": "es-ES", "lang": "es", "country": "ES", "countryName": "Spain", "langName": "Spanish", "gender": "Male"}),
        ];
        let grouped = group_flat_voices(voices, None);
        assert_eq!(
            grouped
                .get("voices")
                .and_then(Value::as_array)
                .map(|a| a.len()),
            Some(2)
        );
        assert_eq!(
            grouped
                .get("languages")
                .and_then(Value::as_array)
                .map(|a| a.len()),
            Some(2)
        );
        let filtered = group_flat_voices(
            vec![json!({"id": "a", "lang": "en", "langName": "English"})],
            Some("es"),
        );
        assert_eq!(
            filtered
                .get("voices")
                .and_then(Value::as_array)
                .map(|a| a.len()),
            Some(0)
        );
    }

    #[test]
    fn headroom_url_defaults() {
        let settings = json!({});
        let url = headroom_url_from_settings(&settings);
        assert!(url == "http://localhost:8787" || url.starts_with("http"));
    }

    #[test]
    fn is_loopback_headroom_url_cases() {
        assert!(is_loopback_headroom_url("http://localhost:8787"));
        assert!(is_loopback_headroom_url("http://127.0.0.1:8787"));
        assert!(!is_loopback_headroom_url("https://example.com"));
    }

    struct FakeQuota {
        quotas: Value,
        ping_ok: bool,
        pings: std::sync::Mutex<Vec<String>>,
    }
    impl QuotaTransport for FakeQuota {
        async fn get_usage(&self, _provider: &str, _conn: &Value) -> Value {
            self.quotas.clone()
        }
        async fn send_ping(&self, provider: &str, _conn: &Value) -> bool {
            self.pings.lock().unwrap().push(provider.to_string());
            self.ping_ok
        }
    }

    fn quota_test_state(tag: &str) -> (AppState, String) {
        let td = std::env::temp_dir().join(format!("op-quota-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let store = std::sync::Arc::new(
            openproxy_db::sqlite_store::SqliteStore::open(&td.join("t.db")).unwrap(),
        );
        let conn = store
            .create_provider_connection(&json!({
                "provider": "claude", "authType": "oauth", "name": "c1",
                "accessToken": "tok", "isActive": true,
            }))
            .unwrap();
        let id = conn.get("id").and_then(Value::as_str).unwrap().to_string();
        store
            .update_settings(&json!({
                "claudeAutoPing": {"connections": {id.clone(): true}},
            }))
            .unwrap();
        (
            AppState {
                store,
                data_dir: Some(td),
            },
            id,
        )
    }

    #[tokio::test]
    async fn quota_tick_pings_after_reset_and_persists() {
        let (state, id) = quota_test_state("reset");
        let now = 1_800_000_000_000i64;
        let fake = FakeQuota {
            quotas: json!({"session (5h)": {
                "used": 0, "total": 100, "remaining": 100,
                "resetAt": iso_from_ms(now - 60_000),
            }}),
            ping_ok: true,
            pings: std::sync::Mutex::new(Vec::new()),
        };
        let summary = quota_tick_with_transport(&state, &fake, now).await;
        assert_eq!(summary["warmPing"], "wired");
        assert_eq!(summary["ticked"].as_array().unwrap().len(), 1, "{summary}");
        assert_eq!(fake.pings.lock().unwrap().as_slice(), ["claude"]);
        let conn = state
            .store
            .get_provider_connection_by_id(&id)
            .unwrap()
            .unwrap();
        assert!(conn.get("lastPingAt").is_some(), "{conn}");
        assert!(conn.get("lastPingedResetKey").is_some(), "{conn}");
        // Second tick same reset: already pinged for this reset key.
        let summary2 = quota_tick_with_transport(&state, &fake, now + 60_000).await;
        assert_eq!(
            summary2["ticked"].as_array().unwrap().len(),
            0,
            "{summary2}"
        );
    }

    #[tokio::test]
    async fn quota_tick_skips_before_reset_and_when_exhausted() {
        let (state, _id) = quota_test_state("early");
        let now = 1_800_000_000_000i64;
        let fake = FakeQuota {
            quotas: json!({"session (5h)": {
                "used": 50, "total": 100, "remaining": 50,
                "resetAt": iso_from_ms(now + 3_600_000),
            }}),
            ping_ok: true,
            pings: std::sync::Mutex::new(Vec::new()),
        };
        let summary = quota_tick_with_transport(&state, &fake, now).await;
        assert_eq!(summary["ticked"].as_array().unwrap().len(), 0);
        assert!(fake.pings.lock().unwrap().is_empty());
    }

    #[test]
    fn quota_usage_parsers_and_ping_bodies() {
        let q = parse_claude_quota_usage(&json!({
            "five_hour": {"utilization": 25.0, "resets_at": "2026-12-12T10:00:00Z"},
        }));
        assert_eq!(q["session (5h)"]["remaining"], 75.0);
        let q = parse_codex_quota_usage(&json!({
            "rate_limit": {"primary_window": {"used_percent": 10, "reset_at": 1800000000}},
        }));
        assert_eq!(q["session"]["used"], 10.0);
        assert_eq!(quota_ping_body("claude")["max_tokens"], 1);
        assert_eq!(quota_ping_body("codex")["stream"], true);
        assert_eq!(quota_ping_body("codex")["model"], "gpt-5.6-terra");
    }

    #[test]
    fn schedule_due_slot_utc() {
        let sched = normalize_schedule(&json!({
            "enabled": true, "anchor": "09:30", "timezone": "UTC",
            "windowHours": 5, "slotsPerDay": 3,
        }))
        .unwrap();
        // 2026-12-12T14:35:00Z is within grace of the 14:30 slot.
        let now = crate::usage_routes::parse_iso_ms("2026-12-12T14:35:00Z").unwrap();
        let (key, _at) = due_slot(&sched, now).unwrap();
        assert_eq!(key, "2026-12-12#1");
        let early = crate::usage_routes::parse_iso_ms("2026-12-12T08:00:00Z").unwrap();
        assert!(due_slot(&sched, early).is_none());
    }

    #[test]
    fn schedule_due_slot_iana_timezone() {
        // D3: IANA names resolve via TZif (embedded tzdb fallback
        // on hosts without zoneinfo, e.g. Windows), not UTC fallback.
        // Asia/Ho_Chi_Minh is UTC+7 year-round: anchor 09:30 local =
        // 02:30Z, slot #1 at 14:30 local = 07:30Z.
        let sched = normalize_schedule(&json!({
            "enabled": true, "anchor": "09:30", "timezone": "Asia/Ho_Chi_Minh",
            "windowHours": 5, "slotsPerDay": 3,
        }))
        .unwrap();
        let now = crate::usage_routes::parse_iso_ms("2026-12-12T07:35:00Z").unwrap();
        let (key, _at) = due_slot(&sched, now).expect("due in IANA tz");
        assert_eq!(key, "2026-12-12#1");
    }

    fn test_mitm_config(router_base: String) -> MitmProxyConfig {
        let mut aliases = std::collections::HashMap::new();
        let mut copilot = serde_json::Map::new();
        copilot.insert("gpt-5".into(), json!("provider/gpt-5"));
        aliases.insert("copilot".to_string(), copilot);
        MitmProxyConfig {
            router_base,
            api_key: "sk-test".into(),
            aliases,
            ca_cert_pem: String::new(),
            ca_key_pem: String::new(),
        }
    }

    async fn run_mitm_request(config: MitmProxyConfig, raw: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, server) = tokio::io::duplex(65536);
        let handle = tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
            let _ = handle_mitm_connection(server, &config, Some(deadline)).await;
        });
        client.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        // Handler closes by dropping its half after responding.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client.read_to_end(&mut out),
        )
        .await;
        let _ = handle.await;
        String::from_utf8_lossy(&out).to_string()
    }

    #[tokio::test]
    async fn mitm_health_and_cursor_501() {
        let config = test_mitm_config("http://127.0.0.1:1".into());
        let out = run_mitm_request(
            config.clone(),
            "GET /_mitm_health HTTP/1.1\r\nHost: api2.cursor.sh\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        assert!(out.contains("200"), "{out}");
        assert!(out.contains("\"ok\":true"), "{out}");
        let out = run_mitm_request(
            config,
            "POST /RunSSE HTTP/1.1\r\nHost: api2.cursor.sh\r\nContent-Length: 2\r\n\r\n{}",
        )
        .await;
        assert!(out.contains("501"), "{out}");
        assert!(out.contains("not_implemented"), "{out}");
    }

    #[tokio::test]
    async fn mitm_intercept_swaps_model_and_forwards_to_router() {
        // Mock router capturing the forwarded request.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
                let body = r#"{"id":"chatcmpl-1","choices":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let config = test_mitm_config(format!("http://127.0.0.1:{port}"));
        let body = r#"{"model":"gpt-5","messages":[{"role":"user","content":"hi"}]}"#;
        let raw = format!(
            "POST /chat/completions HTTP/1.1\r\nHost: api.individual.githubcopilot.com\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let out = run_mitm_request(config, &raw).await;
        assert!(out.contains("200"), "{out}");
        assert!(out.contains("chatcmpl-1"), "{out}");
        let forwarded = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(
            forwarded.contains("POST /v1/chat/completions"),
            "{forwarded}"
        );
        assert!(forwarded.contains("provider/gpt-5"), "{forwarded}");
        assert!(
            forwarded
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-test"),
            "{forwarded}"
        );
    }
    #[tokio::test]
    async fn mitm_slowloris_head_is_cut() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let config = test_mitm_config("http://127.0.0.1:1".into());
        let (mut client, server) = tokio::io::duplex(65536);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(300);
        let handle =
            tokio::spawn(
                async move { handle_mitm_connection(server, &config, Some(deadline)).await },
            );
        // Partial head, dribbled, never terminated.
        client
            .write_all(b"GET /_mitm_health HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _ = client.write_all(b"X-Dribble: 1\r\n").await;
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), handle)
            .await
            .expect("slowloris head not cut")
            .unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert_eq!(result.unwrap_err(), "request head timeout");
        // Nothing was served on the cut connection.
        let mut out = Vec::new();
        let _ = client.read_to_end(&mut out).await;
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
    }

    #[tokio::test]
    async fn mitm_slow_body_after_head_is_not_cut() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // The head deadline must not become a body/stream timeout:
        // head arrives instantly, body dribbles past the budget.
        let config = test_mitm_config("http://127.0.0.1:1".into());
        let (mut client, server) = tokio::io::duplex(65536);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(300);
        let handle = tokio::spawn(async move {
            let _ = handle_mitm_connection(server, &config, Some(deadline)).await;
        });
        client
            .write_all(b"POST /_mitm_health HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        client.write_all(b"}").await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.read_to_end(&mut out),
        )
        .await
        .expect("slow body was cut")
        .unwrap();
        let _ = handle.await;
        let out = String::from_utf8_lossy(&out);
        assert!(out.contains("200"), "{out}");
        assert!(out.contains("\"ok\":true"), "{out}");
    }

    #[cfg(feature = "mitm-tls")]
    #[tokio::test]
    async fn mitm_listener_cap_and_handshake_timeout_then_normal_tls() {
        use tokio::io::AsyncReadExt;
        // Real listener: cap 1, 300 ms accept budget for the
        // cap/timeout phase; the normal-TLS phase below uses the
        // production defaults (first handshake also generates the
        // per-host leaf cert, which a 300 ms budget cannot cover
        // under parallel test load).
        let dir = std::env::temp_dir().join(format!(
            "openproxy-mitm-slowloris-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let (cert_path, key_path, _) =
            openproxy_core::antigravity_mitm::ensure_root_ca(&dir).unwrap();
        let mut config = test_mitm_config("http://127.0.0.1:1".into());
        config.ca_cert_pem = std::fs::read_to_string(&cert_path).unwrap();
        config.ca_key_pem = std::fs::read_to_string(&key_path).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let running = spawn_mitm_proxy(
            listener,
            config.clone(),
            crate::serve::ServeConfig {
                header_read_timeout: Some(std::time::Duration::from_millis(300)),
                max_connections: 1,
            },
        )
        .unwrap();

        // First connection idles pre-handshake, holding the only slot.
        let mut held = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // Second connection is over cap: closed immediately, well
        // before the held one's handshake budget expires.
        let mut excess = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        async fn closed_at(stream: &mut tokio::net::TcpStream) -> std::time::Instant {
            let mut buf = [0u8; 64];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => return std::time::Instant::now(),
                    Ok(_) => {}
                }
            }
        }
        let (excess_closed, held_closed) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(closed_at(&mut excess), closed_at(&mut held))
            })
            .await
            .expect("cap/timeout did not close connections");
        assert!(
            excess_closed <= held_closed,
            "over-cap connection not closed before handshake timeout"
        );

        // Slot freed: a fresh connection is accepted and held for
        // its budget instead of being closed over-cap immediately.
        let mut recovered = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                recovered.read(&mut buf),
            )
            .await
            .is_err(),
            "recovered connection closed immediately; slot not freed"
        );
        drop(recovered);
        let _ = running.shutdown.send(());
        running.join.abort();

        // Normal flow: real TLS request under production defaults.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let running =
            spawn_mitm_proxy(listener, config, crate::serve::ServeConfig::default()).unwrap();
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap();
        let resp = client
            .get(format!("https://127.0.0.1:{port}/_mitm_health"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert!(resp.text().await.unwrap().contains("\"ok\":true"));

        let _ = running.shutdown.send(());
        running.join.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
