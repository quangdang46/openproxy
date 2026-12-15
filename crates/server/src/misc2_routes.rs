//! Misc/assorted endpoints (combos, dashboard chat, headroom,
//! translator, kilo free-models).
//!
//! Registered in `lib.rs`:
//! ```rust,ignore
//! pub mod misc2_routes;
//! .route("/api/combos/test-model", axum::routing::post(misc2_routes::combos_test_model_post))
//! .route("/api/dashboard/chat/completions", axum::routing::post(misc2_routes::dashboard_chat_completions_post))
//! .route("/api/headroom/extras", get(misc2_routes::headroom_extras_get).post(misc2_routes::headroom_extras_post).delete(misc2_routes::headroom_extras_delete))
//! .route("/api/headroom/restart", axum::routing::post(misc2_routes::headroom_restart_post))
//! .route("/api/headroom/start", axum::routing::post(misc2_routes::headroom_start_post))
//! .route("/api/headroom/status", get(misc2_routes::headroom_status_get))
//! .route("/api/headroom/stop", axum::routing::post(misc2_routes::headroom_stop_post))
//! .route("/api/providers/kilo/free-models", get(misc2_routes::kilo_free_models_get))
//! .route("/api/translator/console-logs", get(misc2_routes::translator_console_logs_get).delete(misc2_routes::translator_console_logs_delete))
//! .route("/api/translator/load", get(misc2_routes::translator_load_get))
//! .route("/api/translator/save", axum::routing::post(misc2_routes::translator_save_post))
//! .route("/api/translator/send", axum::routing::post(misc2_routes::translator_send_post))
//! .route("/api/translator/translate", axum::routing::post(misc2_routes::translator_translate_post))
//! ```
//!
//! Oracles (9router JS, where they exist):
//! - `js/9router/src/app/api/headroom/{status,start,stop,restart,extras}/route.js`
//! - `js/9router/src/app/api/providers/kilo/free-models/route.js`
//! - `js/9router/src/app/api/translator/{console-logs,load,save,send,translate}/route.js`
//!
//! No JS oracle exists for `/api/combos/test-model`, `/api/dashboard/chat/completions`,
//! or `/api/mock/status` in this checkout; contracts are taken from the OpenProxy UI
//! consumers:
//! - `web/src/shared/components/ComboFormModal.tsx` (POST /api/combos/test-model)
//! - `web/src/components/BasicChatPageClient.tsx` (POST /api/dashboard/chat/completions)
//! - `web/src/components/providers/SimulationModeToggle.tsx`,
//!   `web/src/components/providers/ProvidersPageClient.tsx`,
//!   `web/src/shared/components/ModelSelectModal.tsx` (GET /api/mock/status)
//!
//! Policy (task): never fake success. Headroom process control
//! (spawn/stop/extras pip), translator console-log/load/save/send/
//! translate (all oracle source/target formats; unregistered formats
//! pass through like the oracle), and kilo free-models are wired.
//! Mock/simulation status lives in `mock_routes` (gateway
//! simulation engine); this module no longer serves it.

use openproxy_core::upstream_body::{read_json_capped, MAX_UPSTREAM_BODY_BYTES};
use std::time::Instant;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

// -----------------------------------------------------------------------------
// /api/combos/test-model (no JS oracle; UI contract: ComboFormModal.tsx)
// -----------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct ComboTestModelBody {
    pub model: Option<String>,
}

/// POST /api/combos/test-model
/// UI contract (`ComboFormModal.tsx`): body `{model}`, response
/// `{ok:boolean, latencyMs?:number, error?:string}`.
///
/// The ping runs through the central chat pipeline
/// (`crate::v1_post_chat`) instead of a hand-rolled OpenAI-shaped
/// POST, so format translation (anthropic/gemini/ollama/responses/
/// deployment/…), per-provider auth headers + hook headers, token
/// refresh, account/combo rotation, and account-lock recording all
/// match a real `/v1/chat/completions` call for the same model.
/// The UI reads only `ok`/`latencyMs`/`error`, so a central-pipeline
/// failure (resolver 400/501, upstream error, exhausted rotation
/// 503) maps to `200 {ok:false, latencyMs, error}` — the same
/// envelope the old direct ping used for upstream failures.
pub async fn combos_test_model_post(
    State(state): State<AppState>,
    Json(body): Json<ComboTestModelBody>,
) -> Response {
    let requested = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if requested.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "model is required"})),
        )
            .into_response();
    }

    let started = Instant::now();
    let resp = crate::v1_post_chat(
        State(state),
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Json(json!({
            "model": requested,
            "messages": [{"role": "user", "content": "ping"}],
            "max_tokens": 1,
            "stream": false,
        })),
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if status.is_success() {
        return Json(json!({"ok": true, "latencyMs": latency_ms})).into_response();
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let detail = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                format!("Provider returned HTTP {}", status.as_u16())
            } else {
                trimmed.chars().take(300).collect()
            }
        });
    (
        StatusCode::OK,
        Json(json!({
            "ok": false,
            "latencyMs": latency_ms,
            "error": detail,
        })),
    )
        .into_response()
}

// -----------------------------------------------------------------------------
// /api/dashboard/chat/completions (no JS oracle; UI: BasicChatPageClient.tsx)
// -----------------------------------------------------------------------------

/// POST /api/dashboard/chat/completions — delegates to the real `/v1/chat`
/// pipeline (`POST /v1/chat/completions` in `lib.rs`, which already does
/// OpenAI-compatible proxying + Anthropic-native translation and SSE).
/// UI contract (`BasicChatPageClient.tsx`): sends `{model, messages, stream:true}`,
/// parses `data:` JSON chunks, tolerates non-stream JSON fallback.
/// Unwired providers still surface the resolver's explicit 501 (no fake success).
pub async fn dashboard_chat_completions_post(
    state: State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    // Body is passed through verbatim; `/v1/chat` validates model/messages.
    crate::v1_post_chat(
        state,
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Json(body),
    )
    .await
}

// -----------------------------------------------------------------------------
// /api/headroom/* (oracles: headroom/{status,start,stop,restart,extras})
// -----------------------------------------------------------------------------

const DEFAULT_HEADROOM_URL: &str = "http://localhost:8787";
const HEADROOM_COMPRESSION_EXTRAS: [&str; 2] = ["code", "ml"];
// Oracle markers: js/9router/src/lib/headroom/detect.js EXTRA_MARKERS
const HEADROOM_EXTRA_MARKERS: &[(&str, &[&str])] = &[
    ("code", &["tree-sitter", "tree-sitter-language-pack"]),
    ("ml", &["torch", "huggingface-hub"]),
];

#[derive(Deserialize, Default)]
pub struct HeadroomExtrasQuery {
    pub log: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct HeadroomExtrasBody {
    #[serde(default)]
    pub extras: Option<Vec<String>>,
    // accepted but not required; oracle picks python via findPython310()
    #[serde(default)]
    pub python: Option<String>,
}

/// Safe "not installed / not running" extras snapshot. Shape matches
/// `getInstalledHeadroomExtras` when pip list fails / headroom-ai absent
/// (detect.js).
fn headroom_extras_empty() -> Value {
    json!({
        "available": HEADROOM_COMPRESSION_EXTRAS,
        "installed": false,
        "version": Value::Null,
        "extras": {"code": false, "ml": false},
    })
}

/// Best-effort python >= 3.10 discovery mirroring
/// `js/9router/src/lib/headroom/detect.js:findPython310`:
/// probe headroom-binary siblings then common names; prefer an interpreter
/// that can `pip show headroom-ai`, else first version-eligible candidate.
fn python_candidates() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(bin) = find_on_path("headroom") {
        let dir = std::path::PathBuf::from(&bin)
            .parent()
            .map(|p| p.to_path_buf());
        if let Some(dir) = dir {
            #[cfg(windows)]
            let names = ["python.exe", "python3.exe"];
            #[cfg(not(windows))]
            let names = ["python3", "python3.13", "python"];
            for n in names {
                let p = dir.join(n);
                if p.is_file() {
                    out.push(p.to_string_lossy().to_string());
                }
            }
        }
    }
    for n in [
        "python3.13",
        "python3.12",
        "python3.11",
        "python3.10",
        "python3",
        "python",
    ] {
        out.push(n.to_string());
    }
    out
}

fn parse_python_major_minor(ver: &str) -> Option<(i32, i32)> {
    let bytes = ver.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                let maj: i32 = ver[start..i].parse().ok()?;
                i += 1;
                let mstart = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i > mstart {
                    let min: i32 = ver[mstart..i].parse().ok()?;
                    return Some((maj, min));
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn version_ge_310(maj: i32, min: i32) -> bool {
    maj > 3 || (maj == 3 && min >= 10)
}

/// Bounded subprocess probe: a hung python/pip/which must not
/// wedge a request handler; output is capped.
fn probe_capped(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> Option<openproxy_gateway::proc_util::CmdOut> {
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    openproxy_gateway::proc_util::run_capped(
        program,
        &argv,
        None,
        timeout,
        openproxy_gateway::proc_util::DEFAULT_OUTPUT_CAP,
        None,
    )
    .ok()
}

fn pip_show_headroom(py: &str) -> bool {
    probe_capped(
        py,
        &["-m", "pip", "show", "headroom-ai"],
        std::time::Duration::from_secs(30),
    )
    .is_some_and(|o| o.success)
}

fn find_python310() -> Option<String> {
    let mut fallback: Option<String> = None;
    for candidate in python_candidates() {
        let Some(out) = probe_capped(
            &candidate,
            &["--version"],
            std::time::Duration::from_secs(10),
        ) else {
            continue;
        };
        let mut ver = out.stdout.trim().to_string();
        if ver.is_empty() {
            ver = out.stderr.trim().to_string();
        }
        let Some((maj, min)) = parse_python_major_minor(&ver) else {
            continue;
        };
        if !version_ge_310(maj, min) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(candidate.clone());
        }
        if pip_show_headroom(&candidate) {
            return Some(candidate);
        }
    }
    fallback
}

fn pip_list_json(py: &str) -> Option<Vec<Value>> {
    let out = probe_capped(
        py,
        &[
            "-m",
            "pip",
            "list",
            "--format=json",
            "--disable-pip-version-check",
        ],
        std::time::Duration::from_secs(60),
    )?;
    if !out.success {
        return None;
    }
    serde_json::from_str::<Vec<Value>>(&out.stdout).ok()
}

fn headroom_extras_status(py: Option<&str>) -> Value {
    let py = match py {
        Some(p) if !p.trim().is_empty() => p.to_string(),
        _ => match find_python310() {
            Some(p) => p,
            None => return headroom_extras_empty(),
        },
    };
    let Some(packages) = pip_list_json(&py) else {
        return headroom_extras_empty();
    };
    let mut names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut version: Option<String> = None;
    for p in &packages {
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name == "headroom-ai" {
            version = p.get("version").and_then(Value::as_str).map(str::to_string);
        }
        if !name.is_empty() {
            names.insert(name);
        }
    }
    if !names.contains("headroom-ai") {
        return headroom_extras_empty();
    }
    let mut extras = serde_json::Map::new();
    for (extra, markers) in HEADROOM_EXTRA_MARKERS {
        let present = markers.iter().any(|m| names.contains(*m));
        extras.insert((*extra).to_string(), Value::Bool(present));
    }
    json!({
        "available": HEADROOM_COMPRESSION_EXTRAS,
        "installed": true,
        "version": version.map(Value::String).unwrap_or(Value::Null),
        "extras": Value::Object(extras),
    })
}

fn run_pip_capture(py: &str, args: &[&str], log_path: &std::path::Path) -> (bool, i32, String) {
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::File::create(log_path); // truncate oracle-style
                                             // pip installs legitimately run for minutes, but not forever,
                                             // and their output is capped instead of buffered unboundedly.
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let out = openproxy_gateway::proc_util::run_capped(
        py,
        &argv,
        None,
        std::time::Duration::from_secs(900),
        openproxy_gateway::proc_util::DEFAULT_OUTPUT_CAP,
        None,
    );
    match out {
        Ok(o) => {
            let mut text = String::new();
            text.push_str(&o.stdout);
            text.push_str(&o.stderr);
            if o.timed_out {
                text.push_str("\n[pip timed out after 900s and was killed]\n");
            }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)
            {
                use std::io::Write;
                let _ = f.write_all(text.as_bytes());
            }
            let _ = openproxy_gateway::proc_util::bound_log_file(
                log_path,
                openproxy_gateway::proc_util::MAX_SIDECAR_LOG_BYTES,
                openproxy_gateway::proc_util::SIDECAR_LOG_KEEP_BYTES,
            );
            let code = o.code.unwrap_or(-1);
            (o.success, code, text)
        }
        Err(e) => {
            let msg = format!("Failed to spawn pip: {e}\n");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)
            {
                use std::io::Write;
                let _ = f.write_all(msg.as_bytes());
            }
            (false, -1, msg)
        }
    }
}

/// `isLoopbackHeadroomUrl`: loopback hosts only (localhost, 127.*, ::1, 0.0.0.0).
fn is_loopback_headroom_url(url: &str) -> bool {
    let Some((_scheme, rest)) = url.split_once("://") else {
        // Mirror JS `new URL(url)` throw -> not loopback for start gating.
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

/// GET /api/headroom/status — mirrors oracle shape
/// (`js/9router/src/lib/headroom/detect.js:getHeadroomStatus`): reads
/// `settings.headroomUrl`, probes `${url}/health` (loopback/remote HTTP
/// GET, 1500ms) for `running`. Binary/python discovery is best-effort
/// (PATH lookup via `which`/`where`); version/extras default to not
/// installed unless the binary is found (pip-introspection is not wired,
/// so `extras` stays false — honest, not faked). No process is spawned.
pub async fn headroom_status_get(State(state): State<AppState>) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let url = headroom_url_from_settings(&settings);
    let local_url = is_loopback_headroom_url(&url);

    // Probe health (oracle: probeProxyRunning, 1500ms, ok==true).
    let running = {
        let base = url.trim_end_matches('/').to_string();
        let health = format!("{base}/health");
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(1500))
            .build()
            .ok();
        match client {
            Some(c) => match c.get(&health).send().await {
                Ok(r) => r.status().is_success(),
                Err(_) => false,
            },
            None => false,
        }
    };

    // Best-effort binary/python discovery mirroring detect.js.
    let path = find_on_path("headroom");
    let python = find_python310();
    let installed = path.is_some();
    let extras_status = if installed {
        headroom_extras_status(python.as_deref())
    } else {
        headroom_extras_empty()
    };
    let version = extras_status.get("version").cloned().unwrap_or(Value::Null);
    let extras = extras_status
        .get("extras")
        .cloned()
        .unwrap_or_else(|| json!({"code": false, "ml": false}));
    Json(json!({
        "installed": installed,
        "path": path.map(Value::String).unwrap_or(Value::Null),
        "running": running,
        "python": python.map(Value::String).unwrap_or(Value::Null),
        "localUrl": local_url,
        "canStart": installed && local_url,
        "version": version,
        "extras": extras,
        "url": url,
        "managedPid": Value::Null,
    }))
    .into_response()
}

fn find_on_path(name: &str) -> Option<String> {
    let out = probe_capped(
        if cfg!(windows) { "where" } else { "which" },
        &[name],
        std::time::Duration::from_secs(10),
    )?;
    if !out.success {
        return None;
    }
    let s = &out.stdout;
    let first = s.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}

fn headroom_dir(state: &AppState) -> std::path::PathBuf {
    state.data_dir_or_default().join("headroom")
}
fn headroom_pid_path(state: &AppState) -> std::path::PathBuf {
    headroom_dir(state).join("proxy.pid")
}
fn headroom_log_path(state: &AppState) -> std::path::PathBuf {
    headroom_dir(state).join("proxy.log")
}

fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(windows)]
    {
        probe_capped(
            "tasklist",
            &["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"],
            std::time::Duration::from_secs(10),
        )
        .is_some_and(|o| o.stdout.contains(&pid.to_string()))
    }
    #[cfg(not(windows))]
    {
        probe_capped(
            "kill",
            &["-0", &pid.to_string()],
            std::time::Duration::from_secs(10),
        )
        .is_some_and(|o| o.success || o.stderr.contains("Operation not permitted"))
    }
}

fn read_managed_pid(state: &AppState) -> Option<i64> {
    let txt = std::fs::read_to_string(headroom_pid_path(state)).ok()?;
    let pid: i64 = txt.trim().parse().ok()?;
    if pid_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

fn parse_port_from_url(url: &str) -> Option<u16> {
    let (_scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let hostport = authority.rsplit('@').next().unwrap_or_default();
    let port_str = if hostport.starts_with('[') {
        hostport.split("]:").nth(1)?
    } else {
        hostport.rsplit(':').next()?
    };
    let p: u16 = port_str.parse().ok()?;
    if p > 0 {
        Some(p)
    } else {
        None
    }
}

fn ensure_headroom_dir(state: &AppState) -> std::io::Result<()> {
    std::fs::create_dir_all(headroom_dir(state))
}

/// Serializes headroom spawn/stop: concurrent starts must not
/// double-spawn (pid file last-writer-wins would leak a process).
static HEADROOM_LIFECYCLE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn spawn_headroom(
    state: &AppState,
    port: u16,
    code_aware: bool,
    kompress: bool,
) -> Result<Value, (StatusCode, String, Option<String>)> {
    let _guard = HEADROOM_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(binary) = find_on_path("headroom") else {
        return Err((
            StatusCode::BAD_REQUEST,
            "Headroom CLI not installed".into(),
            Some("NOT_INSTALLED".into()),
        ));
    };
    if let Some(pid) = read_managed_pid(state) {
        return Ok(json!({"pid": pid, "alreadyRunning": true}));
    }
    ensure_headroom_dir(state)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string(), None))?;
    let log_path = headroom_log_path(state);
    // Fail fast if the log is unwritable (previous behavior);
    // the sidecar itself gets pipes drained into the
    // disk-bounded log by proc_util, not an append fd.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
                Some("SPAWN_FAILED".into()),
            )
        })?;
    let mut cmd = std::process::Command::new(&binary);
    cmd.arg("proxy").arg("--port").arg(port.to_string());
    if code_aware {
        cmd.arg("--code-aware");
    }
    if !kompress {
        cmd.arg("--disable-kompress");
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    openproxy_gateway::proc_util::own_process_group(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to spawn headroom proxy: {e}"),
            Some("SPAWN_FAILED".into()),
        )
    })?;
    openproxy_gateway::proc_util::drain_to_bounded_log(
        child.stdout.take(),
        child.stderr.take(),
        log_path,
        openproxy_gateway::proc_util::MAX_SIDECAR_LOG_BYTES,
        openproxy_gateway::proc_util::SIDECAR_LOG_KEEP_BYTES,
    );
    let pid = child.id() as i64;
    let _ = std::fs::write(headroom_pid_path(state), pid.to_string());
    // brief startup probe (oracle waits up to 8s); 500ms grace is enough to
    // catch immediate early-exit without blocking long.
    std::thread::sleep(std::time::Duration::from_millis(500));
    if let Some(status) = child
        .try_wait()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string(), None))?
    {
        // Leader died early; do not leave its grandchildren.
        openproxy_gateway::proc_util::kill_child_tree(&mut child, true);
        let _ = std::fs::remove_file(headroom_pid_path(state));
        let code = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".into());
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("headroom proxy exited early (code={code}) — see proxy.log"),
            Some("EARLY_EXIT".into()),
        ));
    }
    // Detached sidecar, reaped on exit (no zombie).
    openproxy_gateway::proc_util::reap_detached(child);
    Ok(json!({"pid": pid, "alreadyRunning": false}))
}

fn stop_headroom(state: &AppState) -> Result<Value, (StatusCode, String, Option<String>)> {
    let _guard = HEADROOM_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pid) = read_managed_pid(state) else {
        return Ok(json!({"stopped": false, "reason": "not_running"}));
    };
    if pid > 1 {
        // TERM the whole tree (unix process group / windows
        // taskkill /T), grace, then KILL whatever ignored TERM
        // — including grandchildren whose leader already died.
        openproxy_gateway::proc_util::kill_process_tree(pid as u32, false);
        std::thread::sleep(std::time::Duration::from_millis(300));
        openproxy_gateway::proc_util::kill_process_tree(pid as u32, true);
    }
    let _ = std::fs::remove_file(headroom_pid_path(state));
    Ok(json!({"stopped": true, "pid": pid}))
}

fn headroom_install_log_path(state: &AppState) -> std::path::PathBuf {
    headroom_dir(state).join("install.log")
}
fn read_log_tail(path: &std::path::Path, max_lines: usize) -> String {
    // Append-only sidecar log: bounded tail read.
    let text = openproxy_gateway::proc_util::read_tail_capped(path, 1024 * 1024);
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// GET /api/headroom/extras — oracle: `?log=1` returns install log tail;
/// otherwise returns `{available, ...getInstalledHeadroomExtras(python)}`.
/// Pip introspection is best-effort (no python / pip list fails => empty).
pub async fn headroom_extras_get(
    State(state): State<AppState>,
    Query(q): Query<HeadroomExtrasQuery>,
) -> Response {
    if q.log.as_deref() == Some("1") {
        let log = read_log_tail(&headroom_install_log_path(&state), 15);
        return Json(json!({"log": log})).into_response();
    }
    Json(headroom_extras_status(None)).into_response()
}

/// POST /api/headroom/extras — mirrors oracle
/// `js/9router/src/app/api/headroom/extras/route.js` installHeadroomExtras:
/// whitelist code|ml, require python>=3.10, require headroom binary,
/// `pip install --upgrade headroom-ai[proxy,...]`, log to install.log.
/// Errors: NOT_INSTALLED|NO_PYTHON -> 400, else 500.
pub async fn headroom_extras_post(
    State(state): State<AppState>,
    Json(body): Json<HeadroomExtrasBody>,
) -> Response {
    let requested: Vec<String> = body
        .extras
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e == "code" || e == "ml")
        .collect();
    let Some(py) = find_python310() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Python >= 3.10 is required (install Python 3.10+ and retry)","code":"NO_PYTHON"})),
        )
            .into_response();
    };
    if find_on_path("headroom").is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"headroom-ai not installed (run `pip install headroom-ai[proxy]` first)","code":"NOT_INSTALLED"})),
        )
            .into_response();
    }
    let mut spec = "headroom-ai[proxy".to_string();
    for e in &requested {
        spec.push(',');
        spec.push_str(e);
    }
    spec.push(']');
    let log_path = headroom_install_log_path(&state);
    let (ok, code, _out) = run_pip_capture(
        &py,
        &["-m", "pip", "install", "--upgrade", &spec],
        &log_path,
    );
    let status = headroom_extras_status(Some(&py));
    if ok {
        let mut out = json!({"success": true, "code": code, "spec": spec, "extras": requested});
        if let (Some(o), Some(s)) = (out.as_object_mut(), status.as_object()) {
            for (k, v) in s {
                o.insert(k.clone(), v.clone());
            }
        }
        return Json(out).into_response();
    }
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": format!("pip install failed (exit code {code}) — see install log"), "code":"INSTALL_FAILED"})),
    )
        .into_response()
}

/// DELETE /api/headroom/extras — mirrors oracle uninstallHeadroomExtras:
/// require python>=3.10, map extras->marker pkgs, pip uninstall -y.
/// Errors: NO_PYTHON|INVALID_EXTRAS -> 400, else 500.
pub async fn headroom_extras_delete(
    State(state): State<AppState>,
    Json(body): Json<HeadroomExtrasBody>,
) -> Response {
    let requested: Vec<String> = body
        .extras
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e == "code" || e == "ml")
        .collect();
    let Some(py) = find_python310() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Python >= 3.10 is required (install Python 3.10+ and retry)","code":"NO_PYTHON"})),
        )
            .into_response();
    };
    // marker packages (deduped) — oracle EXTRA_MARKERS
    let mut pkgs: Vec<String> = Vec::new();
    for e in &requested {
        for (name, markers) in HEADROOM_EXTRA_MARKERS {
            if name == e {
                for m in *markers {
                    let s = (*m).to_string();
                    if !pkgs.contains(&s) {
                        pkgs.push(s);
                    }
                }
            }
        }
    }
    if pkgs.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"No valid extras to remove","code":"INVALID_EXTRAS"})),
        )
            .into_response();
    }
    let log_path = headroom_install_log_path(&state);
    let mut args: Vec<&str> = vec!["-m", "pip", "uninstall", "-y"];
    let pkg_refs: Vec<&str> = pkgs.iter().map(|s| s.as_str()).collect();
    args.extend(pkg_refs.iter().copied());
    let (ok, code, _out) = run_pip_capture(&py, &args, &log_path);
    let status = headroom_extras_status(Some(&py));
    if ok {
        let mut out = json!({"success": true, "code": code, "removed": pkgs, "extras": requested});
        if let (Some(o), Some(s)) = (out.as_object_mut(), status.as_object()) {
            for (k, v) in s {
                o.insert(k.clone(), v.clone());
            }
        }
        return Json(out).into_response();
    }
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": format!("pip uninstall failed (exit code {code}) — see install log"), "code":"UNINSTALL_FAILED"})),
    )
        .into_response()
}

/// POST /api/headroom/start — mirrors oracle
/// `js/9router/src/app/api/headroom/start/route.js`: loopback-only
/// gate (400 EXTERNAL_PROXY), spawn managed process (400 NOT_INSTALLED,
/// 500 SPAWN_FAILED/EARLY_EXIT), return `{success:true,...}`.
pub async fn headroom_start_post(State(state): State<AppState>) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let url = headroom_url_from_settings(&settings);
    if !is_loopback_headroom_url(&url) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"External Headroom proxies must be started outside OpenProxy","code":"EXTERNAL_PROXY"}))).into_response();
    }
    let port = parse_port_from_url(&url).unwrap_or(8787);
    let code_aware = settings
        .get("headroomCodeAware")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kompress = settings
        .get("headroomKompress")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    match spawn_headroom(&state, port, code_aware, kompress) {
        Ok(result) => {
            let mut out = json!({"success": true});
            if let (Some(o), Some(r)) = (out.as_object_mut(), result.as_object()) {
                for (k, v) in r {
                    o.insert(k.clone(), v.clone());
                }
            }
            Json(out).into_response()
        }
        Err((status, msg, code)) => (
            status,
            Json(json!({"error": msg, "code": code.map(Value::String).unwrap_or(Value::Null)})),
        )
            .into_response(),
    }
}

/// POST /api/headroom/stop — mirrors oracle stop route (200 stopped,
/// 409 not running).
pub async fn headroom_stop_post(State(state): State<AppState>) -> Response {
    match stop_headroom(&state) {
        Ok(result) => {
            let stopped = result
                .get("stopped")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let status = if stopped {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            (status, Json(result)).into_response()
        }
        Err((status, msg, code)) => (
            status,
            Json(json!({"error": msg, "code": code.map(Value::String).unwrap_or(Value::Null)})),
        )
            .into_response(),
    }
}

/// POST /api/headroom/restart — stop then start (oracle restart route).
pub async fn headroom_restart_post(State(state): State<AppState>) -> Response {
    let _ = stop_headroom(&state);
    headroom_start_post(State(state)).await
}

// -----------------------------------------------------------------------------
// /api/providers/kilo/free-models (oracle: providers/kilo/free-models)
// -----------------------------------------------------------------------------

const KILO_FREE_MODELS_URL: &str = "https://api.kilo.ai/api/gateway/models";

/// Pure filter/map mirroring the oracle: keep `isFree === true`, project
/// `{id, name, isFree: true, context_length}` defaults `context_length: 0`.
fn filter_kilo_free_models(all: &[Value]) -> Vec<Value> {
    all.iter()
        .filter(|m| m.get("isFree") == Some(&Value::Bool(true)))
        .map(|m| {
            let context_length = m
                .get("context_length")
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| json!(0));
            json!({
                "id": m.get("id").cloned().unwrap_or(Value::Null),
                "name": m.get("name").cloned().unwrap_or(Value::Null),
                "isFree": true,
                "context_length": context_length,
            })
        })
        .collect()
}

/// GET /api/providers/kilo/free-models — public Kilo gateway catalog proxy.
/// Oracle caches 1h in-process (`{models, cached}`); Rust does a fresh
/// fetch per request and reports `cached:false`. Upstream failure returns
/// the oracle cold-cache shape: 502 `{models: [], error}`.
pub async fn kilo_free_models_get() -> Response {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "models": [],
                    "error": format!("Failed to fetch Kilo models: {e}"),
                })),
            )
                .into_response();
        }
    };
    let result = client
        .get(KILO_FREE_MODELS_URL)
        .header("Accept", "application/json")
        .send()
        .await;
    let resp = match result {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "models": [],
                    "error": format!("Failed to fetch Kilo models: Kilo API returned {}", r.status().as_u16()),
                })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "models": [],
                    "error": format!("Failed to fetch Kilo models: {e}"),
                })),
            )
                .into_response();
        }
    };
    let payload: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "models": [],
                    "error": format!("Failed to fetch Kilo models: {e}"),
                })),
            )
                .into_response();
        }
    };
    let empty: Vec<Value> = Vec::new();
    let all = payload
        .get("data")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let models = filter_kilo_free_models(all);
    Json(json!({"models": models, "cached": false})).into_response()
}

// -----------------------------------------------------------------------------
// /api/translator/* (oracles: translator/{console-logs,load,save,send,translate})
// -----------------------------------------------------------------------------

/// Translator debug files are written by the JS debug UI under
/// `<cwd>/logs/translator` (oracle: `js/9router/src/app/api/translator/{load,save}/route.js`).
const TRANSLATOR_ALLOWED_FILES: [&str; 8] = [
    "1_req_client.json",
    "2_req_source.json",
    "3_req_openai.json",
    "4_req_target.json",
    "5_res_provider.txt",
    "6_res_openai.txt",
    "7_res_client.txt",
    "7_res_client.json",
];

fn translator_logs_dir() -> std::path::PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("logs")
        .join("translator")
}

#[derive(Deserialize, Default)]
pub struct TranslatorLoadQuery {
    pub file: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct TranslatorSaveBody {
    pub file: Option<String>,
    pub content: Option<Value>,
}

/// GET /api/translator/console-logs — oracle captures JS console output
/// into an in-memory ring buffer (`getConsoleLogs()`). The Rust server has
/// no such capture pipeline; a safe empty list is returned (never invent
/// log lines). Shape: `{success: true, logs: []}`.
pub async fn translator_console_logs_get() -> Response {
    Json(json!({"success": true, "logs": []})).into_response()
}

/// DELETE /api/translator/console-logs — oracle clears the capture buffer.
/// Clearing a non-existent buffer is a no-op; return `{success: true}`
/// (no state changed, no fake capture claimed).
pub async fn translator_console_logs_delete() -> Response {
    Json(json!({"success": true})).into_response()
}

fn translator_validate_load(file: Option<&str>) -> Result<String, (StatusCode, String)> {
    let file = file.unwrap_or("");
    if file.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "File parameter required".to_string(),
        ));
    }
    if !TRANSLATOR_ALLOWED_FILES.contains(&file) {
        return Err((StatusCode::BAD_REQUEST, "Invalid file name".to_string()));
    }
    Ok(file.to_string())
}

/// GET /api/translator/load?file= — mirrors the oracle: missing/invalid
/// file 400, missing file on disk 404, otherwise `{success:true, content}`.
pub async fn translator_load_get(Query(q): Query<TranslatorLoadQuery>) -> Response {
    let file = match translator_validate_load(q.file.as_deref()) {
        Ok(f) => f,
        Err((status, msg)) => {
            return (status, Json(json!({ "success": false, "error": msg }))).into_response();
        }
    };
    let path = translator_logs_dir().join(&file);
    // Bounded read: never buffer/return an unbounded log file.
    const MAX_TRANSLATOR_FILE_BYTES: u64 = 16 * 1024 * 1024;
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_TRANSLATOR_FILE_BYTES) {
        return err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Translator file too large to load",
        );
    }
    match std::fs::read_to_string(&path) {
        Ok(content) => Json(json!({ "success": true, "content": content })).into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "success": false, "error": "File not found" })),
        )
            .into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn translator_validate_save(
    file: Option<&str>,
    content: Option<&Value>,
) -> Result<(), (StatusCode, String)> {
    let file = file.unwrap_or("");
    if file.is_empty() || content.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "File and content required".to_string(),
        ));
    }
    if !TRANSLATOR_ALLOWED_FILES.contains(&file) {
        return Err((StatusCode::BAD_REQUEST, "Invalid file name".to_string()));
    }
    Ok(())
}

/// POST /api/translator/save — mirrors the oracle: missing file/content
/// 400, invalid name 400, creates `logs/translator`, writes UTF-8 content.
pub async fn translator_save_post(Json(body): Json<TranslatorSaveBody>) -> Response {
    if let Err((status, msg)) =
        translator_validate_save(body.file.as_deref(), body.content.as_ref())
    {
        return (status, Json(json!({ "success": false, "error": msg }))).into_response();
    }
    let file = body.file.as_ref().unwrap().clone();
    let content_val = body.content.as_ref().unwrap().clone();
    let content_str = match &content_val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let dir = translator_logs_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    match std::fs::write(dir.join(&file), content_str.as_bytes()) {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn translator_send_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"success": false, "error": msg}))).into_response()
}

fn translator_translate_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"success": false, "error": msg}))).into_response()
}

/// POST /api/translator/send — oracle executes the already
/// target-format body via the JS executor and streams the raw
/// target-format SSE back (`stream = body.stream !== false`,
/// 401/403 refresh + retry once). Rust wiring:
/// plain-HTTP target formats (openai/anthropic/openai-responses/
/// ollama/gemini/vertex) execute raw through
/// `precise_dispatch::translator_target_send`, returning the
/// upstream bytes under the SSE content type (buffered, so the
/// status is known before committing). Bespoke executor formats
/// (kiro/bedrock/precise-chat/...) fall back to the central chat
/// pipeline (`crate::v1_post_chat`) with stream forced on unless
/// explicitly false; that reply is OpenAI-shaped SSE, a documented
/// divergence for those formats. Errors use the oracle
/// {success:false,...} envelope either way.
pub async fn translator_send_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let provider = body.get("provider").and_then(Value::as_str).unwrap_or("");
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let req_body = body.get("body");
    let req_body_missing = matches!(req_body, None | Some(Value::Null));
    if provider.is_empty() || model.is_empty() || req_body_missing {
        return translator_send_error(
            StatusCode::BAD_REQUEST,
            "provider, model, and body required",
        );
    }

    // Step-1 meta provider may be a provider-node prefix (e.g.
    // `mock` for `mock/mock-model`); connections key on the node
    // id, so resolve prefix -> node like the chat path does.
    let resolved_provider =
        openproxy_core::models_util::resolve_provider_node_prefix(&state.store, provider);
    let connections = match state
        .store
        .get_provider_connections(Some(&resolved_provider), Some(true))
    {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let has_active = connections
        .iter()
        .any(|c| c.get("isActive").and_then(Value::as_bool).unwrap_or(true));
    if !has_active {
        return translator_send_error(
            StatusCode::BAD_REQUEST,
            &format!("No active connection for provider: {provider}"),
        );
    }

    let inner = req_body.cloned().unwrap_or(Value::Null);
    let inner = if inner.is_object() { inner } else { json!({}) };
    // Raw target-format execution first (oracle behavior).
    if let Some(resp) =
        crate::precise_dispatch::translator_target_send(&state, provider, model, &inner).await
    {
        return translator_send_finish(resp).await;
    }
    let mut exec_body = inner;
    if let Some(obj) = exec_body.as_object_mut() {
        obj.insert("model".to_string(), json!(format!("{provider}/{model}")));
        // Oracle: stream = body.stream !== false.
        if obj.get("stream").and_then(Value::as_bool) != Some(false) {
            obj.insert("stream".to_string(), json!(true));
        }
    }
    let resp = crate::v1_post_chat(
        State(state),
        axum::http::HeaderMap::new(),
        axum::http::Uri::from_static("/"),
        Json(exec_body),
    )
    .await;
    translator_send_finish(resp).await
}

async fn translator_send_finish(resp: Response) -> Response {
    let status = resp.status();
    // Buffered whole (status known before committing), so the
    // buffered-upstream cap applies; over-cap is an error, not
    // an empty/truncated SSE body.
    let bytes = match axum::body::to_bytes(resp.into_body(), MAX_UPSTREAM_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(e) => {
            return translator_send_error(
                StatusCode::BAD_GATEWAY,
                &format!("response body larger than {MAX_UPSTREAM_BODY_BYTES} bytes: {e}"),
            );
        }
    };
    if status.is_success() {
        let mut out = axum::body::Body::from(bytes).into_response();
        out.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream"),
        );
        out.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        );
        out.headers_mut().insert(
            axum::http::header::CONNECTION,
            axum::http::HeaderValue::from_static("keep-alive"),
        );
        return out;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let detail: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({"error": text}));
    let msg = detail
        .get("error")
        .and_then(|e| {
            e.as_str()
                .or_else(|| e.get("message").and_then(Value::as_str))
        })
        .map(str::to_string)
        .unwrap_or_else(|| format!("Provider error: {}", status.as_u16()));
    let code = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    (
        code,
        Json(json!({"success": false, "error": format!("Provider error: {}", status.as_u16()), "details": detail, "message": msg})),
    )
        .into_response()
}

fn translator_resolve_model_info(
    state: &AppState,
    raw_model: &Value,
) -> Result<(String, String), String> {
    // Mirror JS getModelInfo shape minimally: parse provider/model, then resolve alias map.
    let mut effective = raw_model.clone();
    if let Ok(aliases) = state.store.get_model_aliases() {
        if let Ok(Some(resolved)) =
            openproxy_core::models_util::resolve_model_alias_from_map(&effective, &aliases)
        {
            let p = resolved.provider.as_str().unwrap_or_default().to_string();
            let m = resolved.model.as_str().unwrap_or_default().to_string();
            if !p.is_empty() && !m.is_empty() {
                effective = json!(format!("{p}/{m}"));
            }
        }
    }
    let parsed = openproxy_core::models_util::parse_model(&effective)?;
    let provider = parsed
        .provider
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let model = parsed.model.as_str().unwrap_or_default().trim().to_string();
    if provider.is_empty() || model.is_empty() {
        return Err(format!(
            "Invalid model: {}",
            raw_model.as_str().unwrap_or(&raw_model.to_string())
        ));
    }
    Ok((provider, model))
}

/// POST /api/translator/translate — oracle runs JS format translation
/// steps 1-3. Validation is real; translation pipeline is only wired where
/// a simple Rust equivalent exists.
pub async fn translator_translate_post(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Response {
    let step = payload.get("step");
    let body = payload.get("body");
    let body_missing = matches!(body, None | Some(Value::Null));
    if step.is_none() || body_missing {
        return translator_translate_error(StatusCode::BAD_REQUEST, "Step and body required");
    }
    let step_num = step.and_then(Value::as_i64);
    if !matches!(step_num, Some(1) | Some(2) | Some(3)) {
        return translator_translate_error(StatusCode::BAD_REQUEST, "Invalid step (1-3)");
    }
    let step_num = step_num.unwrap();
    let body = body.cloned().unwrap_or_else(|| json!({}));

    match step_num {
        1 => {
            let client_body = body.get("body").cloned().unwrap_or_else(|| body.clone());
            let model_value = client_body.get("model").cloned().unwrap_or(Value::Null);
            let (provider, model) = match translator_resolve_model_info(&state, &model_value) {
                Ok(v) => v,
                Err(e) => {
                    return translator_translate_error(StatusCode::BAD_REQUEST, &e);
                }
            };
            let source_format =
                match openproxy_providers::registry_utils::detect_format(&client_body) {
                    Ok(v) => v,
                    Err(e) => {
                        return translator_translate_error(StatusCode::BAD_REQUEST, &e);
                    }
                };
            let target_format = match openproxy_providers::registry_utils::get_target_format(
                &json!(provider),
                &json!({}),
            ) {
                Ok(v) => v,
                Err(e) => {
                    return translator_translate_error(StatusCode::BAD_REQUEST, &e);
                }
            };
            Json(json!({
                "success": true,
                "result": {
                    "provider": provider,
                    "model": model,
                    "sourceFormat": source_format,
                    "targetFormat": target_format,
                }
            }))
            .into_response()
        }
        2 => {
            // source -> OpenAI intermediate. detectFormat's full source
            // set {openai, claude, gemini, openai-responses, antigravity}
            // is wired below.
            let client_body = body.get("body").cloned().unwrap_or_else(|| body.clone());
            let model_value = client_body.get("model").cloned().unwrap_or(Value::Null);
            let (_provider, model) = match translator_resolve_model_info(&state, &model_value) {
                Ok(v) => v,
                Err(e) => return translator_translate_error(StatusCode::BAD_REQUEST, &e),
            };
            let source_format =
                match openproxy_providers::registry_utils::detect_format(&client_body) {
                    Ok(v) => v,
                    Err(e) => return translator_translate_error(StatusCode::BAD_REQUEST, &e),
                };
            let stream = client_body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let model_v = json!(model);
            let stream_v = json!(stream);
            let empty = json!({});
            // Every detectFormat source has a Rust fn; the else is unreachable
            // unless detectFormat grows a new format.
            let translated = if source_format == "openai" {
                Ok(client_body.clone())
            } else if source_format == "claude" {
                openproxy_translate::claude::claude_to_openai_request::claude_to_open_ai_request(
                    &model_v,
                    &client_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if source_format == "gemini" || source_format == "gemini-cli" {
                openproxy_translate::gemini::gemini_to_openai_request::gemini_to_open_ai_request(
                    &model_v,
                    &client_body,
                    &stream_v,
                )
            } else if source_format == "openai-responses" || source_format == "responses" {
                openproxy_translate::responses::openai_responses_request::openai_responses_to_open_ai_request(
                    &model_v,
                    &client_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if source_format == "antigravity" {
                openproxy_translate::antigravity::antigravity_to_openai_request::antigravity_to_openai_request(
                    json!(model),
                    client_body.clone(),
                    json!(stream),
                )
            } else {
                Err(format!(
                    "Translator source->openai not wired for format \"{source_format}\""
                ))
            };
            match translated {
                Ok(mut result) => {
                    if let Some(obj) = result.as_object_mut() {
                        obj.remove("_toolNameMap");
                    }
                    // Oracle step 2 result is exactly {body}
                    // (translate/route.js case 2); provider/model/
                    // sourceFormat come from step 1, which is where
                    // TranslatorPageClient reads its meta badges —
                    // step 2 consumption is result.body only.
                    Json(json!({"success": true, "result": {"body": result}})).into_response()
                }
                Err(e) => translator_translate_error(StatusCode::NOT_IMPLEMENTED, &e),
            }
        }
        3 => {
            let provider = body.get("provider").and_then(Value::as_str).unwrap_or("");
            let model = body.get("model").and_then(Value::as_str).unwrap_or("");
            if provider.is_empty() || model.is_empty() {
                return translator_translate_error(
                    StatusCode::BAD_REQUEST,
                    "provider and model required",
                );
            }
            let openai_body = body.get("body").cloned().unwrap_or_else(|| body.clone());
            // Step-1 meta provider may be a provider-node prefix
            // (e.g. `mock` for `mock/mock-model`): resolve prefix ->
            // node id like the chat path, so the target format
            // (anthropic-compatible -> claude) and the connection
            // lookup below (keyed on node id) both see the node.
            let resolved_provider =
                openproxy_core::models_util::resolve_provider_node_prefix(&state.store, provider);
            let target_format = match openproxy_providers::registry_utils::get_target_format(
                &json!(resolved_provider),
                &json!({}),
            ) {
                Ok(v) => v,
                Err(e) => return translator_translate_error(StatusCode::BAD_REQUEST, &e),
            };
            let stream = openai_body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let model_v = json!(model);
            let stream_v = json!(stream);
            let empty = json!({});
            let translated = if target_format == "openai" {
                Ok(openai_body.clone())
            } else if target_format == "claude" {
                openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                )
            } else if target_format == "gemini" {
                openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "gemini-cli" {
                openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_cli_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "openai-responses" || target_format == "responses" {
                openproxy_translate::responses::openai_responses_request::openai_to_open_ai_responses_request(&model_v, &openai_body, &stream_v, &empty, &empty)
            } else if target_format == "kiro" {
                openproxy_translate::kiro::openai_to_kiro_request::openai_to_kiro_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "ollama" {
                openproxy_translate::openai::openai_to_ollama::openai_to_ollama_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                )
            } else if target_format == "antigravity" {
                openproxy_translate::gemini::openai_to_gemini_request::openai_to_antigravity_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "commandcode" {
                openproxy_translate::openai::openai_to_commandcode::openai_to_command_code_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if target_format == "cursor" {
                openproxy_translate::openai::openai_to_cursor_request::openai_to_cursor_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                )
            } else if target_format == "vertex" {
                openproxy_translate::vertex::openai_to_vertex_request::openai_to_vertex_request(
                    &model_v,
                    &openai_body,
                    &stream_v,
                    &empty,
                    &empty,
                )
            } else if matches!(
                target_format.as_str(),
                "grok-web" | "perplexity-web" | "enally" | "nlpcloud"
            ) {
                // Oracle translateRequest: no translator registered for
                // these formats → body passes through unchanged
                // (executor transformRequest shapes it downstream).
                Ok(openai_body.clone())
            } else {
                Err(format!(
                    "Translator openai->target not wired for format \"{target_format}\""
                ))
            };
            match translated {
                Ok(mut result) => {
                    if let Some(obj) = result.as_object_mut() {
                        obj.remove("_toolNameMap");
                    }
                    // Oracle step 3 (translate/route.js): after translating,
                    // no active connection is a 400, not a successful
                    // preview with an empty URL. Same check as
                    // translator/send above.
                    let has_active = state
                        .store
                        .get_provider_connections(Some(&resolved_provider), Some(true))
                        .map(|connections| {
                            connections
                                .iter()
                                .any(|c| c.get("isActive").and_then(Value::as_bool).unwrap_or(true))
                        })
                        .unwrap_or(false);
                    if !has_active {
                        return translator_translate_error(
                            StatusCode::BAD_REQUEST,
                            &format!("No active connection for provider: {provider}"),
                        );
                    }
                    // Oracle step 3 also builds executor URL/headers/body
                    // (getExecutor(provider).buildUrl/buildHeaders/
                    // transformRequest); any throw lands in the route
                    // catch as {success:false,error} — never a 200
                    // preview with an empty URL. Rust has no generic
                    // executor; resolve the chat target for URL/headers
                    // and surface a resolve failure the same way,
                    // keeping the resolver's precise status (e.g. 501
                    // unwired provider) instead of the oracle catch's
                    // blanket 500. Result is exactly {url,headers,body}
                    // (translate/route.js case 3); TranslatorPageClient
                    // spreads it into the step-4 editor and Send reads
                    // only provider/model/body, so no targetFormat.
                    let requested = format!("{provider}/{model}");
                    let (url, headers) = match crate::resolve_chat_target(&state.store, &requested)
                    {
                        Ok(target) => {
                            let mut h = serde_json::Map::new();
                            if !target.api_key.is_empty() {
                                h.insert(
                                    "Authorization".to_string(),
                                    json!(format!("Bearer {}", target.api_key)),
                                );
                            }
                            h.insert("Content-Type".to_string(), json!("application/json"));
                            (target.url.clone(), Value::Object(h))
                        }
                        Err((status, msg)) => {
                            return translator_translate_error(status, &msg);
                        }
                    };
                    Json(json!({"success": true, "result": {"url": url, "headers": headers, "body": result}})).into_response()
                }
                Err(e) => translator_translate_error(StatusCode::NOT_IMPLEMENTED, &e),
            }
        }
        _ => translator_translate_error(StatusCode::BAD_REQUEST, "Invalid step (1-3)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kilo_filter_keeps_only_free_true_and_defaults_context() {
        let all = vec![
            json!({"id": "a", "name": "A", "isFree": true, "context_length": 128000}),
            json!({"id": "b", "name": "B", "isFree": false, "context_length": 1000}),
            json!({"id": "c", "name": "C", "isFree": true}),
            json!({"id": "d", "name": "D"}),
            json!({"id": "e", "name": "E", "isFree": 1, "context_length": 5}),
        ];
        let out = filter_kilo_free_models(&all);
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0],
            json!({"id": "a", "name": "A", "isFree": true, "context_length": 128000})
        );
        assert_eq!(out[1]["id"], json!("c"));
        assert_eq!(out[1]["context_length"], json!(0));
    }

    #[test]
    fn kilo_filter_empty_input() {
        assert!(filter_kilo_free_models(&[]).is_empty());
    }

    #[test]
    fn headroom_loopback_detection() {
        assert!(is_loopback_headroom_url("http://localhost:8787"));
        assert!(is_loopback_headroom_url("http://127.0.0.1:8787/v1"));
        assert!(is_loopback_headroom_url("http://[::1]:8787"));
        assert!(is_loopback_headroom_url("http://0.0.0.0:8787"));
        assert!(!is_loopback_headroom_url("https://example.com:8787"));
        assert!(!is_loopback_headroom_url("http://192.168.1.5:8787"));
        assert!(!is_loopback_headroom_url("not-a-url"));
        assert!(!is_loopback_headroom_url(""));
    }

    #[test]
    fn headroom_url_from_settings_defaults_and_env_unset() {
        // Ensure env does not leak into the assertion: clear then restore is
        // racy across parallel tests, so only assert the settings branch.
        let settings = json!({"headroomUrl": "http://localhost:9999"});
        assert_eq!(
            headroom_url_from_settings(&settings),
            "http://localhost:9999"
        );
        let settings = json!({"headroomUrl": "   "});
        let v = headroom_url_from_settings(&settings);
        assert!(!v.trim().is_empty());
    }

    #[test]
    fn headroom_extras_empty_shape() {
        let v = headroom_extras_empty();
        assert_eq!(v["available"], json!(["code", "ml"]));
        assert_eq!(v["installed"], json!(false));
        assert_eq!(v["version"], Value::Null);
        assert_eq!(v["extras"], json!({"code": false, "ml": false}));
    }

    #[test]
    fn headroom_python_version_parse_and_markers() {
        assert_eq!(parse_python_major_minor("Python 3.10.9"), Some((3, 10)));
        assert_eq!(parse_python_major_minor("Python 3.9.1"), Some((3, 9)));
        assert!(version_ge_310(3, 10));
        assert!(version_ge_310(3, 12));
        assert!(!version_ge_310(3, 9));
        // marker table matches oracle detect.js
        let code = HEADROOM_EXTRA_MARKERS
            .iter()
            .find(|(k, _)| *k == "code")
            .unwrap()
            .1;
        let ml = HEADROOM_EXTRA_MARKERS
            .iter()
            .find(|(k, _)| *k == "ml")
            .unwrap()
            .1;
        assert!(code.contains(&"tree-sitter"));
        assert!(ml.contains(&"torch"));
    }

    #[test]
    fn translator_load_validation() {
        assert_eq!(
            translator_validate_load(None),
            Err((
                StatusCode::BAD_REQUEST,
                "File parameter required".to_string()
            ))
        );
        assert_eq!(
            translator_validate_load(Some("")),
            Err((
                StatusCode::BAD_REQUEST,
                "File parameter required".to_string()
            ))
        );
        assert_eq!(
            translator_validate_load(Some("../etc/passwd")),
            Err((StatusCode::BAD_REQUEST, "Invalid file name".to_string()))
        );
        assert_eq!(
            translator_validate_load(Some("1_req_client.json")),
            Ok("1_req_client.json".to_string())
        );
        assert_eq!(
            translator_validate_load(Some("7_res_client.json")),
            Ok("7_res_client.json".to_string())
        );
    }

    #[test]
    fn translator_save_validation() {
        assert!(translator_validate_save(Some("1_req_client.json"), Some(&json!("x"))).is_ok());
        assert!(translator_validate_save(Some("1_req_client.json"), None).is_err());
        assert!(translator_validate_save(None, Some(&json!("x"))).is_err());
        assert_eq!(
            translator_validate_save(Some("evil.txt"), Some(&json!("x"))),
            Err((StatusCode::BAD_REQUEST, "Invalid file name".to_string()))
        );
        // Oracle: `content === undefined` fails; null content is allowed
        // (JSON null serializes to "null"). Our Option<Value> treats an
        // explicit null as Some(Null) only when the field is present
        // with a value; missing field -> None -> 400. Assert missing:
        assert!(translator_validate_save(Some("4_req_target.json"), None).is_err());
    }

    #[tokio::test]
    async fn combo_test_model_central_pipeline_errors() {
        use axum::body::to_bytes;
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let state = AppState {
            store,
            data_dir: None,
        };
        // Empty model -> 400 (UI contract).
        let resp = combos_test_model_post(
            State(state.clone()),
            Json(ComboTestModelBody { model: None }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        // Bad format / unwired provider / missing connection all run
        // through the central chat pipeline and surface as
        // 200 {ok:false, latencyMs, error} (no upstream call made:
        // resolution fails before any send).
        for model in [
            "baremodel",
            "/model",
            "someunknownprovider/model-x",
            "openai/gpt-4o-mini",
        ] {
            let resp = combos_test_model_post(
                State(state.clone()),
                Json(ComboTestModelBody {
                    model: Some(model.to_string()),
                }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "{model}");
            let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["ok"], json!(false), "{model}: {v}");
            assert!(v["latencyMs"].is_number(), "{model}: {v}");
            assert!(
                v["error"].as_str().is_some_and(|e| !e.is_empty()),
                "{model}: {v}"
            );
        }
    }

    #[tokio::test]
    async fn translator_send_validation() {
        use axum::body::to_bytes;
        use axum::http::StatusCode as HttpStatus;

        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let state = AppState {
            store,
            data_dir: None,
        };

        // Missing provider/model/body -> 400
        let resp = translator_send_post(State(state.clone()), Json(json!({}))).await;
        assert_eq!(resp.status(), HttpStatus::BAD_REQUEST);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["success"], json!(false));
        assert_eq!(v["error"], json!("provider, model, and body required"));

        // No active connection -> 400 with provider name
        let resp2 = translator_send_post(
            State(state.clone()),
            Json(json!({"provider": "ghostprovider", "model": "m1", "body": {"x": 1}})),
        )
        .await;
        assert_eq!(resp2.status(), HttpStatus::BAD_REQUEST);
        let bytes2 = to_bytes(resp2.into_body(), usize::MAX).await.unwrap();
        let v2: Value = serde_json::from_slice(&bytes2).unwrap();
        assert_eq!(v2["success"], json!(false));
        assert!(v2["error"].as_str().unwrap().contains("ghostprovider"));
    }

    #[tokio::test]
    async fn translator_translate_validation() {
        use axum::body::to_bytes;

        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let state = AppState {
            store,
            data_dir: None,
        };

        // Missing step/body -> 400 Step and body required
        let resp = translator_translate_post(State(state.clone()), Json(json!({}))).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"], json!("Step and body required"));

        // Invalid step -> 400
        let resp2 =
            translator_translate_post(State(state.clone()), Json(json!({"step": 9, "body": {}})))
                .await;
        assert_eq!(resp2.status(), StatusCode::BAD_REQUEST);
        let bytes2 = to_bytes(resp2.into_body(), usize::MAX).await.unwrap();
        let v2: Value = serde_json::from_slice(&bytes2).unwrap();
        assert_eq!(v2["error"], json!("Invalid step (1-3)"));

        // Step 3 missing provider/model -> 400
        let resp3 =
            translator_translate_post(State(state.clone()), Json(json!({"step": 3, "body": {}})))
                .await;
        assert_eq!(resp3.status(), StatusCode::BAD_REQUEST);
        let bytes3 = to_bytes(resp3.into_body(), usize::MAX).await.unwrap();
        let v3: Value = serde_json::from_slice(&bytes3).unwrap();
        assert_eq!(v3["error"], json!("provider and model required"));

        // Step 3 with provider/model but no active connection -> oracle
        // 400 (translate/route.js), not a 200 preview with empty URL.
        let resp_no_conn = translator_translate_post(
            State(state.clone()),
            Json(json!({"step": 3, "body": {"provider": "openai", "model": "gpt-4o", "messages": []}})),
        )
        .await;
        assert_eq!(resp_no_conn.status(), StatusCode::BAD_REQUEST);
        let bytes_no_conn = to_bytes(resp_no_conn.into_body(), usize::MAX)
            .await
            .unwrap();
        let v_no_conn: Value = serde_json::from_slice(&bytes_no_conn).unwrap();
        assert_eq!(v_no_conn["success"], json!(false));
        assert_eq!(
            v_no_conn["error"],
            json!("No active connection for provider: openai")
        );

        // Step 2 openai source is wired (passthrough) -> 200
        let resp4 = translator_translate_post(
            State(state.clone()),
            Json(json!({"step": 2, "body": {"model": "openai/gpt-4o", "messages": [{"role":"user","content":"hi"}]}})),
        )
        .await;
        assert_eq!(resp4.status(), StatusCode::OK);
        let bytes4 = to_bytes(resp4.into_body(), usize::MAX).await.unwrap();
        let v4: Value = serde_json::from_slice(&bytes4).unwrap();
        // Oracle step 2 result is exactly {body} — no provider/model/
        // sourceFormat extras (step 1 supplies those to the UI).
        let keys4: Vec<&str> = v4["result"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys4, vec!["body"]);

        // Step 3 with an active connection resolves URL/headers and
        // returns exactly {url,headers,body} (oracle case 3).
        state
            .store
            .create_provider_connection(
                &json!({"provider": "openai", "apiKey": "k1", "isActive": true}),
            )
            .unwrap();
        let resp_step3 = translator_translate_post(
            State(state.clone()),
            Json(json!({"step": 3, "body": {"provider": "openai", "model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}], "stream": false}})),
        )
        .await;
        assert_eq!(resp_step3.status(), StatusCode::OK);
        let bytes_step3 = to_bytes(resp_step3.into_body(), usize::MAX).await.unwrap();
        let v_step3: Value = serde_json::from_slice(&bytes_step3).unwrap();
        assert_eq!(v_step3["success"], json!(true));
        let mut keys_step3: Vec<&str> = v_step3["result"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys_step3.sort_unstable();
        assert_eq!(keys_step3, vec!["body", "headers", "url"]);
        assert!(
            v_step3["result"]["url"]
                .as_str()
                .is_some_and(|u| !u.is_empty()),
            "step3 url: {v_step3}"
        );

        // Step 3 with an active connection but an unwired/unknown
        // provider: resolve failure is an error envelope with the
        // resolver's precise status, not a 200 preview carrying
        // url:"" + headers {"x-resolve-error": ...} (oracle executor
        // throws land in {success:false,error}).
        state
            .store
            .create_provider_connection(
                &json!({"provider": "ghostprovider", "apiKey": "k2", "isActive": true}),
            )
            .unwrap();
        let resp_ghost = translator_translate_post(
            State(state.clone()),
            Json(json!({"step": 3, "body": {"provider": "ghostprovider", "model": "m1", "messages": [], "stream": false}})),
        )
        .await;
        assert_eq!(resp_ghost.status(), StatusCode::NOT_IMPLEMENTED);
        let bytes_ghost = to_bytes(resp_ghost.into_body(), usize::MAX).await.unwrap();
        let v_ghost: Value = serde_json::from_slice(&bytes_ghost).unwrap();
        assert_eq!(v_ghost["success"], json!(false));
        assert!(
            v_ghost["error"]
                .as_str()
                .is_some_and(|e| e.contains("ghostprovider")),
            "ghost error: {v_ghost}"
        );
        assert!(v_ghost.get("result").is_none(), "no preview: {v_ghost}");

        // Step 1 succeeds with provider/model in body-in-body
        let resp5 = translator_translate_post(
            State(state.clone()),
            Json(json!({"step": 1, "body": {"model": "openai/gpt-4o", "messages": [{"role": "user", "content": "hi"}]}})),
        )
        .await;
        assert_eq!(resp5.status(), StatusCode::OK);
        let bytes5 = to_bytes(resp5.into_body(), usize::MAX).await.unwrap();
        let v5: Value = serde_json::from_slice(&bytes5).unwrap();
        assert_eq!(v5["success"], json!(true));
        assert_eq!(v5["result"]["provider"], json!("openai"));
    }

    #[tokio::test]
    async fn translator_prefix_model_resolves_node_for_step3_and_send() {
        use axum::body::to_bytes;

        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        let state = AppState {
            store,
            data_dir: None,
        };
        // OpenAI-compatible node with prefix `mock`; the connection
        // keys on the node id, while step-1 meta reports provider
        // `mock` for model `mock/mock-model` (chat via the prefix
        // already worked; translator step 3/send must too).
        state
            .store
            .create_provider_node(&json!({
                "id": "openai-compatible-mocknode",
                "type": "openai-compatible",
                "name": "Mock",
                "prefix": "mock",
                "apiType": "chat",
                "baseUrl": "http://127.0.0.1:9/v1",
            }))
            .unwrap();
        state
            .store
            .create_provider_connection(&json!({
                "provider": "openai-compatible-mocknode",
                "apiKey": "mock-key",
                "isActive": true,
                "providerSpecificData": {"baseUrl": "http://127.0.0.1:9/v1"},
            }))
            .unwrap();

        let resp = translator_translate_post(
            State(state.clone()),
            Json(json!({"step": 3, "body": {"provider": "mock", "model": "mock-model", "messages": [{"role": "user", "content": "hi"}], "stream": false}})),
        )
        .await;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::OK, "step3 prefix: {v}");
        assert_eq!(v["success"], json!(true), "step3 prefix: {v}");
        assert!(
            v["result"]["url"]
                .as_str()
                .is_some_and(|u| u.contains("/v1/chat/completions")),
            "step3 prefix url: {v}"
        );

        // Send with the prefix provider must get past the connection
        // check (it then fails to reach the dead upstream, which is
        // a different error than "No active connection").
        let resp_send = translator_send_post(
            State(state),
            Json(json!({"provider": "mock", "model": "mock-model", "body": {"messages": [{"role": "user", "content": "hi"}], "stream": false}})),
        )
        .await;
        let bytes_send = to_bytes(resp_send.into_body(), usize::MAX).await.unwrap();
        let v_send: Value = serde_json::from_slice(&bytes_send)
            .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes_send).into_owned()}));
        assert!(
            !v_send.to_string().contains("No active connection"),
            "send prefix: {v_send}"
        );
    }
}
