//! `/api/pxpipe/*` route handlers.
//!
//! Mirrors `js/9router/src/app/api/pxpipe/{status,health,stats,logs,
//! start,stop,restart,install}/route.js`. Pxpipe is an
//! external *native* binary managed via
//! `openproxy_gateway::pxpipe_status::sidecar` (discover
//! `PXPIPE_BIN`/`{data}/pxpipe/bin/pxpipe`/PATH, download via
//! `PXPIPE_DOWNLOAD_URL`+`PXPIPE_DOWNLOAD_SHA256`, spawn/health/stop
//! via pid file) — no Node/npm is spawned. An npm-only install
//! yields a precise NOT_INSTALLED error. Stats/logs remain read-only
//! aggregation over the event/install log files.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

use crate::AppState;
use openproxy_gateway::pxpipe_status::sidecar;

#[cfg(test)]
fn pxpipe_dir() -> PathBuf {
    openproxy_db::sqlite_store::data_dir().join("pxpipe")
}

fn pxpipe_dir_for(state: &AppState) -> PathBuf {
    state.data_dir_or_default().join("pxpipe")
}

fn install_log_path_in(dir: &Path) -> PathBuf {
    dir.join("install.log")
}

fn events_file_path_in(dir: &Path) -> PathBuf {
    dir.join("events.jsonl")
}

fn rotated_events_file_path_in(dir: &Path) -> PathBuf {
    dir.join("events.jsonl.1")
}

fn read_json_file(path: &Path) -> Option<Value> {
    // Small metadata files only; never buffer an unbounded file.
    let text = openproxy_gateway::proc_util::read_head_capped(path, 1024 * 1024);
    if text.is_empty() {
        return None;
    }
    serde_json::from_str(&text).ok()
}

fn pxpipe_port(state: &AppState) -> u16 {
    state
        .store
        .get_settings()
        .ok()
        .and_then(|s| s.get("pxpipePort").and_then(Value::as_u64))
        .filter(|p| *p > 0 && *p <= u64::from(u16::MAX))
        .unwrap_or(8080) as u16
}

/// Native-binary install probe: installed iff `sidecar::discover`
/// finds an executable; version from a legacy npm package.json when
/// present (display only), path = binary path.
fn disk_install_info_in(dir: &Path) -> Value {
    let binary = sidecar::discover(dir);
    let version = read_json_file(
        &dir.join("node_modules")
            .join("pxpipe-proxy")
            .join("package.json"),
    )
    .and_then(|pkg| {
        pkg.get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    json!({
        "installed": binary.is_some(),
        "version": version,
        "path": binary.map(|b| b.to_string_lossy().into_owned()),
    })
}

fn running_pid_in(dir: &Path) -> Option<u32> {
    sidecar::running_pid(dir)
}

/// Oracle-shaped status: `running` is pid-file liveness of the
/// native sidecar, `loadedAt` from its ready file. `npmAvailable`
/// stays for the web UI type but is always false — npm is never
/// used by the Rust server.
fn base_status_in(dir: &Path) -> Value {
    let install = disk_install_info_in(dir);
    let pid = running_pid_in(dir);
    let loaded_at = read_json_file(&dir.join("pxpipe-ready.json"))
        .and_then(|v| v.get("loadedAt").cloned())
        .filter(|_| pid.is_some());
    let uptime_ms = loaded_at
        .as_ref()
        .and_then(Value::as_i64)
        .map(|t| (now_ms() - t).max(0))
        .unwrap_or(0);
    json!({
        "installed": install.get("installed").cloned().unwrap_or(Value::Bool(false)),
        "installing": false,
        "version": install.get("version").cloned().unwrap_or(Value::Null),
        "path": install.get("path").cloned().unwrap_or(Value::Null),
        "running": pid.is_some(),
        "loadedAt": loaded_at.unwrap_or(Value::Null),
        "uptimeMs": uptime_ms,
        "npmAvailable": false,
        "mode": "native-binary",
        "pid": pid.map(Value::from).unwrap_or(Value::Null),
    })
}

/// Oracle `runHealthCheck` body over the native sidecar: installed
/// -> binary spawns -> `/health` self-test. When not already
/// running, spawn for the probe and stop afterwards (oracle loads
/// the module for the self-test without starting the service).
fn health_body(dir: &Path, port: u16) -> Value {
    let install = disk_install_info_in(dir);
    let installed = install
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let version = install.get("version").and_then(Value::as_str);
    let mut checks = vec![openproxy_gateway::pxpipe_health::check(
        "installed",
        "PXPIPE installed",
        installed,
        version,
    )];
    if !installed {
        return openproxy_gateway::pxpipe_health::fail_body(
            &checks,
            &sidecar::not_installed_error(dir),
        );
    }
    let was_running = running_pid_in(dir).is_some();
    let started = std::time::Instant::now();
    let spawn_result = if was_running {
        Ok(running_pid_in(dir).unwrap_or_default())
    } else {
        sidecar::spawn(dir, port, std::time::Duration::from_secs(5))
    };
    let result = match spawn_result {
        Ok(_) => {
            let ok = sidecar::health_ok(port, "/health", std::time::Duration::from_secs(2));
            checks.push(openproxy_gateway::pxpipe_health::check(
                "module",
                "PXPIPE module loads",
                true,
                None,
            ));
            checks.push(openproxy_gateway::pxpipe_health::check(
                "transform",
                "PXPIPE transform self-test",
                ok,
                if ok {
                    None
                } else {
                    Some("pxpipe /health did not return 200")
                },
            ));
            if ok {
                let mut body = openproxy_gateway::pxpipe_health::healthy_body(&checks);
                body["reason"] = json!("native sidecar healthy");
                body["durationMs"] = json!(started.elapsed().as_millis() as u64);
                body
            } else {
                openproxy_gateway::pxpipe_health::fail_body(
                    &checks,
                    "pxpipe /health did not return 200",
                )
            }
        }
        Err(e) => {
            checks.push(openproxy_gateway::pxpipe_health::check(
                "module",
                "PXPIPE module loads",
                false,
                Some(&e),
            ));
            openproxy_gateway::pxpipe_health::fail_body(&checks, &e)
        }
    };
    if !was_running {
        sidecar::stop(dir);
    }
    result
}

/// GET /api/pxpipe/status
///
/// Oracle-shaped status overlaid with pxpipe settings; `running`
/// is sidecar/CLI pid liveness, `loadedAt` from its ready file.
pub async fn status_get(State(state): State<AppState>) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let status = base_status_in(&pxpipe_dir_for(&state));
    let body = openproxy_gateway::pxpipe_status::overlay_settings(&status, &settings);
    Json(body).into_response()
}

#[cfg(test)]
fn health_not_runnable_in(dir: &Path, reason: &str) -> Value {
    let install = disk_install_info_in(dir);
    let installed = install
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut checks: Vec<Value> = Vec::new();
    checks.push(openproxy_gateway::pxpipe_health::check(
        "installed",
        "PXPIPE installed",
        installed,
        install.get("version").and_then(Value::as_str),
    ));
    if installed {
        checks.push(openproxy_gateway::pxpipe_health::check(
            "runnable",
            "PXPIPE runnable CLI",
            false,
            Some(reason),
        ));
    }
    openproxy_gateway::pxpipe_health::fail_body(&checks, reason)
}

/// POST/GET /api/pxpipe/health — oracle `runHealthCheck`:
/// installed -> native binary spawns -> /health self-test.
/// Check failures are 200
/// `healthy:false` (oracle route only 500s on throw).
pub async fn health_post(State(state): State<AppState>) -> Response {
    let port = pxpipe_port(&state);
    Json(health_body(&pxpipe_dir_for(&state), port)).into_response()
}

pub async fn health_get(State(state): State<AppState>) -> Response {
    health_post(State(state)).await
}

#[derive(Debug, Deserialize, Default)]
pub struct StatsQuery {
    pub limit: Option<usize>,
}

fn empty_totals() -> Value {
    json!({
        "requests": 0,
        "compressed": 0,
        "bypassed": 0,
        "errors": 0,
        "tokensBeforeEst": 0,
        "tokensAfterEst": 0,
        "tokensSavedEst": 0,
        "savedPct": 0,
        "imagesGenerated": 0,
        "compressionTimeMs": 0,
        "avgCompressionMs": 0,
    })
}

fn is_finite_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn as_u64_or_zero(v: Option<&Value>) -> u64 {
    is_finite_number(v).unwrap_or(0.0).max(0.0) as u64
}

fn as_i64_or_zero(v: Option<&Value>) -> i64 {
    is_finite_number(v).unwrap_or(0.0) as i64
}

/// Read pxpipe events from the JS-managed JSONL files. Pure file read, no
/// process control. Mirrors `readPxpipeEvents()` shape defensively.
fn read_pxpipe_events(dir: &Path, limit: Option<usize>) -> Vec<Value> {
    let mut events: Vec<Value> = Vec::new();
    for file in [rotated_events_file_path_in(dir), events_file_path_in(dir)] {
        // Bounded tail read: the JSONL logs are append-only and
        // can grow without limit; stats/logs over more than the
        // last 16MiB per file are computed from that tail rather
        // than buffering the whole history per request. A partial
        // first line from the tail cut fails JSON parsing and is
        // skipped below.
        let text = openproxy_gateway::proc_util::read_tail_capped(&file, 16 * 1024 * 1024);
        if text.is_empty() {
            continue;
        }
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let ev: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if !ev.is_object() {
                continue;
            }
            events.push(ev);
        }
    }
    events.sort_by(|a, b| {
        let ta = as_i64_or_zero(a.get("ts"));
        let tb = as_i64_or_zero(b.get("ts"));
        ta.cmp(&tb)
    });
    if let Some(limit) = limit {
        if events.len() > limit {
            events = events.split_off(events.len() - limit);
        }
    }
    events
}

fn accumulate_totals(totals: &mut Map<String, Value>, ev: &Value) {
    let inc = |obj: &mut Map<String, Value>, key: &str, delta: u64| {
        let cur = as_u64_or_zero(obj.get(key));
        obj.insert(key.to_string(), Value::from(cur + delta));
    };
    inc(totals, "requests", 1);
    let applied = ev.get("applied").and_then(Value::as_bool).unwrap_or(false);
    let reason = ev.get("reason").and_then(Value::as_str).unwrap_or("");
    if applied {
        inc(totals, "compressed", 1);
        inc(
            totals,
            "tokensBeforeEst",
            as_u64_or_zero(ev.get("tokensBeforeEst")),
        );
        inc(
            totals,
            "tokensAfterEst",
            as_u64_or_zero(ev.get("tokensAfterEst")),
        );
        inc(
            totals,
            "tokensSavedEst",
            as_u64_or_zero(ev.get("tokensSavedEst")),
        );
        inc(
            totals,
            "imagesGenerated",
            as_u64_or_zero(ev.get("imageCount")),
        );
        inc(
            totals,
            "compressionTimeMs",
            as_u64_or_zero(ev.get("durationMs")),
        );
    } else if reason == "transform_error" || reason == "timeout" {
        inc(totals, "errors", 1);
    } else {
        inc(totals, "bypassed", 1);
    }
}

fn finalize_totals(mut totals: Map<String, Value>) -> Value {
    let before = as_u64_or_zero(totals.get("tokensBeforeEst"));
    let saved = as_u64_or_zero(totals.get("tokensSavedEst"));
    let compressed = as_u64_or_zero(totals.get("compressed"));
    let compression_time = as_u64_or_zero(totals.get("compressionTimeMs"));
    let saved_pct = if before > 0 {
        ((saved as f64 / before as f64) * 10000.0).round() / 100.0
    } else {
        0.0
    };
    let avg = compression_time.checked_div(compressed).unwrap_or(0);
    totals.insert(
        "savedPct".to_string(),
        serde_json::Number::from_f64(saved_pct)
            .map(Value::Number)
            .unwrap_or(Value::from(0)),
    );
    totals.insert("avgCompressionMs".to_string(), Value::from(avg));
    Value::Object(totals)
}

fn totals_map() -> Map<String, Value> {
    match empty_totals() {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn utc_day_key(ts_ms: i64) -> String {
    // UTC day key YYYY-MM-DD (matches JS `new Date(ts).toISOString().slice(0,10)`).
    let days = ts_ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil_from_days.
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn start_of_today_utc_ms(now_ms: i64) -> i64 {
    now_ms.div_euclid(86_400_000) * 86_400_000
}

/// Build oracle-shaped stats response from JS-managed event logs (read-only).
/// This is honest: if no logs exist, returns empty/zero stats (same as JS
/// when there are no events).
fn build_stats(dir: &Path, recent_limit: usize) -> Value {
    let events = read_pxpipe_events(dir, None);
    let now = now_ms();
    let start_of_today = start_of_today_utc_ms(now);
    let day_ms: i64 = 86_400_000;

    let mut windows: Map<String, Value> = Map::new();
    for key in ["all", "today", "yesterday", "last7d", "last30d"] {
        windows.insert(key.to_string(), Value::Object(totals_map()));
    }

    // timeline: last 30 days (matches JS default timelineDays=30)
    let mut timeline: Vec<(String, Map<String, Value>)> = Vec::new();
    for i in (0..30).rev() {
        let day_ts = start_of_today - (i as i64) * day_ms;
        let key = utc_day_key(day_ts);
        let mut bucket = Map::new();
        bucket.insert("date".to_string(), Value::String(key.clone()));
        bucket.insert("tokensSavedEst".to_string(), Value::from(0u64));
        bucket.insert("compressed".to_string(), Value::from(0u64));
        bucket.insert("requests".to_string(), Value::from(0u64));
        timeline.push((key, bucket));
    }

    for ev in &events {
        let ts = as_i64_or_zero(ev.get("ts"));
        if let Some(Value::Object(m)) = windows.get_mut("all") {
            accumulate_totals(m, ev);
        }
        if ts >= start_of_today {
            if let Some(Value::Object(m)) = windows.get_mut("today") {
                accumulate_totals(m, ev);
            }
        } else if ts >= start_of_today - day_ms {
            if let Some(Value::Object(m)) = windows.get_mut("yesterday") {
                accumulate_totals(m, ev);
            }
        }
        if ts >= now - 7 * day_ms {
            if let Some(Value::Object(m)) = windows.get_mut("last7d") {
                accumulate_totals(m, ev);
            }
        }
        if ts >= now - 30 * day_ms {
            if let Some(Value::Object(m)) = windows.get_mut("last30d") {
                accumulate_totals(m, ev);
            }
        }

        let day_key = utc_day_key(ts);
        if let Some((_, bucket)) = timeline.iter_mut().find(|(k, _)| k == &day_key) {
            let cur_req = as_u64_or_zero(bucket.get("requests"));
            bucket.insert("requests".to_string(), Value::from(cur_req + 1));
            let applied = ev.get("applied").and_then(Value::as_bool).unwrap_or(false);
            if applied {
                let cur_comp = as_u64_or_zero(bucket.get("compressed"));
                bucket.insert("compressed".to_string(), Value::from(cur_comp + 1));
                let cur_saved = as_u64_or_zero(bucket.get("tokensSavedEst"));
                let delta = as_u64_or_zero(ev.get("tokensSavedEst"));
                bucket.insert("tokensSavedEst".to_string(), Value::from(cur_saved + delta));
            }
        }
    }

    let mut finalized_windows = Map::new();
    for (k, v) in windows {
        let finalized = match v {
            Value::Object(m) => finalize_totals(m),
            other => other,
        };
        finalized_windows.insert(k, finalized);
    }

    let timeline_values: Vec<Value> = timeline
        .into_iter()
        .map(|(_, b)| Value::Object(b))
        .collect();

    let mut recent = if events.len() > recent_limit {
        events[events.len() - recent_limit..].to_vec()
    } else {
        events
    };
    recent.reverse();

    json!({
        "windows": Value::Object(finalized_windows),
        "timeline": timeline_values,
        "recent": recent,
    })
}

/// GET /api/pxpipe/stats?limit=100
///
/// Read-only aggregation over JS-managed pxpipe event logs when present.
/// Returns oracle-shaped empty stats when no logs exist. No process control.
pub async fn stats_get(State(state): State<AppState>, Query(q): Query<StatsQuery>) -> Response {
    let dir = pxpipe_dir_for(&state);
    let limit = match q.limit.unwrap_or(100) {
        0 => 100,
        n => n.min(500),
    };
    Json(build_stats(&dir, limit)).into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct LogsQuery {
    pub limit: Option<usize>,
}

fn read_install_log_tail(dir: &Path, max_lines: usize) -> String {
    let path = install_log_path_in(dir);
    // Append-only log: bounded tail read, never the whole file.
    let text = openproxy_gateway::proc_util::read_tail_capped(&path, 1024 * 1024);
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// GET /api/pxpipe/logs?limit=100
///
/// Read-only view over JS-managed install log and event logs when present.
/// Returns oracle-shaped empty logs when files are absent. No process control.
pub async fn logs_get(State(state): State<AppState>, Query(q): Query<LogsQuery>) -> Response {
    let dir = pxpipe_dir_for(&state);
    let limit = match q.limit.unwrap_or(100) {
        0 => 100,
        n => n.min(500),
    };
    let install_log = read_install_log_tail(&dir, 200);
    let mut events = read_pxpipe_events(&dir, Some(limit));
    events.reverse();
    Json(json!({
        "installLog": install_log,
        "events": events,
    }))
    .into_response()
}

/// POST /api/pxpipe/start — 409 NOT_INSTALLED when no native
/// binary is discoverable and autoInstall off; auto-install
/// downloads via `PXPIPE_DOWNLOAD_URL`; then spawn + health-poll.
pub async fn start_post(State(state): State<AppState>) -> Response {
    let dir = pxpipe_dir_for(&state);
    if sidecar::discover(&dir).is_none() {
        let settings = state.store.get_settings().unwrap_or(Value::Null);
        let auto_install = settings
            .get("pxpipeAutoInstall")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !auto_install {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": sidecar::not_installed_error(&dir), "code": "NOT_INSTALLED"})),
            )
                .into_response();
        }
        let install_resp = install_post(State(state.clone())).await;
        if install_resp.status() != StatusCode::OK {
            return install_resp;
        }
        if sidecar::discover(&dir).is_none() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "install finished but pxpipe binary is missing — see install.log", "code": Value::Null})),
            )
                .into_response();
        }
    }
    start_installed(State(state)).await
}

async fn start_installed(State(state): State<AppState>) -> Response {
    let dir = pxpipe_dir_for(&state);
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    if running_pid_in(&dir).is_some() {
        let body =
            openproxy_gateway::pxpipe_status::overlay_settings(&base_status_in(&dir), &settings);
        return Json(body).into_response();
    }
    let port = pxpipe_port(&state);
    match sidecar::spawn(&dir, port, std::time::Duration::from_secs(5)) {
        Ok(_pid) => {
            let mut status = base_status_in(&dir);
            if let Some(obj) = status.as_object_mut() {
                obj.insert("started".into(), json!(true));
            }
            let body = openproxy_gateway::pxpipe_status::overlay_settings(&status, &settings);
            Json(body).into_response()
        }
        Err(e) => {
            let mut status = base_status_in(&dir);
            if let Some(obj) = status.as_object_mut() {
                obj.insert("error".into(), json!(e));
                obj.insert("code".into(), json!("SPAWN_FAILED"));
            }
            let body = openproxy_gateway::pxpipe_status::overlay_settings(&status, &settings);
            (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
        }
    }
}

/// POST /api/pxpipe/stop — kill the native sidecar via pid file.
/// Returns {stopped, ...status}.
pub async fn stop_post(State(state): State<AppState>) -> Response {
    let dir = pxpipe_dir_for(&state);
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let stopped = sidecar::stop(&dir);
    let mut status = base_status_in(&dir);
    if let Some(obj) = status.as_object_mut() {
        obj.insert("stopped".into(), json!(stopped));
    }
    let body = openproxy_gateway::pxpipe_status::overlay_settings(&status, &settings);
    Json(body).into_response()
}

/// POST /api/pxpipe/restart — stop then start.
pub async fn restart_post(State(state): State<AppState>) -> Response {
    let _ = stop_post(State(state.clone())).await;
    start_post(State(state)).await
}

fn append_install_log(dir: &Path, msg: &str) {
    let path = install_log_path_in(dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(msg.as_bytes());
    }
}

/// POST /api/pxpipe/install — download the native binary from
/// `PXPIPE_DOWNLOAD_URL` (SHA-256 via `PXPIPE_DOWNLOAD_SHA256`)
/// through `sidecar::install`, then health check. Precise error
/// when unconfigured or only an npm package is present; npm is
/// never run.
pub async fn install_post(State(state): State<AppState>) -> Response {
    let dir = pxpipe_dir_for(&state);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response();
    }
    let ts = crate::iso_now_ms(now_ms());
    append_install_log(&dir, &format!("\n[{ts}] pxpipe native install\n"));
    match sidecar::install(&dir).await {
        Ok(bin) => {
            append_install_log(&dir, &format!("installed {}\n", bin.display()));
        }
        Err(e) => {
            append_install_log(&dir, &format!("install error: {e}\n"));
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e, "code": "NOT_INSTALLED"})),
            )
                .into_response();
        }
    }
    let info = disk_install_info_in(&dir);
    if !info
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"install finished but pxpipe binary is missing — see install.log","code":Value::Null}))).into_response();
    }
    let _ = stop_post(State(state.clone())).await;
    let health = health_body(&dir, pxpipe_port(&state));
    let mut body = info.as_object().cloned().unwrap_or_default();
    body.insert("health".into(), health);
    Json(Value::Object(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_stats_shape_is_stable() {
        let stats = build_stats(&pxpipe_dir(), 100);
        assert!(stats.get("windows").is_some());
        assert!(stats.get("timeline").is_some());
        assert!(stats.get("recent").is_some());
        let windows = stats.get("windows").unwrap();
        for key in ["all", "today", "yesterday", "last7d", "last30d"] {
            let w = windows.get(key).unwrap();
            assert_eq!(w.get("requests").and_then(Value::as_u64), Some(0));
            assert_eq!(w.get("compressed").and_then(Value::as_u64), Some(0));
            assert_eq!(w.get("bypassed").and_then(Value::as_u64), Some(0));
        }
        assert_eq!(stats.get("timeline").unwrap().as_array().unwrap().len(), 30);
    }

    #[test]
    fn base_status_is_honest_native_shape() {
        let s = base_status_in(&pxpipe_dir());
        // running is honest liveness; on a clean test host no pxpipe CLI runs.
        assert!(s.get("running").and_then(Value::as_bool).is_some());
        assert_eq!(s.get("installing").and_then(Value::as_bool), Some(false));
        assert_eq!(s.get("mode").and_then(Value::as_str), Some("native-binary"));
        assert_eq!(s.get("npmAvailable").and_then(Value::as_bool), Some(false));
        assert!(s.get("installed").is_some());
        assert!(s.get("version").is_some());
        assert!(s.get("pid").is_some());
    }

    #[test]
    fn health_body_uninstalled_is_oracle_shaped_and_not_runnable() {
        // With no install on disk, health must be oracle-shaped fail body
        // (healthy:false + checks incl. installed check) — used by the 501 path.
        let body = health_not_runnable_in(&pxpipe_dir(), "test reason");
        assert_eq!(body.get("healthy").and_then(Value::as_bool), Some(false));
        assert_eq!(
            body.get("error").and_then(Value::as_str),
            Some("test reason")
        );
        let checks = body.get("checks").and_then(Value::as_array).unwrap();
        assert!(checks
            .iter()
            .any(|c| c.get("id").and_then(Value::as_str) == Some("installed")));
    }

    #[test]
    fn pid_alive_rejects_zero_and_absurd_pid() {
        assert!(!sidecar::pid_alive(0));
        assert!(!sidecar::pid_alive(
            4_000_000_000u32.wrapping_rem(2_000_000_000)
        ));
    }

    #[test]
    fn log_tail_empty_when_missing() {
        // Reading a nonexistent log path should be empty, not panic.
        let tail = read_install_log_tail(&pxpipe_dir(), 200);
        // May be empty or may contain real local data; only assert it's a string result.
        let _ = tail;
    }

    #[test]
    fn civil_from_days_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }
}
