//! `/api/usage/*` route handlers.
//!
//! Oracles (9router JS):
//! - `js/9router/src/app/api/usage/stats/route.js`
//! - `js/9router/src/app/api/usage/history/route.js`
//! - `js/9router/src/app/api/usage/chart/route.js`
//! - `js/9router/src/app/api/usage/logs/route.js`
//! - `js/9router/src/app/api/usage/request-logs/route.js`
//! - `js/9router/src/app/api/usage/request-details/route.js`
//! - `js/9router/src/app/api/usage/providers/route.js`
//! - `js/9router/src/app/api/usage/stream/route.js`
//! - `js/9router/src/app/api/usage/[connectionId]/route.js`
//! - `js/9router/src/app/api/usage/[connectionId]/claude-reset/route.js`
//! - `js/9router/src/app/api/usage/[connectionId]/codex-reset-credits/route.js`
//! - `js/9router/src/lib/db/repos/usageRepo.js` (getUsageStats/getChartData/getRecentLogs shapes)
//!
//! Stats/history/chart/logs are aggregated from request-detail rows
//! persisted in kv scope `usageDetails` (written by the `/v1` handlers
//! after each proxied call, see [`record_request_detail`]). With no
//! rows they return empty/zero ORACLE-shaped payloads (validation
//! preserved) — no fake usage is invented.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
};
use openproxy_core::upstream_body::{
    read_body_capped, read_json_capped, read_text_capped, MAX_UPSTREAM_BODY_BYTES,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::AppState;

const VALID_PERIODS: &[&str] = &["today", "24h", "7d", "30d", "60d", "all"];

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

fn is_valid_period(period: &str) -> bool {
    VALID_PERIODS.contains(&period)
}

fn parse_period(query: &HashMap<String, String>, default: &str) -> Result<String, Response> {
    let period = query
        .get("period")
        .map(String::as_str)
        .unwrap_or(default)
        .to_string();
    if !is_valid_period(&period) {
        return Err(err(StatusCode::BAD_REQUEST, "Invalid period"));
    }
    Ok(period)
}

fn empty_stats_body() -> Value {
    json!({
        "totalRequests": 0,
        "totalPromptTokens": 0,
        "totalCompletionTokens": 0,
        "totalCachedTokens": 0,
        "totalCost": 0,
        "byProvider": {},
        "byModel": {},
        "byAccount": {},
        "byApiKey": {},
        "byEndpoint": {},
        "last10Minutes": [
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0},
            {"requests":0,"promptTokens":0,"completionTokens":0,"cost":0}
        ],
        "pending": {"byModel": {}, "byAccount": {}},
        "activeRequests": [],
        "recentRequests": [],
        "errorProvider": ""
    })
}

// ---- time helpers (UTC, no chrono dep) ----------------------------------------

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn civil_from_days_pub(z: i64) -> (i64, u32, u32) {
    civil_from_days(z)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

fn month_short(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

fn label_day(days: i64) -> String {
    let (_y, m, d) = civil_from_days(days);
    format!("{} {}", month_short(m), d)
}

fn label_hour_of_day(hour: u32) -> String {
    format!("{:02}:00", hour % 24)
}

fn zero_bucket(label: String) -> Value {
    json!({"label": label, "tokens": 0, "cost": 0, "requests": 0})
}

fn chart_zero_fill(period: &str) -> Value {
    match period {
        "today" | "24h" => {
            let now = now_unix_secs();
            let start = if period == "today" {
                now - now.rem_euclid(86_400)
            } else {
                now - 24 * 3600
            };
            let buckets: Vec<Value> = (0..24)
                .map(|i| {
                    let ts = start + i * 3600;
                    let hour = (ts.rem_euclid(86_400) / 3600) as u32;
                    zero_bucket(label_hour_of_day(hour))
                })
                .collect();
            Value::Array(buckets)
        }
        "7d" | "30d" | "60d" => {
            let count: i64 = match period {
                "7d" => 7,
                "30d" => 30,
                _ => 60,
            };
            let today_days = now_unix_secs().div_euclid(86_400);
            let start = today_days - (count - 1);
            let buckets: Vec<Value> = (0..count)
                .map(|i| zero_bucket(label_day(start + i)))
                .collect();
            Value::Array(buckets)
        }
        "all" => Value::Array(Vec::new()),
        _ => Value::Array(Vec::new()),
    }
}

// ---- request details ----------------------------------------------------------

#[derive(serde::Deserialize, Default)]
pub struct RequestDetailsQuery {
    pub page: Option<String>,
    #[serde(rename = "pageSize")]
    pub page_size: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    #[serde(rename = "connectionId")]
    pub connection_id: Option<String>,
    #[serde(rename = "accountId")]
    pub account_id: Option<String>,
    #[serde(rename = "apiKeyId")]
    pub api_key_id: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "startDate")]
    pub start_date: Option<String>,
    #[serde(rename = "endDate")]
    pub end_date: Option<String>,
}

pub const USAGE_DETAILS_SCOPE: &str = "usageDetails";

/// Persist one proxied-request detail row (best-effort stats input).
/// Keyed by new UUID so concurrent `/v1` writes never collide.
pub fn record_request_detail(
    store: &openproxy_db::sqlite_store::SqliteStore,
    detail: &Value,
) -> Result<(), String> {
    let key = openproxy_db::sqlite_store::new_uuid_v4();
    let mut d = detail.clone();
    if let Some(obj) = d.as_object_mut() {
        obj.entry("id".to_string())
            .or_insert(Value::String(key.clone()));
    }
    // One group-committed transaction: kv row (error propagates,
    // as before) + best-effort mirrors into JS/oracle tables
    // when present. Returns only after the row commits, so
    // shutdown has no queued usage left to flush.
    store.record_usage_detail(&key, &d)
}

fn detail_num(d: &Value, key: &str) -> f64 {
    d.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn detail_str<'a>(d: &'a Value, key: &str) -> &'a str {
    d.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Timestamp parsing for persisted rows: ISO strings sort/compare
/// lexicographically; numeric unix-ms numbers are normalized to the
/// same string form used by `record_request_detail` callers.
pub fn detail_timestamp_ms(d: &Value) -> i64 {
    if let Some(n) = d.get("timestampMs").and_then(Value::as_i64) {
        return n;
    }
    if let Some(n) = d.get("timestamp").and_then(Value::as_i64) {
        // Heuristic: seconds vs millis by magnitude.
        return if n > 0 && n < 10_000_000_000 {
            n * 1000
        } else {
            n
        };
    }
    parse_iso_ms(detail_str(d, "timestamp")).unwrap_or(0)
}

pub fn parse_iso_ms(s: &str) -> Option<i64> {
    // YYYY-MM-DDTHH:MM:SS[.fff]Z (and offsets ignored beyond Z/+00:00 style tails)
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |i: usize, n: usize| s.get(i..i + n)?.parse::<i64>().ok();
    let y = num(0, 4)?;
    let mo = num(5, 2)?;
    let d = num(8, 2)?;
    let h = num(11, 2)?;
    let mi = num(14, 2)?;
    let sec = num(17, 2)?;
    let days = days_from_civil(y, mo as u32, d as u32);
    Some((((days * 24 + h) * 60 + mi) * 60 + sec) * 1000)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn period_cutoff_ms(period: &str, now_ms: i64) -> Option<i64> {
    let day_ms = 86_400_000_i64;
    match period {
        "today" => Some(now_ms - now_ms.rem_euclid(day_ms)),
        "24h" => Some(now_ms - day_ms),
        "7d" => Some(now_ms - 7 * day_ms),
        "30d" => Some(now_ms - 30 * day_ms),
        "60d" => Some(now_ms - 60 * day_ms),
        _ => None,
    }
}

/// Counter number shape: integral values serialize as integers.
fn counter_num(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// Add one row's `(prompt, completion, cached, cost)` to `map[key]`.
///
/// Hot path (one call per row per dimension, over every persisted
/// usage row): the hit path allocates nothing — borrowed-key lookup,
/// in-place slot updates, and `extra` is only built on insert. The
/// previous version allocated the owned entry key, five owned field
/// keys, and the whole `extra` object per call, then discarded them.
fn add_counter(
    map: &mut serde_json::Map<String, Value>,
    key: &str,
    nums: (f64, f64, f64, f64),
    extra: impl FnOnce() -> Value,
) {
    let (prompt, completion, cached, cost) = nums;
    if let Some(o) = map.get_mut(key).and_then(Value::as_object_mut) {
        let inc = |o: &mut serde_json::Map<String, Value>, k: &str, v: f64| {
            if let Some(slot) = o.get_mut(k) {
                *slot = counter_num(slot.as_f64().unwrap_or(0.0) + v);
            }
        };
        inc(o, "requests", 1.0);
        inc(o, "promptTokens", prompt);
        inc(o, "completionTokens", completion);
        inc(o, "cachedTokens", cached);
        inc(o, "cost", cost);
        return;
    }
    let mut m = serde_json::Map::new();
    m.insert("requests".into(), json!(1));
    m.insert("promptTokens".into(), counter_num(prompt));
    m.insert("completionTokens".into(), counter_num(completion));
    m.insert("cachedTokens".into(), counter_num(cached));
    m.insert("cost".into(), counter_num(cost));
    if let Value::Object(x) = extra() {
        for (k, v) in x {
            m.insert(k, v);
        }
    }
    map.insert(key.to_string(), Value::Object(m));
}

/// Aggregate rows into the oracle stats shape (subset with real data:
/// totals, byProvider, byModel, byAccount, byEndpoint, last10Minutes,
/// recentRequests; byApiKey stays empty until api-key attribution is
/// recorded by `/v1`).
pub fn build_stats_body(rows: &[(String, Value)], now_ms: i64) -> Value {
    let refs: Vec<&Value> = rows.iter().map(|(_, v)| v).collect();
    build_stats_body_refs(&refs, now_ms)
}

/// Borrowed-rows core: handlers filter to `Vec<&Value>` instead of
/// deep-cloning every persisted row (the old `filtered_rows` cloned
/// the whole table even for `period=all`).
fn build_stats_body_refs(rows: &[&Value], now_ms: i64) -> Value {
    let mut body = empty_stats_body();
    let mut total_requests = 0_i64;
    let mut total_prompt = 0.0_f64;
    let mut total_completion = 0.0_f64;
    let mut total_cached = 0.0_f64;
    let mut total_cost = 0.0_f64;
    let mut by_provider = serde_json::Map::new();
    let mut by_model = serde_json::Map::new();
    let mut by_account = serde_json::Map::new();
    let mut by_endpoint = serde_json::Map::new();
    let mut recent: Vec<Value> = Vec::new();
    // last10Minutes buckets keyed by minute start.
    let cur_minute = now_ms - now_ms.rem_euclid(60_000);
    let mut buckets: Vec<serde_json::Map<String, Value>> = (0..10)
        .map(|i| {
            let mut m = serde_json::Map::new();
            m.insert("requests".into(), json!(0));
            m.insert("promptTokens".into(), json!(0));
            m.insert("completionTokens".into(), json!(0));
            m.insert("cost".into(), json!(0));
            let _ = cur_minute - (9 - i) * 60_000;
            m
        })
        .collect();

    // Parse each timestamp once and carry it through the sort and
    // the bucket pass (`sort_by_key` re-parsed per comparison).
    let mut sorted: Vec<(i64, &Value)> =
        rows.iter().map(|d| (detail_timestamp_ms(d), *d)).collect();
    sorted.sort_by_key(|(ts, _)| *ts);

    for (ts, d) in &sorted {
        let ts = *ts;
        let nums = (
            detail_num(d, "promptTokens"),
            detail_num(d, "completionTokens"),
            detail_num(d, "cachedTokens"),
            detail_num(d, "cost"),
        );
        total_requests += 1;
        total_prompt += nums.0;
        total_completion += nums.1;
        total_cached += nums.2;
        total_cost += nums.3;
        let provider = detail_str(d, "provider");
        let model = detail_str(d, "model");
        if !provider.is_empty() {
            add_counter(&mut by_provider, provider, nums, || json!({}));
        }
        if !model.is_empty() {
            let key = format!("{model} ({provider})");
            add_counter(
                &mut by_model,
                &key,
                nums,
                || json!({"rawModel": model, "provider": provider, "lastUsed": detail_str(d, "timestamp")}),
            );
            let conn = detail_str(d, "connectionId");
            if !conn.is_empty() {
                add_counter(
                    &mut by_account,
                    &key,
                    nums,
                    || json!({"rawModel": model, "provider": provider, "connectionId": conn}),
                );
            }
        }
        let endpoint = detail_str(d, "endpoint");
        if !endpoint.is_empty() {
            add_counter(
                &mut by_endpoint,
                endpoint,
                nums,
                || json!({"endpoint": endpoint}),
            );
        }
        if ts >= cur_minute - 9 * 60_000 && ts <= now_ms {
            let idx = ((ts - (cur_minute - 9 * 60_000)) / 60_000).clamp(0, 9) as usize;
            if let Some(b) = buckets.get_mut(idx) {
                let inc = |b: &mut serde_json::Map<String, Value>, k: &str, v: f64| {
                    if let Some(slot) = b.get_mut(k) {
                        *slot = json!(slot.as_f64().unwrap_or(0.0) + v);
                    }
                };
                inc(b, "requests", 1.0);
                inc(b, "promptTokens", nums.0);
                inc(b, "completionTokens", nums.1);
                inc(b, "cost", nums.3);
            }
        }
    }
    {
        // Oracle recentRequests: last 100 rows (id DESC), drop zero-token
        // rows, dedupe by model|provider|prompt|completion|minute, take 20.
        let mut seen = std::collections::HashSet::new();
        for (_, d) in sorted.iter().rev().take(100) {
            let prompt = detail_num(d, "promptTokens") as i64;
            let completion = detail_num(d, "completionTokens") as i64;
            let cached = detail_num(d, "cachedTokens") as i64;
            if prompt == 0 && completion == 0 {
                continue;
            }
            let ts_str = detail_str(d, "timestamp");
            let minute = if ts_str.len() >= 16 {
                &ts_str[..16]
            } else {
                ""
            };
            let key = format!(
                "{}|{}|{}|{}|{}",
                detail_str(d, "model"),
                detail_str(d, "provider"),
                prompt,
                completion,
                minute
            );
            if !seen.insert(key) {
                continue;
            }
            recent.push(json!({
                "timestamp": ts_str,
                "model": detail_str(d, "model"),
                "provider": detail_str(d, "provider"),
                "promptTokens": prompt,
                "completionTokens": completion,
                "cachedTokens": cached,
                "status": if detail_str(d, "status").is_empty() { "ok" } else { detail_str(d, "status") },
            }));
            if recent.len() >= 20 {
                break;
            }
        }
    }

    let num = |v: f64| {
        if v.fract() == 0.0 && v.abs() < 9e15 {
            json!(v as i64)
        } else {
            json!(v)
        }
    };
    if let Some(o) = body.as_object_mut() {
        o.insert("totalRequests".into(), json!(total_requests));
        o.insert("totalPromptTokens".into(), num(total_prompt));
        o.insert("totalCompletionTokens".into(), num(total_completion));
        o.insert("totalCachedTokens".into(), num(total_cached));
        o.insert("totalCost".into(), num(total_cost));
        o.insert("byProvider".into(), Value::Object(by_provider));
        o.insert("byModel".into(), Value::Object(by_model));
        o.insert("byAccount".into(), Value::Object(by_account));
        o.insert("byEndpoint".into(), Value::Object(by_endpoint));
        o.insert(
            "last10Minutes".into(),
            Value::Array(buckets.into_iter().map(Value::Object).collect()),
        );
        o.insert("recentRequests".into(), Value::Array(recent));
    }
    body
}

fn load_usage_rows(state: &AppState) -> Result<Vec<(String, Value)>, String> {
    state.store.kv_get_all(USAGE_DETAILS_SCOPE)
}

/// Crate-public wrapper so  stats handlers share the same
/// persisted-row source without duplicating kv access.
pub fn load_usage_rows_pub(state: &AppState) -> Result<Vec<(String, Value)>, String> {
    load_usage_rows(state)
}

/// Crate-public wrapper for .
pub fn detail_timestamp_ms_pub(d: &Value) -> i64 {
    detail_timestamp_ms(d)
}

/// Borrowed filter: previously deep-cloned every row (even for
/// `period=all`, via `to_vec`) before aggregating.
fn filtered_rows<'a>(rows: &'a [(String, Value)], period: &str) -> Vec<&'a Value> {
    let now_ms = now_unix_secs() * 1000;
    match period_cutoff_ms(period, now_ms) {
        None => rows.iter().map(|(_, d)| d).collect(),
        Some(cutoff) => rows
            .iter()
            .map(|(_, d)| d)
            .filter(|d| detail_timestamp_ms(d) >= cutoff)
            .collect(),
    }
}

/// GET /api/usage/stats?period=...
pub async fn stats_get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let period = match parse_period(&query, "all") {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match load_usage_rows(&state) {
        Ok(rows) => {
            let rows = filtered_rows(&rows, &period);
            Json(build_stats_body_refs(&rows, now_unix_secs() * 1000)).into_response()
        }
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch usage stats",
        ),
    }
}

/// GET /api/usage/history?period=...
pub async fn history_get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // Oracle getUsageStats() default is "all".
    let period = match parse_period(&query, "all") {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match load_usage_rows(&state) {
        Ok(rows) => {
            let rows = filtered_rows(&rows, &period);
            Json(build_stats_body_refs(&rows, now_unix_secs() * 1000)).into_response()
        }
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch usage stats",
        ),
    }
}

/// GET /api/usage/chart?period=... — zero-filled buckets plus real sums
/// grouped by hour (today/24h) or day (7d/30d/60d).
pub async fn chart_get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let period = match parse_period(&query, "7d") {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if period == "all" {
        return Json(Value::Array(Vec::new())).into_response();
    }
    let rows = match load_usage_rows(&state) {
        Ok(r) => r,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch chart data",
            );
        }
    };
    let now_ms = now_unix_secs() * 1000;
    let mut buckets = chart_zero_fill(&period);
    if let Some(arr) = buckets.as_array_mut() {
        let is_hourly = period == "today" || period == "24h";
        let count = arr.len() as i64;
        let base_day = now_ms.div_euclid(86_400_000);
        for (_, d) in &rows {
            let ts = detail_timestamp_ms(d);
            let idx = if is_hourly {
                let hour_start = ts - ts.rem_euclid(3_600_000);
                let first_hour = now_ms - now_ms.rem_euclid(3_600_000) - (24 - 1) * 3_600_000;
                if ts < first_hour {
                    continue;
                }
                (hour_start - first_hour) / 3_600_000
            } else {
                let day = ts.div_euclid(86_400_000);
                let first_day = base_day - (count - 1);
                if day < first_day {
                    continue;
                }
                day - first_day
            };
            if idx < 0 || idx >= count {
                continue;
            }
            let tokens = detail_num(d, "promptTokens") + detail_num(d, "completionTokens");
            if let Some(b) = arr.get_mut(idx as usize).and_then(Value::as_object_mut) {
                let inc = |b: &mut serde_json::Map<String, Value>, k: &str, v: f64| {
                    if let Some(slot) = b.get_mut(k) {
                        let next = slot.as_f64().unwrap_or(0.0) + v;
                        *slot = if next.fract() == 0.0 {
                            json!(next as i64)
                        } else {
                            json!(next)
                        };
                    }
                };
                inc(b, "tokens", tokens);
                inc(b, "cost", detail_num(d, "cost"));
                inc(b, "requests", 1.0);
            }
        }
    }
    Json(buckets).into_response()
}

fn pad2(n: i64) -> String {
    format!("{:02}", n)
}
fn format_log_date_from_ts_ms(ms: i64) -> String {
    // Oracle: dd-mm-YYYY HH:MM:SS in local time; ponytail: UTC is stable/correct-enough for logs.
    let total = ms.div_euclid(1000);
    let sec = total.rem_euclid(60);
    let total = total.div_euclid(60);
    let mi = total.rem_euclid(60);
    let total = total.div_euclid(60);
    let h = total.rem_euclid(24);
    let days = total.div_euclid(24);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{}-{}-{} {}:{}:{}",
        pad2(d as i64),
        pad2(m as i64),
        y,
        pad2(h),
        pad2(mi),
        pad2(sec)
    )
}

fn build_usage_log_lines(
    rows: &[(String, Value)],
    conn_map: &HashMap<String, String>,
) -> Vec<Value> {
    let mut rows: Vec<&(String, Value)> = rows.iter().collect();
    rows.sort_by_cached_key(|(_, d)| detail_timestamp_ms(d));
    rows.into_iter()
        .rev()
        .take(200)
        .map(|(_, d)| {
            let ts = format_log_date_from_ts_ms(detail_timestamp_ms(d));
            let provider = detail_str(d, "provider").to_uppercase();
            let provider = if provider.is_empty() {
                "-".to_string()
            } else {
                provider
            };
            let model = {
                let m = detail_str(d, "model");
                if m.is_empty() {
                    "-".to_string()
                } else {
                    m.to_string()
                }
            };
            let conn_id = detail_str(d, "connectionId");
            let account = conn_map.get(conn_id).cloned().unwrap_or_else(|| {
                if conn_id.is_empty() {
                    "-".to_string()
                } else {
                    conn_id.chars().take(8).collect()
                }
            });
            let sent = d
                .get("promptTokens")
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
                .or_else(|| {
                    d.get("tokens")
                        .and_then(|t| t.get("prompt_tokens").or_else(|| t.get("input_tokens")))
                        .and_then(Value::as_i64)
                        .map(|n| n.to_string())
                })
                .unwrap_or("-".to_string());
            let received = d
                .get("completionTokens")
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
                .or_else(|| {
                    d.get("tokens")
                        .and_then(|t| {
                            t.get("completion_tokens")
                                .or_else(|| t.get("output_tokens"))
                        })
                        .and_then(Value::as_i64)
                        .map(|n| n.to_string())
                })
                .unwrap_or("-".to_string());
            let status = {
                let st = detail_str(d, "status");
                if st.is_empty() {
                    "-".to_string()
                } else {
                    st.to_string()
                }
            };
            Value::String(format!(
                "{ts} | {model} | {provider} | {account} | {sent} | {received} | {status}"
            ))
        })
        .collect()
}

/// GET /api/usage/logs — oracle: getRecentLogs(200) string lines.
pub async fn logs_get(State(state): State<AppState>) -> Response {
    match load_usage_rows(&state) {
        Ok(rows) => {
            let conns = state
                .store
                .get_provider_connections(None, None)
                .unwrap_or_default();
            let mut conn_map = HashMap::new();
            for c in conns {
                let id = c
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if id.is_empty() {
                    continue;
                }
                let name = c
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        c.get("email")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or(&id)
                    .to_string();
                conn_map.insert(id, name);
            }
            Json(Value::Array(build_usage_log_lines(&rows, &conn_map))).into_response()
        }
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch logs"),
    }
}

/// GET /api/usage/request-logs — alias of logs (oracle delegates to getRecentLogs).
pub async fn request_logs_get(state: State<AppState>) -> Response {
    logs_get(state).await
}

/// GET /api/usage/stream — single SSE data frame with aggregated stats.
pub async fn stream_get(State(state): State<AppState>) -> Response {
    let body = match load_usage_rows(&state) {
        Ok(rows) => {
            let refs: Vec<&Value> = rows.iter().map(|(_, d)| d).collect();
            build_stats_body_refs(&refs, now_unix_secs() * 1000)
        }
        Err(_) => empty_stats_body(),
    };
    let frame = format!("data: {}\n\n", body);
    let mut resp = frame.into_response();
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    resp.headers_mut().insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("keep-alive"),
    );
    resp
}

fn parse_js_int(raw: Option<&String>, default: i64) -> i64 {
    match raw {
        None => default,
        Some(s) => match s.trim().parse::<f64>() {
            Ok(f) if f.is_finite() => f.trunc() as i64,
            _ => {
                // JS parseInt("12abc") == 12; mimic leading-integer parse.
                let leading: String = s
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
                    .collect();
                leading.parse::<i64>().unwrap_or(default)
            }
        },
    }
}

fn redact_detail(detail: &Value) -> Value {
    let mut out = match detail.clone() {
        Value::Object(o) => o,
        other => return other,
    };
    for key in ["request", "providerRequest", "providerResponse", "response"] {
        if out.contains_key(key) {
            out.insert(key.to_string(), json!({"redacted": true}));
        }
    }
    // The dashboard details table/drawer reads `tokens.prompt_tokens`
    // etc. (oracle detail shape); Rust-recorded rows carry flat
    // promptTokens/completionTokens/cachedTokens instead, so the UI
    // showed 0/0 for every request. Synthesize the nested shape
    // when absent, keeping the flat fields for other consumers.
    if !out.contains_key("tokens") {
        let n = |k: &str| out.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        out.insert(
            "tokens".to_string(),
            json!({
                "prompt_tokens": n("promptTokens"),
                "completion_tokens": n("completionTokens"),
                "cached_tokens": n("cachedTokens"),
            }),
        );
    }
    Value::Object(out)
}

fn detail_matches(detail: &Value, q: &RequestDetailsQuery) -> bool {
    let str_field = |k: &str| detail.get(k).and_then(Value::as_str).unwrap_or("");
    if let Some(p) = &q.provider {
        if !p.is_empty() && str_field("provider") != p {
            return false;
        }
    }
    if let Some(m) = &q.model {
        if !m.is_empty() && str_field("model") != m {
            return false;
        }
    }
    if let Some(c) = &q.connection_id {
        if !c.is_empty() && str_field("connectionId") != c {
            return false;
        }
    }
    if let Some(c) = &q.account_id {
        if !c.is_empty() && str_field("connectionId") != c && str_field("accountId") != c {
            return false;
        }
    }
    if let Some(c) = &q.api_key_id {
        if !c.is_empty()
            && detail.get("apiKeyId").and_then(Value::as_str).unwrap_or("") != c
            && detail
                .get("apiKey")
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                != c
            && detail
                .get("apiKeyId")
                .map(|v| v.to_string())
                .unwrap_or_default()
                != *c
        {
            return false;
        }
    }
    if let Some(s) = &q.status {
        if !s.is_empty() && str_field("status") != s {
            return false;
        }
    }
    if let Some(sd) = &q.start_date {
        if !sd.is_empty() {
            let ts = str_field("timestamp");
            if ts < sd.as_str() {
                return false;
            }
        }
    }
    if let Some(ed) = &q.end_date {
        if !ed.is_empty() {
            let ts = str_field("timestamp");
            if ts > ed.as_str() {
                return false;
            }
        }
    }
    true
}

fn build_request_details(rows: &[(String, Value)], q: &RequestDetailsQuery) -> Value {
    let page = parse_js_int(q.page.as_ref(), 1);
    let page_size = parse_js_int(q.page_size.as_ref(), 20);

    // Rows come from kv_get_all("usageDetails") plus the legacy
    // requestDetails table; a Rust-recorded request exists in both
    // (kv row + mirror with the same id), so dedupe by id keeping
    // the first (kv) copy — otherwise every request lists twice.
    // Sort by timestamp desc (oracle ORDER BY timestamp DESC).
    // Borrowed filter/sort; only the returned page is cloned (by
    // `redact_detail`). Previously every row was deep-cloned first.
    let mut seen_ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut details: Vec<&Value> = rows
        .iter()
        .map(|(_, v)| v)
        .filter(|d| detail_matches(d, q))
        .filter(|d| match d.get("id").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => seen_ids.insert(id),
            _ => true,
        })
        .collect();
    details.sort_by(|a, b| {
        let ta = a.get("timestamp").and_then(Value::as_str).unwrap_or("");
        let tb = b.get("timestamp").and_then(Value::as_str).unwrap_or("");
        tb.cmp(ta)
    });

    let total_items = details.len() as i64;
    let total_pages = if page_size <= 0 {
        0
    } else {
        (total_items + page_size - 1) / page_size
    };
    let offset = ((page - 1).max(0) * page_size.max(0)) as usize;
    let page_items: Vec<Value> = details
        .into_iter()
        .skip(offset)
        .take(page_size.max(0) as usize)
        .map(redact_detail)
        .collect();

    json!({
        "details": page_items,
        "pagination": {
            "page": page,
            "pageSize": page_size,
            "totalItems": total_items,
            "totalPages": total_pages,
            "hasNext": page < total_pages,
            "hasPrev": page > 1
        }
    })
}

/// GET /api/usage/request-details
pub async fn request_details_get(
    State(state): State<AppState>,
    Query(q): Query<RequestDetailsQuery>,
) -> Response {
    let page = parse_js_int(q.page.as_ref(), 1);
    if page < 1 {
        return err(StatusCode::BAD_REQUEST, "Page must be >= 1");
    }
    let page_size = parse_js_int(q.page_size.as_ref(), 20);
    if !(1..=100).contains(&page_size) {
        return err(
            StatusCode::BAD_REQUEST,
            "PageSize must be between 1 and 100",
        );
    }
    let mut rows = match state.store.kv_get_all("usageDetails") {
        Ok(r) => r,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch request details",
            );
        }
    };
    // Compat: JS oracle reads requestDetails table; include those rows when present.
    if let Ok(rd) = state.store.kv_get_all("requestDetails") {
        rows.extend(rd);
    }
    Json(build_request_details(&rows, &q)).into_response()
}

// ---- providers ----------------------------------------------------------------

fn provider_display_name(provider_id: &str, node_map: &HashMap<String, String>) -> String {
    if let Some(name) = node_map.get(provider_id) {
        if !name.is_empty() {
            return name.clone();
        }
    }
    // Fallback via registry alias map if available: resolve to canonical id,
    // then use the id itself as the display name (oracle falls back to
    // AI_PROVIDERS[id].name; the Rust registry snapshot carries ids only).
    if let Ok(resolved) =
        openproxy_core::constants::resolve_provider_id_value(Value::String(provider_id.to_string()))
    {
        if let Some(s) = resolved.as_str() {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    provider_id.to_string()
}

fn build_providers_list(provider_ids: &[String], node_map: &HashMap<String, String>) -> Value {
    let providers: Vec<Value> = provider_ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "name": provider_display_name(id, node_map)
            })
        })
        .collect();
    json!({"providers": providers})
}

/// GET /api/usage/providers
pub async fn providers_get(State(state): State<AppState>) -> Response {
    // Oracle reads DISTINCT provider from requestDetails table.
    let mut rows = state.store.kv_get_all("usageDetails").unwrap_or_default();
    if let Ok(rd) = state.store.kv_get_all("requestDetails") {
        rows.extend(rd);
    }
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for (_, detail) in &rows {
        if let Some(p) = detail.get("provider").and_then(Value::as_str) {
            if !p.is_empty() && !ids.contains(p) {
                ids.insert(p.to_string());
            }
        }
    }
    let provider_ids: Vec<String> = ids.into_iter().collect();

    let nodes = state.store.get_provider_nodes(None).unwrap_or_default();
    let mut node_map: HashMap<String, String> = HashMap::new();
    for node in &nodes {
        if let (Some(id), Some(name)) = (
            node.get("id").and_then(Value::as_str),
            node.get("name").and_then(Value::as_str),
        ) {
            node_map.insert(id.to_string(), name.to_string());
        }
    }

    Json(build_providers_list(&provider_ids, &node_map)).into_response()
}

// ---- per-connection usage / resets --------------------------------------------

fn jnum(n: f64) -> Value {
    if !n.is_finite() {
        return Value::Null;
    }
    if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_992.0 {
        return json!(n as i64);
    }
    json!(n)
}

fn to_finite_number(value: Option<&Value>, fallback: f64) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).unwrap_or(fallback),
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .unwrap_or(fallback),
        _ => fallback,
    }
}

/// Oracle `shared.js` `parseResetTime` (JS-oracle subset: values our
/// providers return — seconds/ms numbers, numeric strings, or ISO
/// strings). Never fabricates: unparseable input → null.
fn parse_reset_time(value: &Value) -> Value {
    let ts_ms: Option<i64> = match value {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).map(|f| {
            if f < 1e12 {
                (f * 1000.0) as i64
            } else {
                f as i64
            }
        }),
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s
            .parse::<i64>()
            .ok()
            .map(|t| if t < 1_000_000_000_000 { t * 1000 } else { t }),
        Value::String(s) => parse_iso_ms(s),
        _ => None,
    };
    match ts_ms {
        Some(ms) => json!(iso_from_unix_ms(ms)),
        None => Value::Null,
    }
}

fn iso_from_unix_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let secs = rem / 1000;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

// ---- simple Bearer-GET usage handlers ----
// ponytail: no credential refresh and no per-connection proxy — the oracle
// refreshes OAuth tokens and retries once on auth-expired messages; apikey
// connections (all wired here) need neither. Add when an OAuth provider's
// usage handler is wired.

fn parse_deepseek_usage(data: &Value) -> Value {
    let infos: Vec<&Value> = match data.get("balance_infos").and_then(Value::as_array) {
        Some(a) => a.iter().collect(),
        None => Vec::new(),
    };
    let mut quotas = serde_json::Map::new();
    for item in infos.iter().filter_map(|v| v.as_object()) {
        let currency = item
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_uppercase();
        if currency.is_empty() {
            continue;
        }
        let total = to_finite_number(
            item.get("total_balance")
                .or_else(|| item.get("totalBalance")),
            0.0,
        )
        .max(0.0);
        quotas.insert(
            format!("Balance ({currency})"),
            json!({
                "used": 0,
                "total": jnum(total),
                "remainingPercentage": if total > 0.0 { 100 } else { 0 },
                "resetAt": null,
                "unlimited": false,
                "isCreditBalance": true,
                "currency": currency,
            }),
        );
    }
    if quotas.is_empty() {
        return json!({
            "plan": "DeepSeek",
            "message": "DeepSeek connected. No balance data returned.",
        });
    }
    let available = data
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || data
            .get("isAvailable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    json!({
        "plan": if available { "DeepSeek" } else { "DeepSeek (Insufficient Balance)" },
        "quotas": Value::Object(quotas),
    })
}

fn parse_opencode_usage(data: &Value, plan: &str) -> Option<Value> {
    let usage = data.get("usage")?.as_object()?;
    let mut quotas = serde_json::Map::new();
    for (period, name) in [
        ("rolling", "Rolling"),
        ("weekly", "Weekly"),
        ("monthly", "Monthly"),
    ] {
        let Some(quota) = usage.get(period).and_then(Value::as_object) else {
            continue;
        };
        let percent = match quota.get("percent") {
            Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()),
            Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
            _ => None,
        };
        let Some(percent) = percent else { continue };
        let used = percent.clamp(0.0, 100.0);
        quotas.insert(
            name.to_string(),
            json!({
                "used": jnum(used),
                "total": 100,
                "remaining": jnum(100.0 - used),
                "remainingPercentage": jnum(100.0 - used),
                "resetAt": quota.get("resetsAt").map(parse_reset_time).unwrap_or(Value::Null),
                "unlimited": false,
            }),
        );
    }
    if quotas.is_empty() {
        return None;
    }
    Some(json!({"plan": plan, "quotas": Value::Object(quotas)}))
}

fn parse_synthetic_usage(data: &Value) -> Value {
    let Some(sub) = data.get("subscription").and_then(Value::as_object) else {
        return json!({"plan": "Synthetic", "message": "Synthetic returned no subscription quota."});
    };
    let total = to_finite_number(sub.get("limit"), 0.0);
    if total <= 0.0 {
        return json!({
            "plan": "Synthetic",
            "message": "No Synthetic subscription quota found for this key.",
        });
    }
    let used = to_finite_number(sub.get("requests"), 0.0);
    let remaining = (total - used).max(0.0);
    json!({
        "plan": "Synthetic",
        "quotas": {
            "Requests": {
                "name": "Subscription requests",
                "used": jnum(used),
                "total": jnum(total),
                "percentage": (used / total * 100.0).round() as i64,
                "colorPercentage": (remaining / total * 100.0).round() as i64,
                "percentageIsUsed": true,
                "remaining": jnum(remaining),
                "unlimited": false,
                "resetAt": sub.get("renewsAt").map(parse_reset_time).unwrap_or(Value::Null),
            }
        },
    })
}

fn parse_glm_quota_response(json: &Value, provider: &str) -> Value {
    let plan = json
        .get("data")
        .and_then(|d| d.get("planName"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            if provider == "glm-cn" {
                "GLM (China)".into()
            } else {
                "GLM Coding Plan".into()
            }
        });
    let limits = json
        .get("data")
        .and_then(|d| d.get("limits"))
        .and_then(Value::as_array)
        .or_else(|| json.get("limits").and_then(Value::as_array));
    let mut quotas = serde_json::Map::new();
    if let Some(arr) = limits {
        for (i, item) in arr.iter().enumerate() {
            let typ = item.get("type").and_then(Value::as_str).unwrap_or("");
            let name = match typ {
                "TOKENS_LIMIT" => "Tokens".to_string(),
                "TIME_LIMIT" => "Time".to_string(),
                "CREDIT_LIMIT" => "Credits".to_string(),
                other if !other.is_empty() => other.to_string(),
                _ => format!("Limit {}", i + 1),
            };
            let pct = to_finite_number(item.get("percentage").or_else(|| item.get("usage")), 0.0)
                .clamp(0.0, 100.0);
            quotas.insert(name, json!({
                "used": jnum(pct),
                "total": 100,
                "remaining": jnum(100.0 - pct),
                "remainingPercentage": jnum(100.0 - pct),
                "resetAt": item.get("nextResetTime").map(parse_reset_time).unwrap_or(Value::Null),
                "unlimited": false,
            }));
        }
    }
    if quotas.is_empty() {
        return json!({"plan": plan, "message": "GLM connected. No quota data returned."});
    }
    json!({"plan": plan, "quotas": Value::Object(quotas)})
}

fn parse_kimi_usage_response(data: &Value) -> Value {
    let plan = data
        .get("user")
        .and_then(|u| u.get("membership"))
        .and_then(|m| m.get("level"))
        .and_then(Value::as_str)
        .map(|lvl| match lvl {
            "LEVEL_BASIC" => "Moderato".to_string(),
            "LEVEL_INTERMEDIATE" => "Allegretto".to_string(),
            "LEVEL_ADVANCED" => "Allegro".to_string(),
            "LEVEL_STANDARD" => "Vivace".to_string(),
            other => other.strip_prefix("LEVEL_").unwrap_or(other).to_lowercase(),
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Kimi Coding".to_string());
    let mut quotas = serde_json::Map::new();
    let limits = data.get("limits").and_then(Value::as_array);
    if let Some(arr) = limits {
        for item in arr {
            let detail = item.get("detail").and_then(Value::as_object);
            let Some(detail) = detail else {
                continue;
            };
            let limit = to_finite_number(detail.get("limit"), 0.0);
            if limit <= 0.0 {
                continue;
            }
            let remaining = to_finite_number(detail.get("remaining"), limit);
            let remaining = remaining.max(0.0);
            let used = (limit - remaining).max(0.0);
            let reset = detail
                .get("resetTime")
                .or_else(|| detail.get("reset_at"))
                .or_else(|| detail.get("resetAt"));
            quotas.insert(
                "Ratelimit".to_string(),
                json!({
                    "used": jnum(used),
                    "total": jnum(limit),
                    "remainingPercentage": jnum((remaining / limit) * 100.0),
                    "resetAt": reset.map(parse_reset_time).unwrap_or(Value::Null),
                    "unlimited": false,
                }),
            );
            break;
        }
    }
    if quotas.is_empty() {
        return json!({"plan": plan, "message": "Kimi Coding connected. Usage tracked per request."});
    }
    json!({"plan": plan, "quotas": Value::Object(quotas)})
}

fn parse_groq_duration_ms(value: &str) -> Option<f64> {
    let mut total = 0.0_f64;
    let mut rest = value;
    let mut matched = false;
    while let Some(pos) = rest.find(|c: char| c.is_ascii_digit()) {
        let digits: String = rest[pos..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let after = &rest[pos + digits.len()..];
        let unit_len = if after.starts_with("ms") {
            2
        } else if after.starts_with('s') || after.starts_with('m') || after.starts_with('h') {
            1
        } else {
            break;
        };
        let Ok(amount) = digits.parse::<f64>() else {
            break;
        };
        let unit_ms = match &after[..unit_len] {
            "h" => 3_600_000.0,
            "m" => 60_000.0,
            "ms" => 1.0,
            _ => 1_000.0,
        };
        total += amount * unit_ms;
        matched = true;
        rest = &after[unit_len..];
    }
    matched.then_some(total)
}

fn header_str(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

fn groq_quota(
    headers: &reqwest::header::HeaderMap,
    limit_key: &str,
    remaining_key: &str,
    reset_key: &str,
    now_ms: i64,
) -> Option<Value> {
    let limit: f64 = header_str(headers, limit_key)?.trim().parse().ok()?;
    let remaining: f64 = header_str(headers, remaining_key)?.trim().parse().ok()?;
    if !limit.is_finite() || !remaining.is_finite() {
        return None;
    }
    let reset_at = header_str(headers, reset_key)
        .and_then(|v| parse_groq_duration_ms(&v))
        .map(|ms| json!(iso_from_unix_ms(now_ms + ms as i64)))
        .unwrap_or(Value::Null);
    Some(json!({
        "used": jnum((limit - remaining).max(0.0)),
        "total": jnum(limit),
        "resetAt": reset_at,
        "unlimited": false,
    }))
}

fn groq_usage_from_headers(headers: &reqwest::header::HeaderMap, now_ms: i64) -> Value {
    let requests = groq_quota(
        headers,
        "x-ratelimit-limit-requests",
        "x-ratelimit-remaining-requests",
        "x-ratelimit-reset-requests",
        now_ms,
    );
    let tokens = groq_quota(
        headers,
        "x-ratelimit-limit-tokens",
        "x-ratelimit-remaining-tokens",
        "x-ratelimit-reset-tokens",
        now_ms,
    );
    if requests.is_none() && tokens.is_none() {
        return json!({
            "plan": "Groq",
            "message": "Groq connected. No rate-limit data reported for this key yet.",
            "quotas": {},
        });
    }
    let mut quotas = serde_json::Map::new();
    if let Some(q) = requests {
        quotas.insert("Requests".to_string(), q);
    }
    if let Some(q) = tokens {
        quotas.insert("Tokens".to_string(), q);
    }
    json!({"plan": "Groq", "quotas": Value::Object(quotas)})
}

/// (url, plan label, missing-key message) per wired provider — oracle
/// `get*Usage` in `usage/{deepseek,groq,opencode-go,opencode-zen,synthetic}.js`.
fn simple_bearer_usage_target(
    provider: &str,
) -> Option<(&'static str, &'static str, &'static str)> {
    match provider {
        "deepseek" => Some((
            "https://api.deepseek.com/user/balance",
            "DeepSeek",
            "DeepSeek API key not available. Add a key to view usage.",
        )),
        "groq" => Some((
            "https://api.groq.com/openai/v1/models",
            "Groq",
            "Groq API key not available. Add a key to view usage.",
        )),
        "opencode-go" => Some((
            "https://opencode.ai/inference/go/v1/usage",
            "OpenCode Go",
            "OpenCode Go API key not available. Add a key to view usage.",
        )),
        "opencode-zen" => Some((
            "https://opencode.ai/zen/v1/usage",
            "OpenCode Zen",
            "OpenCode Zen API key not available. Add a key to view usage.",
        )),
        "synthetic" => Some((
            "https://api.synthetic.new/v2/quotas",
            "Synthetic",
            "Synthetic API key not available. Add a key to view usage.",
        )),
        "glm" => Some((
            "https://api.z.ai/api/monitor/usage/quota/limit",
            "GLM Coding Plan",
            "GLM API key not available.",
        )),
        "glm-cn" => Some((
            "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
            "GLM Coding Plan",
            "GLM API key not available.",
        )),
        "kimi" => Some((
            "https://api.kimi.com/coding/v1/usages",
            "Kimi Coding",
            "Kimi access token or API key not available.",
        )),
        "minimax" => Some((
            "https://api.minimax.io/v1/api/openplatform/coding_plan/remains",
            "MiniMax",
            "MiniMax API key not available.",
        )),
        "minimax-cn" => Some((
            "https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains",
            "MiniMax",
            "MiniMax API key not available.",
        )),
        "clinepass" => Some((
            "https://api.cline.bot/api/v1/users/me/plan/usage-limits",
            "ClinePass",
            "ClinePass access token or API key not available.",
        )),
        "commandcode" => Some((
            "https://api.commandcode.ai/alpha/whoami?limits=1",
            "Command Code",
            "Command Code API key not available. Add a key to view usage.",
        )),
        "codebuddy-cn" => Some((
            "https://copilot.tencent.com/v2/billing/meter/get-user-resource",
            "CodeBuddy CN",
            "CodeBuddy CN credential not available.",
        )),
        "codebuddy-intl" => Some((
            "https://copilot.tencent.com/v2/billing/meter/get-user-resource",
            "CodeBuddy",
            "CodeBuddy credential not available.",
        )),
        "xiaomi-mimo" => Some((
            "https://aistudio.xiaomimimo.com/open-apis/v1/user/usage",
            "Xiaomi MiMo Desktop",
            "Xiaomi MiMo Desktop not connected. Add credentials to view usage.",
        )),
        "vercel-ai-gateway" => Some((
            "https://ai-gateway.vercel.sh/v1/credits",
            "Pay-as-you-go",
            "Vercel AI Gateway API key not available.",
        )),
        "qoder" => Some((
            "https://openapi.qoder.sh/api/v2/quota/usage",
            "Qoder",
            "Qoder usage unavailable: no access token",
        )),
        "qoder-cn" => Some((
            "https://openapi.qoder.com.cn/api/v2/quota/usage",
            "Qoder",
            "Qoder usage unavailable: no access token",
        )),
        "ollama" => Some((
            "https://ollama.com/api/usage",
            "Ollama Cloud",
            "Ollama Cloud API key not available.",
        )),
        _ => None,
    }
}

fn minimax_usage_urls(provider: &str) -> Vec<&'static str> {
    match provider {
        "minimax-cn" => vec![
            "https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains",
            "https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains",
        ],
        _ => vec![
            "https://www.minimax.io/v1/token_plan/remains",
            "https://api.minimax.io/v1/api/openplatform/coding_plan/remains",
        ],
    }
}

fn minimax_field<'a>(model: &'a Value, snake: &str, camel: &str) -> Option<&'a Value> {
    model.get(snake).or_else(|| model.get(camel))
}

fn minimax_num(model: &Value, snake: &str, camel: &str) -> f64 {
    to_finite_number(minimax_field(model, snake, camel), 0.0).max(0.0)
}

fn minimax_quota_name(model: &Value) -> String {
    let raw = minimax_field(model, "model_name", "modelName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        return "MiniMax".into();
    }
    if raw == "MiniMax-M*" || raw == "general" {
        return "M-series".into();
    }
    let mut out = String::new();
    let mut prev_was_sep = true;
    for ch in raw.chars() {
        if ch == '_' || ch == '-' || ch.is_whitespace() {
            if !prev_was_sep {
                out.push(' ');
                prev_was_sep = true;
            }
        } else {
            if prev_was_sep {
                out.extend(ch.to_uppercase());
            } else {
                out.push(ch);
            }
            prev_was_sep = false;
        }
    }
    out.trim()
        .to_string()
        .replace(" To", " to")
        .replace(" Tts", " TTS")
        .replace(" Hd", " HD")
}

fn minimax_reset_at(
    model: &Value,
    captured_ms: i64,
    remains_snake: &str,
    remains_camel: &str,
    end_snake: &str,
    end_camel: &str,
) -> Value {
    let remains = to_finite_number(minimax_field(model, remains_snake, remains_camel), 0.0);
    if remains > 0.0 {
        return json!(iso_from_unix_ms(captured_ms + remains as i64));
    }
    minimax_field(model, end_snake, end_camel)
        .map(parse_reset_time)
        .unwrap_or(Value::Null)
}

fn minimax_add_quota(
    quotas: &mut serde_json::Map<String, Value>,
    key: String,
    total: f64,
    count: f64,
    provided_pct: Option<f64>,
    reset_at: Value,
    counts_remaining: bool,
) {
    let mut total = total.max(0.0);
    let mut count = count.max(0.0);
    let mut used = if counts_remaining {
        (total - count).max(0.0)
    } else {
        count.min(total)
    };
    if total <= 0.0 {
        if let Some(pct) = provided_pct {
            total = 100.0;
            count = if counts_remaining {
                (total * (pct / 100.0)).round()
            } else {
                (total * (1.0 - pct / 100.0)).round()
            };
            used = if counts_remaining {
                (total - count).max(0.0)
            } else {
                count.min(total)
            };
        } else {
            return;
        }
    }
    let remaining = (total - used).max(0.0);
    let pct = match provided_pct {
        Some(p) => p.clamp(0.0, 100.0),
        None => {
            if total > 0.0 {
                (remaining / total * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        }
    };
    quotas.insert(key, json!({"used": jnum(used), "total": jnum(total), "remaining": jnum(remaining), "remainingPercentage": jnum(pct), "resetAt": reset_at, "unlimited": false}));
}

fn parse_minimax_usage(payload: &Value, count_means_remaining: bool, captured_ms: i64) -> Value {
    let models = payload
        .get("model_remains")
        .and_then(Value::as_array)
        .or_else(|| payload.get("modelRemains").and_then(Value::as_array));
    let Some(arr) = models else {
        return json!({"plan": "MiniMax", "message": "MiniMax connected. No quota data was returned."});
    };
    let mut quotas = serde_json::Map::new();
    for model in arr {
        let session_total = minimax_num(
            model,
            "current_interval_total_count",
            "currentIntervalTotalCount",
        );
        let weekly_total = minimax_num(
            model,
            "current_weekly_total_count",
            "currentWeeklyTotalCount",
        );
        let session_pct = minimax_num(
            model,
            "current_interval_remaining_percent",
            "currentIntervalRemainingPercent",
        );
        let weekly_pct = minimax_num(
            model,
            "current_weekly_remaining_percent",
            "currentWeeklyRemainingPercent",
        );
        let has_pct = minimax_field(
            model,
            "current_interval_remaining_percent",
            "currentIntervalRemainingPercent",
        )
        .is_some()
            || minimax_field(
                model,
                "current_weekly_remaining_percent",
                "currentWeeklyRemainingPercent",
            )
            .is_some();
        if session_total <= 0.0 && weekly_total <= 0.0 && !has_pct {
            continue;
        }
        let name = minimax_quota_name(model);
        let session_reset = minimax_reset_at(
            model,
            captured_ms,
            "remains_time",
            "remainsTime",
            "end_time",
            "endTime",
        );
        minimax_add_quota(
            &mut quotas,
            format!("{name} (5h)"),
            session_total,
            minimax_num(
                model,
                "current_interval_usage_count",
                "currentIntervalUsageCount",
            ),
            minimax_field(
                model,
                "current_interval_remaining_percent",
                "currentIntervalRemainingPercent",
            )
            .map(|_| session_pct),
            session_reset,
            count_means_remaining,
        );
        let weekly_reset = minimax_reset_at(
            model,
            captured_ms,
            "weekly_remains_time",
            "weeklyRemainsTime",
            "weekly_end_time",
            "weeklyEndTime",
        );
        minimax_add_quota(
            &mut quotas,
            format!("{name} (7d)"),
            weekly_total,
            minimax_num(
                model,
                "current_weekly_usage_count",
                "currentWeeklyUsageCount",
            ),
            minimax_field(
                model,
                "current_weekly_remaining_percent",
                "currentWeeklyRemainingPercent",
            )
            .map(|_| weekly_pct),
            weekly_reset,
            count_means_remaining,
        );
    }
    if quotas.is_empty() {
        return json!({"plan": "MiniMax", "message": "MiniMax connected. No quota data was returned."});
    }
    json!({"plan": "MiniMax", "quotas": Value::Object(quotas)})
}

/// Live provider usage for the simple Bearer-GET handlers above. Callers
/// keep the oracle 404/eligibility gates; errors surface as 200
/// `{plan, message}` payloads exactly like the JS handlers.
async fn fetch_minimax_usage(provider: &str, api_key: &str) -> Value {
    if api_key.is_empty() {
        return json!({"plan": "MiniMax", "message": "MiniMax API key not available."});
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let urls = minimax_usage_urls(provider);
    let mut last_err = String::new();
    for (i, url) in urls.iter().enumerate() {
        let last = i + 1 == urls.len();
        let resp = match client
            .get(*url)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("MiniMax usage endpoint error ({e})");
                if last {
                    break;
                } else {
                    continue;
                }
            }
        };
        let status = resp.status();
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        let payload: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
        let base_resp = payload
            .get("base_resp")
            .or_else(|| payload.get("baseResp"))
            .cloned()
            .unwrap_or(json!({}));
        let api_code = to_finite_number(
            base_resp
                .get("status_code")
                .or_else(|| base_resp.get("statusCode")),
            0.0,
        ) as i64;
        let api_msg = base_resp
            .get("status_msg")
            .or_else(|| base_resp.get("statusMsg"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let combined_low = format!("{api_msg} {text}").to_lowercase();
        let auth_like = [
            "token plan",
            "coding plan",
            "invalid api key",
            "invalid key",
            "unauthorized",
            "inactive",
        ]
        .iter()
        .any(|n| combined_low.contains(n));
        if status.as_u16() == 401 || status.as_u16() == 403 || api_code == 1004 || auth_like {
            return json!({"plan": "MiniMax", "message": "MiniMax API key invalid or inactive. Use an active Token/Coding Plan key."});
        }
        if !status.is_success() {
            last_err = format!("MiniMax usage endpoint error ({})", status.as_u16());
            if (status.as_u16() == 404 || status.as_u16() == 405 || status.as_u16() >= 500) && !last
            {
                continue;
            }
            return json!({"plan": "MiniMax", "message": format!("MiniMax connected. {last_err}")});
        }
        if api_code != 0 {
            let m = if api_msg.is_empty() {
                "Upstream quota API error".to_string()
            } else {
                api_msg
            };
            return json!({"plan": "MiniMax", "message": format!("MiniMax connected. {m}")});
        }
        let captured = now_unix_secs() * 1000;
        let counts_remaining = url.contains("/coding_plan/remains");
        return parse_minimax_usage(&payload, counts_remaining, captured);
    }
    json!({"plan": "MiniMax", "message": format!("MiniMax connected. {last_err}")})
}

const CC_PLAN_NAMES: &[(&str, &str)] = &[
    ("individual-go", "Go"),
    ("individual-go-v1", "Go"),
    ("individual-goat", "GOAT"),
    ("individual-pro", "Pro"),
    ("individual-pro-v1", "Pro"),
    ("individual-provider", "Provider"),
    ("individual-max", "Max"),
    ("individual-ultra", "Ultra"),
    ("teams-pro", "Teams Pro"),
];
const CC_PLAN_CAPS: &[(&str, f64)] = &[
    ("individual-go", 10.0),
    ("individual-go-v1", 10.0),
    ("individual-goat", 70.0),
    ("individual-pro", 30.0),
    ("individual-pro-v1", 80.0),
    ("individual-provider", 15.0),
    ("individual-max", 150.0),
    ("individual-ultra", 300.0),
    ("teams-pro", 40.0),
];

fn cc_window_quota(win: Option<&Value>) -> Option<Value> {
    let win = win?;
    let used = to_finite_number(win.get("used"), 0.0);
    let total = to_finite_number(win.get("cap"), 0.0);
    if total <= 0.0 && used <= 0.0 {
        return None;
    }
    let pct = if total > 0.0 {
        (used / total * 100.0).round() as i64
    } else {
        0
    };
    let color = if total > 0.0 {
        ((total - used) / total * 100.0).round() as i64
    } else {
        100
    };
    let reset_at = win
        .get("resetAt")
        .map(parse_reset_time)
        .unwrap_or(Value::Null);
    let empty = if used == 0.0 && win.get("resetAt").is_none() {
        json!("No usage in this window")
    } else {
        Value::Null
    };
    Some(json!({
        "used": jnum(used), "total": jnum(total), "percentage": pct, "colorPercentage": color,
        "percentageIsUsed": true, "remaining": jnum((total - used).max(0.0)),
        "unlimited": false, "resetAt": reset_at, "emptyMessage": empty,
    }))
}

async fn fetch_commandcode_usage(api_key: &str) -> Value {
    if api_key.is_empty() {
        return json!({"plan":"Command Code","message":"Command Code API key not available. Add a key to view usage."});
    }
    let base = std::env::var("COMMAND_CODE_API_BASE_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://api.commandcode.ai".to_string())
        .trim_end_matches('/')
        .to_string();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let make = |route: &str| {
        client
            .get(format!("{base}{route}"))
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("x-project-slug", "openproxy")
            .header("x-session-id", uuid_v4_simple())
    };
    let who = match make("/alpha/whoami?limits=1").send().await {
        Ok(r) => r,
        Err(e) => {
            return json!({"plan":"Command Code","message":format!("Command Code error: {e}")});
        }
    };
    let who_status = who.status();
    if who_status.as_u16() == 401 || who_status.as_u16() == 403 {
        return json!({"plan":"Command Code","message":"Command Code authentication failed. Check the API key."});
    }
    if !who_status.is_success() {
        return json!({"plan":"Command Code","message":format!("Command Code usage API error ({})", who_status.as_u16())});
    }
    let who_body: Value = read_json_capped::<Value>(who, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(json!({}));
    let org_param = who_body
        .get("org")
        .and_then(|o| o.get("id"))
        .and_then(Value::as_str)
        .map(|id| format!("?orgId={id}"))
        .unwrap_or_default();
    let (credits, subs) = tokio::join!(
        make(&format!("/alpha/billing/credits{org_param}")).send(),
        make(&format!("/alpha/billing/subscriptions{org_param}")).send(),
    );
    let (credits, subs) = match (credits, subs) {
        (Ok(c), Ok(s)) => (c, s),
        (Err(e), _) | (_, Err(e)) => {
            return json!({"plan":"Command Code","message":format!("Command Code error: {e}")});
        }
    };
    if credits.status().as_u16() == 401
        || credits.status().as_u16() == 403
        || subs.status().as_u16() == 401
        || subs.status().as_u16() == 403
    {
        return json!({"plan":"Command Code","message":"Command Code authentication failed. Check the API key."});
    }
    if !credits.status().is_success() {
        return json!({"plan":"Command Code","message":format!("Command Code credits API error ({})", credits.status().as_u16())});
    }
    if !subs.status().is_success() {
        return json!({"plan":"Command Code","message":format!("Command Code subscriptions API error ({})", subs.status().as_u16())});
    }
    let credits_body: Value = read_json_capped::<Value>(credits, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(json!({}));
    let subs_body: Value = read_json_capped::<Value>(subs, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(json!({}));
    let raw_plan = subs_body
        .get("data")
        .and_then(|d| d.get("planId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let alias = match raw_plan.to_lowercase().as_str() {
        "go" => "individual-go",
        "go-v1" => "individual-go-v1",
        "goat" => "individual-goat",
        "pro" => "individual-pro",
        "pro-v1" => "individual-pro-v1",
        "provider" => "individual-provider",
        "max" => "individual-max",
        "ultra" => "individual-ultra",
        _ => raw_plan,
    };
    let plan = CC_PLAN_NAMES
        .iter()
        .find(|(k, _)| *k == alias)
        .map(|(_, v)| v.to_string())
        .unwrap_or_else(|| {
            if raw_plan.is_empty() {
                "Command Code".to_string()
            } else {
                raw_plan.to_string()
            }
        });
    let cap = CC_PLAN_CAPS
        .iter()
        .find(|(k, _)| *k == alias)
        .map(|(_, v)| *v)
        .unwrap_or(0.0);
    let c = credits_body.get("credits").cloned().unwrap_or(json!({}));
    let remaining = to_finite_number(c.get("monthlyCredits"), 0.0)
        + to_finite_number(c.get("purchasedCredits"), 0.0)
        + to_finite_number(c.get("freeCredits"), 0.0);
    let used = if cap > 0.0 {
        (cap - remaining).max(0.0)
    } else {
        0.0
    };
    let total = if cap > 0.0 { cap } else { remaining };
    let mut quotas = serde_json::Map::new();
    quotas.insert("Credits".to_string(), json!({
        "name": "Monthly", "used": jnum(used), "total": jnum(total),
        "percentage": if cap > 0.0 { (used / cap * 100.0).round() as i64 } else { 0 },
        "colorPercentage": if cap > 0.0 { (remaining / cap * 100.0).round() as i64 } else { 100 },
        "percentageIsUsed": true, "remaining": jnum(remaining), "unlimited": cap <= 0.0,
        "resetAt": subs_body.get("data").and_then(|d| d.get("currentPeriodEnd")).map(parse_reset_time).unwrap_or(Value::Null),
    }));
    if let Some(q) = cc_window_quota(
        credits_body
            .get("windowLimits")
            .and_then(|w| w.get("fiveHour")),
    ) {
        let mut o = q.as_object().cloned().unwrap_or_default();
        o.insert("name".into(), json!("5-hour limit"));
        quotas.insert("Session (5h)".to_string(), Value::Object(o));
    }
    if let Some(q) = cc_window_quota(
        credits_body
            .get("windowLimits")
            .and_then(|w| w.get("weekly")),
    ) {
        let mut o = q.as_object().cloned().unwrap_or_default();
        o.insert("name".into(), json!("Weekly limit"));
        quotas.insert("Weekly".to_string(), Value::Object(o));
    }
    json!({"plan": plan, "quotas": Value::Object(quotas)})
}

fn parse_codebuddy_usage(provider: &str, json: &Value) -> Value {
    let plan_fallback = if provider == "codebuddy-cn" {
        "CodeBuddy CN"
    } else {
        "CodeBuddy"
    };
    let code = json.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let msg = json.get("msg").and_then(Value::as_str).unwrap_or("unknown");
        return json!({"plan": plan_fallback, "message": format!("CodeBuddy quota error: {msg}")});
    }
    let accounts = json
        .get("data")
        .and_then(|d| d.get("Response"))
        .and_then(|r| r.get("Data"))
        .and_then(|d| d.get("Accounts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if accounts.is_empty() {
        return json!({"plan": plan_fallback, "message": format!("{plan_fallback} connected. No credit package found.")});
    }
    let cycle_end_ms = |acc: &Value| -> i64 {
        parse_reset_time_to_ms(acc.get("CycleEndTime")).unwrap_or(i64::MAX)
    };
    let is_refill = |acc: &Value| -> bool {
        let ce = cycle_end_ms(acc);
        let de = to_finite_number(acc.get("DeductionEndTime"), 0.0) as i64;
        ce != i64::MAX && de > 0 && (de - ce) > 2 * 24 * 60 * 60 * 1000
    };
    let mut refills: Vec<Value> = accounts.iter().filter(|a| is_refill(a)).cloned().collect();
    let mut bonuses: Vec<Value> = accounts.iter().filter(|a| !is_refill(a)).cloned().collect();
    refills.sort_by_key(|a| cycle_end_ms(a));
    bonuses.sort_by_key(|a| cycle_end_ms(a));
    let mut quotas = serde_json::Map::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for acc in &refills {
        let start = parse_reset_time_to_ms(acc.get("CycleStartTime"));
        let end = parse_reset_time_to_ms(acc.get("CycleEndTime"));
        let base = match (start, end) {
            (Some(s), Some(e)) => {
                let days = ((e - s) as f64) / 86_400_000.0;
                if days <= 1.5 {
                    "Daily"
                } else if days <= 10.0 {
                    "Weekly"
                } else {
                    "Monthly"
                }
            }
            _ => "Monthly",
        }
        .to_string();
        let n = seen.entry(base.clone()).or_insert(0);
        *n += 1;
        let name = if *n > 1 { format!("{base} {n}") } else { base };
        let used = to_finite_number(
            acc.get("CycleCapacityUsedPrecise")
                .or_else(|| acc.get("CycleCapacityUsed")),
            0.0,
        );
        let total = to_finite_number(
            acc.get("CycleCapacitySizePrecise")
                .or_else(|| acc.get("CycleCapacitySize")),
            0.0,
        );
        quotas.insert(name, json!({"used": jnum(used), "total": jnum(total), "resetAt": acc.get("CycleEndTime").map(parse_reset_time).unwrap_or(Value::Null), "unlimited": false, "recurring": true}));
    }
    for (i, acc) in bonuses.iter().enumerate() {
        let used = to_finite_number(
            acc.get("CapacityUsedPrecise")
                .or_else(|| acc.get("CapacityUsed")),
            0.0,
        );
        let total = to_finite_number(
            acc.get("CapacitySizePrecise")
                .or_else(|| acc.get("CapacitySize")),
            0.0,
        );
        quotas.insert(format!("Bonus Pack {}", i + 1), json!({"used": jnum(used), "total": jnum(total), "resetAt": acc.get("CycleEndTime").map(parse_reset_time).unwrap_or(Value::Null), "unlimited": false, "recurring": false}));
    }
    let base_pkg = refills
        .first()
        .or_else(|| accounts.first())
        .cloned()
        .unwrap_or(json!({}));
    let plan = base_pkg
        .get("PackageName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            base_pkg
                .get("SubProductName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(plan_fallback)
        .to_string();
    json!({"plan": plan, "quotas": Value::Object(quotas)})
}

fn parse_reset_time_to_ms(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if let Some(n) = v.as_i64() {
        return Some(if n < 1_000_000_000_000 { n * 1000 } else { n });
    }
    if let Some(n) = v.as_f64() {
        let n = n as i64;
        return Some(if n < 1_000_000_000_000 { n * 1000 } else { n });
    }
    if let Some(s) = v.as_str() {
        if let Ok(dt) = chrono_like_parse_ms(s) {
            return Some(dt);
        }
    }
    None
}

fn chrono_like_parse_ms(s: &str) -> Result<i64, ()> {
    // minimal ISO/RFC3339 parse: delegate to system by trying common formats? no chrono dep.
    // fallback: only unix seconds string
    if let Ok(n) = s.trim().parse::<i64>() {
        return Ok(if n < 1_000_000_000_000 { n * 1000 } else { n });
    }
    Err(())
}

async fn fetch_codebuddy_usage(provider: &str, token: &str) -> Value {
    let plan_fallback = if provider == "codebuddy-cn" {
        "CodeBuddy CN"
    } else {
        "CodeBuddy"
    };
    if token.is_empty() {
        return json!({"plan": plan_fallback, "message": format!("{plan_fallback} credential not available.")});
    }
    let url = "https://copilot.tencent.com/v2/billing/meter/get-user-resource";
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = match client
        .post(url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "CLI/2.108.1 CodeBuddy/2.108.1")
        .header("X-Product", "SaaS")
        .header("X-IDE-Type", "CLI")
        .header("X-IDE-Name", "CLI")
        .header("x-requested-with", "XMLHttpRequest")
        .header("x-codebuddy-request", "1")
        .body("{}")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return json!({"plan": plan_fallback, "message": format!("{plan_fallback} error: {e}")});
        }
    };
    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return json!({"plan": plan_fallback, "message": "CodeBuddy CN credential invalid or expired."});
    }
    if !status.is_success() {
        return json!({"plan": plan_fallback, "message": format!("{plan_fallback} quota API error ({}).", status.as_u16())});
    }
    let data: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(json!({}));
    parse_codebuddy_usage(provider, &data)
}
/// Which credential a simple-bearer usage handler sends, mirroring the
/// oracle `USAGE_HANDLERS` argument wiring:
/// glm `apiKey || accessToken`, kimi/clinepass apiKey else OAuth
/// accessToken (different headers), codebuddy `accessToken || apiKey`,
/// qoder `apiKey || accessToken` (PAT exchanged), xiaomi-mimo handled
/// by [`fetch_xiaomi_mimo_usage`], the rest apiKey only.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UsageCredential {
    ApiKey(String),
    AccessToken(String),
}

impl UsageCredential {
    fn value(&self) -> &str {
        match self {
            Self::ApiKey(v) | Self::AccessToken(v) => v,
        }
    }
}

fn conn_str<'a>(conn: &'a Value, key: &str) -> &'a str {
    conn.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn resolve_usage_credential(provider: &str, conn: &Value) -> Option<UsageCredential> {
    let api_key = conn_str(conn, "apiKey");
    let access = conn_str(conn, "accessToken");
    let pick = |first: &str, second: &str| -> Option<String> {
        if !first.is_empty() {
            Some(first.to_string())
        } else if !second.is_empty() {
            Some(second.to_string())
        } else {
            None
        }
    };
    match provider {
        // OAuth connections store the coding-plan key on accessToken.
        "glm" | "glm-cn" => pick(api_key, access).map(UsageCredential::ApiKey),
        "codebuddy-cn" | "codebuddy-intl" => pick(access, api_key).map(UsageCredential::ApiKey),
        "qoder" | "qoder-cn" => pick(api_key, access).map(UsageCredential::ApiKey),
        "kimi" | "clinepass" => {
            if !api_key.is_empty() {
                Some(UsageCredential::ApiKey(api_key.to_string()))
            } else if !access.is_empty() {
                Some(UsageCredential::AccessToken(access.to_string()))
            } else {
                None
            }
        }
        _ => {
            if api_key.is_empty() {
                None
            } else {
                Some(UsageCredential::ApiKey(api_key.to_string()))
            }
        }
    }
}

/// Oracle `getClineAccessToken`:
/// `workos:`-prefixed (any case) kept as-is; WorkOS JWT shape
/// (`eyJ...<base64url>.<base64url>`) gains the `workos:` prefix.
fn cline_access_token(token: &str) -> String {
    let t = token.trim();
    if t.to_lowercase().starts_with("workos:") {
        return t.to_string();
    }
    let jwtish = t.strip_prefix("eyJ").is_some_and(|rest| {
        let mut parts = rest.splitn(2, '.');
        let head_ok = parts.next().is_some_and(|h| {
            !h.is_empty()
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        });
        let tail_ok = parts.next().is_some_and(|tail| {
            tail.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .count()
                > 0
        });
        head_ok && tail_ok
    });
    if jwtish {
        format!("workos:{t}")
    } else {
        t.to_string()
    }
}

fn kimi_oauth_headers(psd: &Value) -> Vec<(&'static str, String)> {
    let device_id = psd
        .get("deviceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("kimi-{}", now_unix_secs() * 1000));
    let hostname = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());
    let os_name = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    vec![
        ("X-Msh-Platform", "9router".to_string()),
        ("X-Msh-Version", env!("CARGO_PKG_VERSION").to_string()),
        ("X-Msh-Device-Name", hostname),
        (
            "X-Msh-Device-Model",
            format!("{os_name} {}", std::env::consts::ARCH),
        ),
        ("X-Msh-Device-Id", device_id),
    ]
}

/// Qoder PAT (`pt-...`) → job token exchange (oracle
/// `open-sse/services/qoderModels.js:exchangeJobToken`, cached per
/// PAT+region until 5min before expiry). Non-PAT tokens pass through.
/// Exchange failure falls back to the raw token, matching the oracle
/// usage handler's `.catch(() => null)` around resolveQoderCredentials.
async fn resolve_qoder_usage_token(provider: &str, token: &str) -> String {
    if !token.starts_with("pt-") {
        return token.to_string();
    }
    let region = if provider == "qoder-cn" { "cn" } else { "intl" };
    static CACHE: OnceLock<Mutex<HashMap<String, (String, i64)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = format!("{region}:{token}");
    let now_ms = now_unix_secs() * 1000;
    if let Ok(guard) = cache.lock() {
        if let Some((job, expires_at)) = guard.get(&key) {
            if expires_at - now_ms > 5 * 60 * 1000 {
                return job.clone();
            }
        }
    }
    // Operator/test seam: override the exchange base (mocked tests).
    let url = match std::env::var("OPENPROXY_QODER_EXCHANGE_BASE") {
        Ok(base) if !base.trim().is_empty() => {
            format!("{}/api/v1/jobToken/exchange", base.trim_end_matches('/'))
        }
        _ => openproxy_providers::qoder_constants::qoder_job_token_exchange_url(&json!(region)),
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => return token.to_string(),
    };
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "qodercli/1.0.0")
        .header("Cosy-Version", "1.0.0")
        .header("Cosy-ClientType", "5")
        .json(&json!({"personal_token": token}))
        .send()
        .await;
    let Ok(resp) = resp else {
        return token.to_string();
    };
    if !resp.status().is_success() {
        return token.to_string();
    }
    let Ok(data) = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES).await else {
        return token.to_string();
    };
    let Some(job) = data
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return token.to_string();
    };
    let expires_at = data
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(parse_iso_ms)
        .or_else(|| {
            data.get("expires_in")
                .and_then(Value::as_f64)
                .filter(|s| *s > 0.0)
                .map(|s| now_ms + s as i64)
        })
        .unwrap_or(now_ms + 24 * 60 * 60 * 1000);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, (job.to_string(), expires_at));
    }
    job.to_string()
}

async fn fetch_simple_bearer_usage(
    provider: &str,
    credential: &UsageCredential,
    psd: &Value,
) -> Value {
    let api_key = credential.value();
    let (url, plan, _) = simple_bearer_usage_target(provider).unwrap();
    if provider == "minimax" || provider == "minimax-cn" {
        return fetch_minimax_usage(provider, api_key.trim()).await;
    }
    if provider == "commandcode" {
        return fetch_commandcode_usage(api_key.trim()).await;
    }
    if provider == "codebuddy-cn" || provider == "codebuddy-intl" {
        return fetch_codebuddy_usage(provider, api_key.trim()).await;
    }
    if provider == "ollama" {
        return fetch_ollama_usage_full(api_key.trim()).await;
    }
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => return json!({"plan": plan, "message": format!("{plan} error: {e}")}),
    };
    // Qoder PATs must be exchanged for a job token before the quota
    // endpoint accepts them (oracle getQoderUsageFor).
    let resolved_token;
    let api_key = if provider == "qoder" || provider == "qoder-cn" {
        resolved_token = resolve_qoder_usage_token(provider, api_key.trim()).await;
        resolved_token.as_str()
    } else {
        api_key
    };
    let mut get_req = client.get(url);
    match (provider, credential) {
        // Kimi dual auth: apiKey → x-api-key only; OAuth → Bearer + X-Msh-*.
        ("kimi", UsageCredential::ApiKey(_)) => {
            get_req = get_req.header("x-api-key", api_key.trim());
        }
        ("kimi", UsageCredential::AccessToken(_)) => {
            get_req = get_req.header("Authorization", format!("Bearer {}", api_key.trim()));
            for (name, value) in kimi_oauth_headers(psd) {
                get_req = get_req.header(name, value);
            }
        }
        // ClinePass OAuth: Bearer <workos:JWT> + buildClineHeaders set.
        ("clinepass", UsageCredential::AccessToken(_)) => {
            get_req = get_req
                .header(
                    "Authorization",
                    format!("Bearer {}", cline_access_token(api_key)),
                )
                .header("HTTP-Referer", "https://cline.bot")
                .header("X-Title", "Cline")
                .header(
                    "User-Agent",
                    format!("9Router/{}", env!("CARGO_PKG_VERSION")),
                )
                .header("X-PLATFORM", std::env::consts::OS)
                .header("X-CLIENT-TYPE", "9router")
                .header("X-CLIENT-VERSION", env!("CARGO_PKG_VERSION"))
                .header("X-CORE-VERSION", env!("CARGO_PKG_VERSION"))
                .header("X-IS-MULTIROOT", "false");
        }
        ("xiaomi-mimo", _) => {
            get_req = get_req
                .header("Authorization", format!("Bearer {}", api_key.trim()))
                .header("X-Mimo-Source", "mimocode-cli");
        }
        _ => {
            get_req = get_req.header("Authorization", format!("Bearer {}", api_key.trim()));
        }
    }
    let resp = match get_req
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json!({"plan": plan, "message": format!("{plan} error: {e}")}),
    };
    let status = resp.status();
    // Oracle-specific error shapes (kimi.js / glm.js / xiaomi-mimo.js).
    if !status.is_success() && provider == "kimi" {
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        let message =
            openproxy_usage::services::format_kimi_usage_error(json!(status.as_u16()), json!(text))
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| format!("Kimi Coding usage API error ({})", status.as_u16()));
        return json!({"plan": "Kimi Coding", "message": message});
    }
    if !status.is_success() && (provider == "glm" || provider == "glm-cn") {
        if status.as_u16() == 401 {
            return json!({"message": "GLM API key invalid or expired."});
        }
        return json!({"message": format!("GLM quota API error ({}).", status.as_u16())});
    }
    if status.as_u16() == 401 && provider == "xiaomi-mimo" {
        return json!({
            "plan": "Xiaomi MiMo Desktop",
            "message": "Weekly quota requires Xiaomi account session. API key alone is insufficient.",
        });
    }
    if status.as_u16() == 401 || status.as_u16() == 403 {
        if provider == "opencode-go" || provider == "opencode-zen" {
            let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or(Value::Null);
            let subscription_required = body
                .get("error")
                .and_then(|e| e.get("type"))
                .and_then(Value::as_str)
                == Some("EntitlementError");
            let required = if provider == "opencode-go" {
                "OpenCode Go subscription required for this API key."
            } else {
                "OpenCode Zen billing required for this API key."
            };
            let forbidden = if provider == "opencode-go" {
                "OpenCode Go access forbidden for this API key."
            } else {
                "OpenCode Zen access forbidden for this API key."
            };
            return json!({
                "plan": plan,
                "message": if status.as_u16() == 403 && subscription_required {
                    required.to_string()
                } else if status.as_u16() == 403 {
                    forbidden.to_string()
                } else {
                    format!("{plan} authentication failed. Check the API key.")
                },
            });
        }
        return json!({
            "plan": plan,
            "message": format!("{plan} authentication failed. Check the API key."),
        });
    }
    if !status.is_success() {
        let mut message = format!("{plan} usage API error ({})", status.as_u16());
        if provider == "deepseek" || provider == "groq" {
            let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_default();
            if !text.is_empty() {
                let snippet: String = text.chars().take(120).collect();
                message = format!(
                    "{plan} {} API error ({}): {snippet}",
                    if provider == "deepseek" {
                        "balance"
                    } else {
                        "usage"
                    },
                    status.as_u16()
                );
            }
        }
        return json!({"plan": plan, "message": message});
    }
    if provider == "groq" {
        let headers = resp.headers().clone();
        return groq_usage_from_headers(&headers, now_unix_secs() * 1000);
    }
    let data: Value = match read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(_) => {
            return json!({
                "plan": plan,
                "message": format!("{plan} balance response was not JSON."),
            });
        }
    };
    match provider {
        "deepseek" => parse_deepseek_usage(&data),
        "opencode-go" | "opencode-zen" => match parse_opencode_usage(&data, plan) {
            Some(v) => v,
            None => {
                let has_usage = data.get("usage").is_some_and(Value::is_object);
                json!({
                    "plan": plan,
                    "message": if has_usage {
                        format!("{plan} usage response did not contain valid quota data.")
                    } else {
                        format!("{plan} usage response did not contain quota data.")
                    },
                })
            }
        },
        "synthetic" => parse_synthetic_usage(&data),
        "glm" | "glm-cn" => parse_glm_quota_response(&data, provider),
        "kimi" => parse_kimi_usage_response(&data),
        "clinepass" => parse_clinepass_usage_response(&data),
        "xiaomi-mimo" => parse_xiaomi_mimo_usage_response(&data),
        "vercel-ai-gateway" => parse_vercel_ai_gateway_usage_response(&data),
        "qoder" | "qoder-cn" => parse_qoder_usage_response(&data),
        "ollama" => parse_ollama_usage_response(&data),
        _ => json!({"plan": plan, "message": format!("Usage API not implemented for {provider}")}),
    }
}

// ClinePass (api.cline.bot usage-limits): Bearer apiKey, windowsed quotas.

fn grok_b64url_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| *b != b'=' && *b != b'\n' && *b != b'\r')
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let v1 = val(bytes[i])?;
        let v2 = val(bytes[i + 1])?;
        out.push((v1 << 2) | (v2 >> 4));
        if i + 2 < bytes.len() {
            let v3 = val(bytes[i + 2])?;
            out.push(((v2 & 0x0f) << 4) | (v3 >> 2));
            if i + 3 < bytes.len() {
                let v4 = val(bytes[i + 3])?;
                out.push(((v3 & 0x03) << 6) | v4);
                i += 4;
                continue;
            }
            i += 3;
            continue;
        }
        i += 2;
    }
    Some(out)
}
fn grok_plan_from_access_token(token: &str) -> String {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 {
        return String::new();
    }
    let bytes = match grok_b64url_decode(parts[1]) {
        Some(b) => b,
        None => return String::new(),
    };
    let v: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    match v.get("tier").and_then(Value::as_i64) {
        Some(0) => "Free".to_string(),
        Some(1) => "SuperGrok".to_string(),
        Some(2) => "X Basic".to_string(),
        Some(3) => "X Premium".to_string(),
        Some(4) => "X Premium Plus".to_string(),
        Some(5) => "SuperGrok Heavy".to_string(),
        Some(6) => "SuperGrok Lite".to_string(),
        _ => String::new(),
    }
}

fn cursor_cents_to_usd(cents: f64) -> f64 {
    ((cents / 100.0) * 100.0).round() / 100.0
}
fn cursor_remaining_from_percent_used(percent_used: f64) -> f64 {
    let used = if percent_used.is_finite() {
        percent_used.clamp(0.0, 100.0)
    } else {
        0.0
    };
    (100.0 - used).max(0.0)
}
fn cursor_add_plan_spend_quotas(quotas: &mut serde_json::Map<String, Value>, data: &Value) -> bool {
    let Some(plan_usage) = data.get("planUsage").and_then(Value::as_object) else {
        return false;
    };
    let limit_cents = to_finite_number(plan_usage.get("limit"), 0.0);
    let used_cents = to_finite_number(
        plan_usage
            .get("includedSpend")
            .or_else(|| plan_usage.get("totalSpend")),
        0.0,
    );
    let remaining_cents = to_finite_number(
        plan_usage.get("remaining"),
        (limit_cents - used_cents).max(0.0),
    );
    let reset_at = data
        .get("billingCycleEnd")
        .map(parse_reset_time)
        .unwrap_or(Value::Null);
    if limit_cents > 0.0 {
        let total = cursor_cents_to_usd(limit_cents);
        let used = cursor_cents_to_usd(used_cents);
        let remaining_usd = cursor_cents_to_usd(remaining_cents);
        let remaining_pct =
            if let Some(tp) = plan_usage.get("totalPercentUsed").and_then(Value::as_f64) {
                cursor_remaining_from_percent_used(tp)
            } else if total > 0.0 {
                (remaining_usd / total) * 100.0
            } else {
                0.0
            };
        quotas.insert("Plan (USD)".into(), json!({"used": jnum(used), "total": jnum(total), "remainingPercentage": jnum(remaining_pct), "resetAt": reset_at.clone()}));
    } else if let Some(tp) = plan_usage.get("totalPercentUsed").and_then(Value::as_f64) {
        let used = if tp.is_finite() {
            tp.clamp(0.0, 100.0)
        } else {
            0.0
        };
        quotas.insert("Included usage".into(), json!({"used": jnum(used), "total": 100, "remainingPercentage": jnum(cursor_remaining_from_percent_used(used)), "resetAt": reset_at.clone()}));
    }
    if let Some(v) = plan_usage.get("autoPercentUsed").and_then(Value::as_f64) {
        let used = if v.is_finite() {
            v.clamp(0.0, 100.0)
        } else {
            0.0
        };
        quotas.insert("Auto models (%)".into(), json!({"used": jnum(used), "total": 100, "remainingPercentage": jnum(cursor_remaining_from_percent_used(used)), "resetAt": reset_at.clone()}));
    }
    if let Some(v) = plan_usage.get("apiPercentUsed").and_then(Value::as_f64) {
        let used = if v.is_finite() {
            v.clamp(0.0, 100.0)
        } else {
            0.0
        };
        quotas.insert("Named models (%)".into(), json!({"used": jnum(used), "total": 100, "remainingPercentage": jnum(cursor_remaining_from_percent_used(used)), "resetAt": reset_at.clone()}));
    }
    !quotas.is_empty()
}
fn cursor_add_on_demand_quota(quotas: &mut serde_json::Map<String, Value>, data: &Value) {
    let Some(spend) = data.get("spendLimitUsage").and_then(Value::as_object) else {
        return;
    };
    let individual_limit = to_finite_number(spend.get("individualLimit"), 0.0);
    let pooled_limit = to_finite_number(spend.get("pooledLimit"), 0.0);
    let reset_at = data
        .get("billingCycleEnd")
        .map(parse_reset_time)
        .unwrap_or(Value::Null);
    if individual_limit > 0.0 {
        let used = cursor_cents_to_usd(to_finite_number(spend.get("individualUsed"), 0.0));
        let total = cursor_cents_to_usd(individual_limit);
        let remaining_usd = cursor_cents_to_usd(to_finite_number(
            spend.get("individualRemaining"),
            (individual_limit - to_finite_number(spend.get("individualUsed"), 0.0)).max(0.0),
        ));
        quotas.insert("On-demand (USD)".into(), json!({"used": jnum(used), "total": jnum(total), "remainingPercentage": jnum(if total>0.0 {(remaining_usd/total)*100.0} else {0.0}), "resetAt": reset_at}));
        return;
    }
    if pooled_limit > 0.0 {
        let used = cursor_cents_to_usd(to_finite_number(spend.get("pooledUsed"), 0.0));
        let total = cursor_cents_to_usd(pooled_limit);
        let remaining_usd = cursor_cents_to_usd(to_finite_number(
            spend.get("pooledRemaining"),
            (pooled_limit - to_finite_number(spend.get("pooledUsed"), 0.0)).max(0.0),
        ));
        quotas.insert("Team on-demand (USD)".into(), json!({"used": jnum(used), "total": jnum(total), "remainingPercentage": jnum(if total>0.0 {(remaining_usd/total)*100.0} else {0.0}), "resetAt": reset_at}));
    }
}
fn cursor_add_auth_usage_quotas(quotas: &mut serde_json::Map<String, Value>, data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    let reset_at = data
        .get("startOfMonth")
        .map(parse_reset_time)
        .unwrap_or(Value::Null);
    let mut added = false;
    for (k, bucket) in obj {
        let Some(b) = bucket.as_object() else {
            continue;
        };
        let total = to_finite_number(b.get("maxRequestUsage"), 0.0);
        if total <= 0.0 {
            continue;
        }
        let used = to_finite_number(b.get("numRequests"), 0.0);
        quotas.insert(format!("{k} requests"), json!({"used": jnum(used), "total": jnum(total), "remainingPercentage": jnum(if total>0.0 {((total-used)/total*100.0).max(0.0)} else {0.0}), "resetAt": reset_at.clone()}));
        added = true;
    }
    added
}
async fn fetch_cursor_usage(access_token: &str, psd: &Value) -> Value {
    let token = access_token.trim();
    if token.is_empty() {
        return json!({"message":"Cursor access token not available. Reconnect Cursor to view quota."});
    }
    let machine_id = psd.get("machineId").and_then(Value::as_str).unwrap_or("");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let period_url = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
    let plan_url = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetPlanInfo";
    let auth_usage_url = "https://api2.cursor.sh/auth/usage";
    let clean_token = if token.contains("::") {
        token.split("::").nth(1).unwrap_or(token)
    } else {
        token
    };
    // Oracle uses buildCursorHeaders/checksum; we compute checksum via ported helper.
    let effective_machine_id = if !machine_id.is_empty() {
        machine_id.to_string()
    } else {
        openproxy_providers::cursor_checksum::generate_hashed_64_hex(
            &Value::String(clean_token.to_string()),
            Some(&Value::String("machineId".to_string())),
        )
        .unwrap_or_default()
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    let checksum = openproxy_providers::cursor_checksum::generate_cursor_checksum(
        &Value::String(effective_machine_id.clone()),
        now_ms,
    )
    .unwrap_or_default();
    let client_key = openproxy_providers::cursor_checksum::generate_hashed_64_hex(
        &Value::String(clean_token.to_string()),
        None,
    )
    .unwrap_or_default();
    let session_id = openproxy_providers::cursor_checksum::generate_session_id(&Value::String(
        clean_token.to_string(),
    ))
    .unwrap_or_default();
    let req_id = format!("{}-{}", now_ms as u64, std::process::id());
    let mk = |url: &str| {
        let mut r = client
            .post(url)
            .header("Authorization", format!("Bearer {clean_token}"))
            .header("connect-accept-encoding", "gzip")
            .header("connect-protocol-version", "1")
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .header("user-agent", "connect-es/1.6.1")
            .header("x-amzn-trace-id", format!("Root={req_id}"))
            .header("x-cursor-client-version", "3.12.17")
            .header("x-cursor-client-type", "ide")
            .header(
                "x-cursor-client-os",
                if cfg!(target_os = "macos") {
                    "macos"
                } else if cfg!(target_os = "windows") {
                    "windows"
                } else {
                    "linux"
                },
            )
            .header(
                "x-cursor-client-arch",
                if cfg!(target_arch = "aarch64") {
                    "aarch64"
                } else {
                    "x64"
                },
            )
            .header("x-cursor-client-device-type", "desktop")
            .header("x-cursor-config-version", req_id.clone())
            .header("x-cursor-timezone", "UTC")
            .header("x-ghost-mode", "true")
            .header("x-request-id", req_id.clone());
        if !checksum.is_empty() {
            r = r.header("x-cursor-checksum", checksum.clone());
        }
        if !client_key.is_empty() {
            r = r.header("x-client-key", client_key.clone());
        }
        if !session_id.is_empty() {
            r = r.header("x-session-id", session_id.clone());
        }
        r.body("{}")
    };
    let period_resp = match mk(period_url).send().await {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("Cursor error: {e}")}),
    };
    let period_status = period_resp.status().as_u16();
    if period_status == 401 || period_status == 403 {
        return json!({"plan":"Cursor","message":"Cursor authentication failed. Reconnect the Cursor provider."});
    }
    let mut quotas = serde_json::Map::new();
    let mut period_data: Option<Value> = None;
    if period_resp.status().is_success() {
        let data: Value = read_json_capped::<Value>(period_resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or(Value::Null);
        cursor_add_plan_spend_quotas(&mut quotas, &data);
        cursor_add_on_demand_quota(&mut quotas, &data);
        period_data = Some(data);
    }
    if quotas.is_empty() {
        let auth_resp = client
            .get(auth_usage_url)
            .header("Authorization", format!("Bearer {clean_token}"))
            .header("Accept", "application/json")
            .send()
            .await;
        if let Ok(resp) = auth_resp {
            if resp.status().is_success() {
                let data: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .unwrap_or(Value::Null);
                cursor_add_auth_usage_quotas(&mut quotas, &data);
            } else if !(200..300).contains(&period_status) {
                return json!({"plan":"Cursor","message": format!("Cursor usage API error ({period_status})")});
            }
        }
    }
    if quotas.is_empty() {
        let msg = period_data
            .as_ref()
            .and_then(|d| d.get("displayMessage"))
            .and_then(Value::as_str)
            .unwrap_or("Cursor connected. No quota data returned for this plan.");
        return json!({"plan":"Cursor","message": msg});
    }
    let mut plan = "Cursor".to_string();
    if let Ok(resp) = mk(plan_url).send().await {
        if resp.status().is_success() {
            let data: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or(Value::Null);
            if let Some(name) = data
                .get("planInfo")
                .and_then(|p| p.get("planName"))
                .and_then(Value::as_str)
            {
                let name = name.trim();
                if !name.is_empty() {
                    plan = format!("Cursor {name}");
                }
            }
        }
    }
    json!({"plan":plan,"quotas":Value::Object(quotas)})
}

fn minimax_code_site(provider: &str) -> (&'static str, &'static str, &'static str) {
    if provider == "minimax-code-global" {
        (
            "https://agent.minimax.io",
            "https://platform.minimax.io",
            "en",
        )
    } else {
        (
            "https://agent.minimaxi.com",
            "https://www.minimaxi.com",
            "zh",
        )
    }
}
fn md5_hex_str(s: &str) -> String {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(s.as_bytes());
    format!("{:x}", h.finalize())
}
fn percent_encode_path_query(s: &str) -> String {
    // JS encodeURIComponent leaves A-Z a-z 0-9 - _ . ! ~ * ' ( )
    let mut out = String::new();
    for b in s.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{:02X}", b));
        }
    }
    out
}
fn minimax_signed_headers(
    path_and_query: &str,
    body_json: Option<&str>,
    now_ms: i64,
) -> (String, String, String) {
    let ts = (now_ms / 1000).to_string();
    let now_s = now_ms.to_string();
    let at = percent_encode_path_query(path_and_query);
    let yy = if let Some(body) = body_json {
        md5_hex_str(&format!("{at}_{body}{}ooui", md5_hex_str(&now_s)))
    } else {
        md5_hex_str(&format!("{at}_{{}}{}ooui", md5_hex_str(&now_s)))
    };
    let sig = if let Some(body) = body_json {
        md5_hex_str(&format!("{ts}I*7Cf%WZ#S&%1RlZJ&C2{body}"))
    } else {
        md5_hex_str(&format!("{ts}I*7Cf%WZ#S&%1RlZJ&C2"))
    };
    (yy, ts, sig)
}
async fn minimax_code_account_call(
    client: &reqwest::Client,
    site_agent: &str,
    path: &str,
    access: &str,
    user_id: &str,
    body: Option<Value>,
    lang: &str,
) -> Result<Value, String> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let tz = 0_i64;
    let mut url = reqwest::Url::parse(&format!("{site_agent}{path}")).map_err(|e| e.to_string())?;
    {
        let mut qp = url.query_pairs_mut();
        for (k, v) in [
            ("device_platform", "mcode"),
            ("biz_id", "3"),
            ("app_id", "3001"),
            ("version_code", "22201"),
            ("unix", &now_ms.to_string()),
            ("timezone_offset", &tz.to_string()),
            ("sys_language", lang),
            ("lang", lang),
            ("device_id", "0"),
            ("os_name", "darwin"),
            ("browser_name", "mcode"),
            ("user_id", if user_id.is_empty() { "0" } else { user_id }),
            ("client", "mcode"),
        ] {
            qp.append_pair(k, v);
        }
    }
    let path_q = format!("{}?{}", url.path(), url.query().unwrap_or(""));
    let body_s = body.as_ref().map(|b| b.to_string());
    let (yy, ts, sig) = minimax_signed_headers(&path_q, body_s.as_deref(), now_ms);
    let mut req = if body_s.is_some() {
        client.post(url.clone())
    } else {
        client.get(url.clone())
    };
    req = req
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("User-Agent", "MiniMaxCode")
        .header("Authorization", format!("Bearer {access}"))
        .header("yy", yy)
        .header("x-timestamp", ts)
        .header("x-signature", sig);
    let resp = if let Some(b) = body_s {
        req.body(b).send().await
    } else {
        req.send().await
    };
    let resp = resp.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if status == 401 || status == 403 {
        return Err(format!("auth:{status}"));
    }
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| "not JSON".to_string())?;
    if let Some(code) = v
        .get("statusInfo")
        .and_then(|s| s.get("code"))
        .and_then(Value::as_i64)
    {
        if code != 0 {
            return Err(format!("status {code}"));
        }
    }
    if let Some(code) = v
        .get("base_resp")
        .and_then(|s| s.get("status_code"))
        .and_then(Value::as_i64)
    {
        if code != 0 {
            return Err(format!("status {code}"));
        }
    }
    Ok(v)
}
async fn fetch_minimax_code_usage(provider: &str, conn: &Value) -> Value {
    let (site_agent, site_platform, lang) = minimax_code_site(provider);
    let mut access = conn
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if access.is_empty() {
        let is_lease = conn.get("authType").and_then(Value::as_str) == Some("mcode-lease");
        if is_lease {
            match openproxy_providers::minimax_code_lease::get_lease_token(
                conn.clone(),
                Value::Null,
            )
            .await
            {
                Ok(tok) => {
                    access = tok
                        .get("accessToken")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                }
                Err(e) => {
                    // Oracle propagates lease broker errors (unavailable/auth required/protocol mismatch).
                    return json!({"message": e});
                }
            }
        }
        if access.is_empty() {
            return json!({"message": format!("Usage API not implemented for {provider}")});
        }
    }
    let psd = conn
        .get("providerSpecificData")
        .cloned()
        .unwrap_or(json!({}));
    let mut user_id = psd
        .get("realUserID")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut who: Option<Value> = None;
    if user_id.is_empty() {
        match minimax_code_account_call(
            &client,
            site_agent,
            "/v1/api/user/info",
            &access,
            "0",
            None,
            lang,
        )
        .await
        {
            Ok(env) => {
                let d = env.get("data").cloned().unwrap_or(json!({}));
                let u = d
                    .get("userInfo")
                    .or_else(|| d.get("user_info"))
                    .or_else(|| env.get("userInfo"))
                    .or_else(|| env.get("user_info"))
                    .cloned()
                    .unwrap_or(json!({}));
                user_id = u
                    .get("realUserID")
                    .or_else(|| u.get("real_user_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                who = Some(u);
            }
            Err(e) if e.starts_with("auth:") => {
                return json!({"message":"MiniMax Code sign-in expired — unauthorized, please re-authorize"});
            }
            Err(e) => return json!({"message": format!("MiniMax Code usage error: {e}")}),
        }
    }
    if user_id.is_empty() {
        return json!({"message":"MiniMax Code usage: no user id in account response"});
    }
    // membership
    let membership = minimax_code_account_call(
        &client,
        site_agent,
        "/matrix/api/v1/commerce/get_membership_info",
        &access,
        &user_id,
        Some(json!({})),
        lang,
    )
    .await
    .ok();
    let mut quotas = serde_json::Map::new();
    let mut plan = "Free".to_string();
    let mut plan_expires_at: Option<Value> = None;
    if let Some(m) = membership {
        let parsed = openproxy_providers::minimax_code_usage::parse_membership_value(&m)
            .unwrap_or(json!({}));
        let has_token_plan = parsed.get("hasTokenPlan").and_then(Value::as_bool);
        let tier = parsed.get("tier").and_then(Value::as_str).unwrap_or("");
        if has_token_plan == Some(true) {
            plan = if tier.is_empty() {
                "M Plan".into()
            } else {
                format!("M Plan {tier}")
            };
        }
        if let Some(b) = parsed.get("balance") {
            let n = to_finite_number(Some(b), 0.0);
            quotas.insert(
                "Credits".into(),
                json!({"used":0,"total":jnum(n),"isCreditBalance":true,"currency":"credits"}),
            );
        }
        if let Some(exp) = parsed.get("expiresAt").and_then(Value::as_i64) {
            if exp > 0 {
                let ms = if exp < 1_000_000_000_000 {
                    exp * 1000
                } else {
                    exp
                };
                plan_expires_at = Some(Value::String(chrono_like_iso_from_ms(ms)));
            }
        }
        let op_group = parsed
            .get("opGroupId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if has_token_plan == Some(true) && !op_group.is_empty() {
            let resp = client
                .get(format!(
                    "{site_platform}/v1/api/openplatform/coding_plan/remains"
                ))
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {access}"))
                .header("X-Group-Id", op_group)
                .send()
                .await;
            if let Ok(r) = resp {
                let status = r.status().as_u16();
                let text = read_text_capped(r, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .unwrap_or_default();
                if (200..300).contains(&status) {
                    if let Ok(body) = serde_json::from_str::<Value>(&text) {
                        if let Ok(windows) =
                            openproxy_providers::minimax_code_usage::parse_plan_windows_value(&body)
                        {
                            if let Some(arr) = windows.as_array() {
                                for w in arr {
                                    if let Some(name) = w.get("name").and_then(Value::as_str) {
                                        quotas.insert(name.to_string(), w.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if quotas.is_empty() {
        quotas.insert("Plan".into(), json!({"name":"Plan","used":0,"total":0,"resetAt":Value::Null,"message":"No usage data returned"}));
    }
    let user = who
        .as_ref()
        .and_then(|u| {
            u.get("email")
                .or_else(|| u.get("name"))
                .and_then(Value::as_str)
        })
        .map(str::to_string)
        .or(Some(user_id));
    let mut out = json!({"quotas": Value::Object(quotas), "plan": plan, "user": user});
    if let Some(exp) = plan_expires_at {
        out["planExpiresAt"] = exp;
    }
    out
}
fn parse_kiro_usage_response(data: &Value) -> Value {
    let usage_list = data
        .get("usageBreakdownList")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut quotas = serde_json::Map::new();
    let reset_at = data
        .get("nextDateReset")
        .or_else(|| data.get("resetDate"))
        .map(parse_reset_time)
        .unwrap_or(Value::Null);
    for breakdown in usage_list {
        let resource = breakdown
            .get("resourceType")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_lowercase();
        let used = to_finite_number(breakdown.get("currentUsageWithPrecision"), 0.0);
        let total = to_finite_number(breakdown.get("usageLimitWithPrecision"), 0.0);
        quotas.insert(resource.clone(), json!({"used": jnum(used), "total": jnum(total), "remaining": jnum((total-used).max(0.0)), "resetAt": reset_at.clone(), "unlimited": false}));
        if let Some(free) = breakdown.get("freeTrialInfo") {
            let f_used = to_finite_number(free.get("currentUsageWithPrecision"), 0.0);
            let f_total = to_finite_number(free.get("usageLimitWithPrecision"), 0.0);
            let f_reset = free
                .get("freeTrialExpiry")
                .map(parse_reset_time)
                .unwrap_or(reset_at.clone());
            quotas.insert(format!("{resource}_freetrial"), json!({"used": jnum(f_used), "total": jnum(f_total), "remaining": jnum((f_total-f_used).max(0.0)), "resetAt": f_reset, "unlimited": false}));
        }
    }
    json!({"plan": data.get("subscriptionInfo").and_then(|s| s.get("subscriptionTitle")).and_then(Value::as_str).unwrap_or("Kiro"), "quotas": Value::Object(quotas)})
}

async fn fetch_kiro_usage(access_token: &str, psd: &Value) -> Value {
    let auth_method = psd
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("builder-id");
    let is_api_key = auth_method == "api_key";
    let is_external = auth_method == "external_idp";
    let profile_arn = psd
        .get("profileArn")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut saw_auth = false;
    let mut errors: Vec<String> = Vec::new();
    // attempt 1: codewhisperer GET
    let url = "https://codewhisperer.us-east-1.amazonaws.com/getUsageLimits?isEmailRequired=true&origin=AI_EDITOR&resourceType=AGENTIC_REQUEST";
    let mut req = client
        .get(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Accept", "application/json")
        .header("x-amz-user-agent", "aws-sdk-js/1.0.0 KiroIDE")
        .header("user-agent", "aws-sdk-js/1.0.0 KiroIDE");
    if is_api_key {
        req = req.header("tokentype", "API_KEY");
    }
    if is_external {
        req = req.header("TokenType", "EXTERNAL_IDP");
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_default();
            if (200..300).contains(&status) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    return parse_kiro_usage_response(&v);
                }
            } else {
                if status == 401 || status == 403 {
                    saw_auth = true;
                }
                errors.push(format!("codewhisperer-get:{status}"));
            }
        }
        Err(e) => errors.push(format!("codewhisperer-get:{e}")),
    }
    // attempt 2: codewhisperer POST
    let mut body = json!({"origin":"AI_EDITOR","resourceType":"AGENTIC_REQUEST"});
    if !profile_arn.is_empty() {
        body["profileArn"] = json!(profile_arn);
    }
    let mut req = client
        .post("https://codewhisperer.us-east-1.amazonaws.com")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/x-amz-json-1.0")
        .header("x-amz-target", "AmazonCodeWhispererService.GetUsageLimits")
        .header("Accept", "application/json");
    if is_api_key {
        req = req.header("tokentype", "API_KEY");
    }
    if is_external {
        req = req.header("TokenType", "EXTERNAL_IDP");
    }
    match req.json(&body).send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_default();
            if (200..300).contains(&status) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    return parse_kiro_usage_response(&v);
                }
            } else {
                if status == 401 || status == 403 {
                    saw_auth = true;
                }
                errors.push(format!("codewhisperer-post:{status}"));
            }
        }
        Err(e) => errors.push(format!("codewhisperer-post:{e}")),
    }
    // attempt 3: q GET
    let mut q = "https://q.us-east-1.amazonaws.com/getUsageLimits?origin=AI_EDITOR&resourceType=AGENTIC_REQUEST".to_string();
    if !profile_arn.is_empty() {
        q.push_str(&format!("&profileArn={}", profile_arn));
    }
    let mut req = client
        .get(&q)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Accept", "application/json");
    if is_api_key {
        req = req.header("tokentype", "API_KEY");
    }
    if is_external {
        req = req.header("TokenType", "EXTERNAL_IDP");
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_default();
            if (200..300).contains(&status) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    return parse_kiro_usage_response(&v);
                }
            } else {
                if status == 401 || status == 403 {
                    saw_auth = true;
                }
                errors.push(format!("q-get:{status}"));
            }
        }
        Err(e) => errors.push(format!("q-get:{e}")),
    }
    if saw_auth && auth_method == "idc" {
        return json!({"message":"Kiro quota API is unavailable for the current AWS IAM Identity Center session. Chat may still work. If this persists after renewing your session, reconnect Kiro.","quotas":{}});
    }
    if saw_auth && (auth_method == "google" || auth_method == "github") {
        return json!({"message":"Kiro quota API authentication expired. Chat may still work.","quotas":{}});
    }
    if saw_auth {
        return json!({"message":"Kiro quota API rejected the current token. Chat may still work.","quotas":{}});
    }
    json!({"message": if errors.is_empty() { "Kiro quota API unavailable.".to_string() } else { format!("Kiro usage unavailable: {}", errors.join("; ")) }, "quotas": {}})
}
fn parse_grok_cli_usage(billing: &Value, user: Option<&Value>, access_token: &str) -> Value {
    // Prefer the ported oracle parser; keep token-tier override (oracle sets
    // parsed.plan = planFromAccessToken(accessToken) || parsed.plan).
    let mut parsed =
        openproxy_usage::services::parse_grok_cli_billing(billing.clone(), user.cloned())
            .unwrap_or_else(|_| json!({"plan":"Grok","quotas":{}}));
    let token_plan = grok_plan_from_access_token(access_token);
    if !token_plan.is_empty() {
        if let Some(obj) = parsed.as_object_mut() {
            obj.insert("plan".into(), Value::String(token_plan));
        }
    }
    let plan = parsed
        .get("plan")
        .cloned()
        .unwrap_or_else(|| Value::String("Grok".into()));
    let quotas = parsed.get("quotas").cloned().unwrap_or_else(|| json!({}));
    let has_quotas = quotas.as_object().map(|m| !m.is_empty()).unwrap_or(false);
    if !has_quotas {
        let subscription_access = parsed
            .get("subscriptionAccess")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let msg = if subscription_access {
            "Subscription access is active; Grok does not expose a numeric included quota."
        } else {
            "Grok Build connected, but no credit allotment was returned. Free promo may be exhausted."
        };
        return json!({"plan": plan, "message": msg, "quotas": {}});
    }
    // Oracle omits message when quota rows exist.
    json!({"plan": plan, "quotas": quotas})
}
async fn fetch_grok_cli_usage(access_token: &str, psd: &Value) -> Value {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut req = client
        .get("https://cli-chat-proxy.grok.com/v1/billing?format=credits")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Accept", "application/json")
        .header("User-Agent", "grok-cli/1.0.44")
        .header("x-xai-token-auth", "xai-grok-cli")
        .header("x-grok-client-identifier", "grok-cli")
        .header("x-grok-client-version", "1.0.44")
        .header("x-grok-client-mode", "headless");
    if let Some(email) = psd.get("email").and_then(Value::as_str) {
        req = req.header("x-email", email);
    }
    if let Some(uid) = psd
        .get("userId")
        .or_else(|| psd.get("principalId"))
        .and_then(Value::as_str)
    {
        req = req.header("x-userid", uid);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("Grok CLI usage error: {e}")}),
    };
    let status = resp.status();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return json!({"message":"Grok CLI authentication expired. Please re-authorize."});
    }
    if !status.is_success() {
        return json!({"message": format!("Grok CLI billing API error ({}){}", status.as_u16(), if text.is_empty(){String::new()} else {format!(": {}", text.chars().take(200).collect::<String>())})});
    }
    let billing: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !billing.is_object() {
        return json!({"message":"Grok CLI billing response was not JSON."});
    }
    // best-effort user profile (oracle fetches in parallel)
    let user: Option<Value> = match client
        .get("https://cli-chat-proxy.grok.com/v1/user?include=subscription")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Accept", "application/json")
        .header("User-Agent", "grok-cli/1.0.44")
        .header("x-xai-token-auth", "xai-grok-cli")
        .header("x-grok-client-identifier", "grok-cli")
        .header("x-grok-client-version", "1.0.44")
        .header("x-grok-client-mode", "headless")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES)
            .await
            .ok(),
        _ => None,
    };
    let mut out = parse_grok_cli_usage(&billing, user.as_ref(), access_token);
    let has_quotas = out
        .get("quotas")
        .and_then(Value::as_object)
        .map(|m| !m.is_empty())
        .unwrap_or(false);
    if !has_quotas {
        // best-effort gRPC-web GetGrokCreditsConfig (oracle fallback)
        let grpc = client
            .post("https://grok.com/grok_api_v2.GrokBuildBilling/GetGrokCreditsConfig")
            .header("Authorization", format!("Bearer {access_token}"))
            .header("Content-Type", "application/grpc-web+proto")
            .header("X-Grpc-Web", "1")
            .header("Accept", "application/grpc-web+proto")
            .body(vec![0u8, 0, 0, 0, 0])
            .send()
            .await;
        if let Ok(r) = grpc {
            if r.status().is_success() {
                if let Ok(bytes) = read_body_capped(r, MAX_UPSTREAM_BODY_BYTES).await {
                    let buf =
                        json!({"$buffer": bytes.iter().map(|b| *b as u64).collect::<Vec<u64>>()});
                    if let Ok(Some(decoded)) =
                        openproxy_usage::services::decode_grok_credits_frame(buf)
                    {
                        if let Some(pct) = decoded.get("percentUsed").and_then(Value::as_f64) {
                            let used = pct.clamp(0.0, 100.0).round();
                            let reset_at = decoded.get("resetAt").cloned().unwrap_or(Value::Null);
                            out = json!({"plan": out.get("plan").cloned().unwrap_or(Value::String("Grok".into())), "quotas": {"Weekly SuperGrok": {"used": jnum(used), "total": 100, "remainingPercentage": jnum((100.0-used).max(0.0)), "resetAt": reset_at, "unlimited": false}}});
                        }
                    }
                }
            }
        }
    }
    out
}
fn antigravity_important_model(model_key: &str) -> bool {
    matches!(
        model_key,
        "gemini-4-carbon-high"
            | "gemini-4-carbon-medium"
            | "gemini-4-carbon-low"
            | "gemini-4-argon-high"
            | "gemini-4-argon-medium"
            | "gemini-4-argon-low"
            | "gemini-3.8-flash-high"
            | "gemini-3.8-flash-medium"
            | "gemini-3.8-flash-low"
            | "gemini-3.7-flash-high"
            | "gemini-3.7-flash-medium"
            | "gemini-3.7-flash-low"
            | "gemini-3.6-flash-high"
            | "gemini-3.6-flash-medium"
            | "gemini-3.6-flash-low"
            | "gemini-3.1-pro-high"
            | "gemini-pro-agent"
            | "gemini-3.1-pro-low"
            | "claude-sonnet-5-5-high"
            | "claude-sonnet-5-5-medium"
            | "claude-sonnet-5-5-low"
            | "claude-sonnet-5-5"
            | "claude-opus-5-5-high"
            | "claude-opus-5-5-medium"
            | "claude-opus-5-5-low"
            | "claude-opus-5-5"
            | "claude-sonnet-4-6"
            | "claude-opus-4-6-thinking"
            | "gpt-oss-120b-medium"
            | "gemini-3.1-flash-image"
    )
}

fn parse_antigravity_usage_response(data: &Value, plan: &str, include_models: bool) -> Value {
    let mut quotas = serde_json::Map::new();
    // Oracle skips per-model quotas for free tier (only weekly/session overlay is meaningful).
    if include_models {
        if let Some(models) = data.get("models").and_then(Value::as_object) {
            for (model_key, info) in models {
                if info.get("isInternal").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if !antigravity_important_model(model_key) {
                    continue;
                }
                let Some(quota_info) = info.get("quotaInfo") else {
                    continue;
                };
                // Oracle: `info.quotaInfo.remainingFraction || 0` (missing => 0).
                let remaining_fraction = quota_info
                    .get("remainingFraction")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let total = 1000.0_f64;
                let remaining = (total * remaining_fraction).round();
                let used = (total - remaining).max(0.0);
                let mut row = serde_json::Map::new();
                row.insert("used".into(), jnum(used));
                row.insert("total".into(), jnum(total));
                row.insert(
                    "resetAt".into(),
                    quota_info
                        .get("resetTime")
                        .map(parse_reset_time)
                        .unwrap_or(Value::Null),
                );
                row.insert(
                    "remainingPercentage".into(),
                    jnum(remaining_fraction * 100.0),
                );
                row.insert("unlimited".into(), Value::Bool(false));
                if let Some(name) = info.get("displayName").and_then(Value::as_str) {
                    row.insert("displayName".into(), Value::String(name.to_string()));
                }
                quotas.insert(model_key.clone(), Value::Object(row));
            }
        }
    }
    json!({"plan": plan, "quotas": Value::Object(quotas)})
}

fn antigravity_reconcile_weekly(quotas: &mut serde_json::Map<String, Value>) {
    // Oracle reconciles against per-model rows before merging weekly session rows.
    let entries: Vec<(String, Value)> =
        quotas.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let argon: Vec<&(String, Value)> = entries
        .iter()
        .filter(|(k, _)| {
            k.starts_with("gemini-") && k.contains("argon") && !k.ends_with("_session")
        })
        .collect();
    let gemini: Vec<&(String, Value)> = entries
        .iter()
        .filter(|(k, _)| {
            k.starts_with("gemini-")
                && !k.contains("image")
                && !k.contains("argon")
                && !k.ends_with("_session")
        })
        .collect();
    let claude: Vec<&(String, Value)> = entries
        .iter()
        .filter(|(k, _)| k.starts_with("claude-") && !k.ends_with("_session"))
        .collect();
    for (session_key, family) in [
        ("gemini_argon_session", argon),
        ("gemini_session", gemini),
        ("claude_gpt_session", claude),
    ] {
        if family.is_empty() {
            continue;
        }
        let Some(session) = quotas.get(session_key).cloned() else {
            continue;
        };
        let session_rem = session
            .get("remainingPercentage")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if session_rem <= 0.0 {
            continue;
        }
        let all_exhausted = family.iter().all(|(_, q)| {
            q.get("remainingPercentage")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                == 0.0
        });
        if !all_exhausted {
            continue;
        }
        let mut max_reset: Option<String> = None;
        for (_, q) in &family {
            if let Some(r) = q.get("resetAt").and_then(Value::as_str) {
                let replace = match &max_reset {
                    None => true,
                    Some(cur) => r > cur.as_str(),
                };
                if replace {
                    max_reset = Some(r.to_string());
                }
            }
        }
        if let Some(obj) = quotas.get_mut(session_key).and_then(Value::as_object_mut) {
            if let Some(total) = obj.get("total").cloned() {
                obj.insert("used".into(), total);
            }
            obj.insert("remainingPercentage".into(), json!(0));
            if let Some(mr) = max_reset {
                obj.insert("resetAt".into(), Value::String(mr));
            }
        }
    }
}
async fn fetch_antigravity_usage(access_token: &str, project_id: &str) -> Value {
    let mut plan = "Unknown".to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut project = project_id.trim().to_string();
    // best-effort subscription info (project + plan)
    let sub = client.post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "antigravity/1.104.0 darwin/arm64")
        .header("Content-Type", "application/json")
        .body(r#"{"metadata":{"ideType":"ANTIGRAVITY","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"},"mode":1}"#)
        .send().await;
    let mut subscription_info: Option<Value> = None;
    if let Ok(resp) = sub {
        if resp.status().is_success() {
            if let Ok(data) = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES).await {
                if project.is_empty() {
                    project = data
                        .get("cloudaicompanionProject")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                if let Some(name) = data
                    .get("currentTier")
                    .and_then(|t| t.get("name"))
                    .and_then(Value::as_str)
                {
                    if !name.is_empty() {
                        plan = name.to_string();
                    }
                }
                subscription_info = Some(data);
            }
        }
    }
    let body = if project.is_empty() {
        json!({})
    } else {
        json!({"project": project.clone()})
    };
    let resp = match client
        .post("https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "antigravity/1.104.0 darwin/arm64")
        .header("Content-Type", "application/json")
        .header("X-Client-Name", "antigravity")
        .header("X-Client-Version", "1.107.0")
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("Antigravity error: {e}")}),
    };
    let status = resp.status();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if status.as_u16() == 403 {
        return json!({"plan": plan, "message":"Antigravity account is not eligible (403 Forbidden). The account may not have access to Antigravity API."});
    }
    if status.as_u16() == 401 {
        return json!({"plan": plan, "message":"Antigravity token expired or invalid. Please re-authenticate your Antigravity account."});
    }
    if !status.is_success() {
        return json!({"plan": plan, "message": format!("Antigravity error: {}", status.as_u16())});
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let paid_tier_id = subscription_info
        .as_ref()
        .and_then(|si| si.get("paidTier"))
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str);
    let is_free_tier = paid_tier_id
        .map(|s| s.is_empty() || s == "free-tier")
        .unwrap_or(true);
    let mut out = parse_antigravity_usage_response(&data, &plan, !is_free_tier);
    if let Some(si) = subscription_info {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("subscriptionInfo".into(), si);
        }
    }
    // best-effort weekly overlay (oracle parseWeeklyQuotaSummary). Reconcile
    // session rows from per-model rows, then merge weekly rows (oracle order).
    let weekly_body = if project.is_empty() {
        json!({})
    } else {
        json!({"project": project})
    };
    if let Ok(wr) = client
        .post("https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "antigravity/1.104.0 darwin/arm64")
        .header("Content-Type", "application/json")
        .header("X-Client-Name", "antigravity")
        .header("X-Client-Version", "1.107.0")
        .json(&weekly_body)
        .send()
        .await
    {
        if wr.status().is_success() {
            if let Ok(wd) = read_json_capped::<Value>(wr, MAX_UPSTREAM_BODY_BYTES).await {
                if let Ok(mut weekly) =
                    openproxy_usage::services::parse_weekly_quota_summary(Some(wd))
                {
                    if let (Some(model_quotas), Some(weekly_obj)) = (
                        out.get("quotas").and_then(Value::as_object),
                        weekly.as_object_mut(),
                    ) {
                        let mut merged = model_quotas.clone();
                        // reconcile mutates weekly session rows based on model exhaustion
                        let mut weekly_copy = weekly_obj.clone();
                        // run reconciliation against model rows + weekly session rows
                        for (k, v) in weekly_obj.iter() {
                            merged.insert(k.clone(), v.clone());
                        }
                        antigravity_reconcile_weekly(&mut merged);
                        for k in [
                            "gemini_argon_session",
                            "gemini_session",
                            "claude_gpt_session",
                        ] {
                            if weekly_copy.contains_key(k) {
                                if let Some(v) = merged.get(k) {
                                    weekly_copy.insert(k.to_string(), v.clone());
                                }
                            }
                        }
                        weekly = Value::Object(weekly_copy);
                    }
                    if let (Some(dst), Some(src)) = (
                        out.get_mut("quotas").and_then(Value::as_object_mut),
                        weekly.as_object(),
                    ) {
                        for (k, v) in src {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
    }
    out
}
fn parse_gemini_cli_usage_response(data: &Value, plan: &str) -> Value {
    let mut quotas = serde_json::Map::new();
    if let Some(buckets) = data.get("buckets").and_then(Value::as_array) {
        for bucket in buckets {
            let model_id = bucket.get("modelId").and_then(Value::as_str).unwrap_or("");
            let remaining_fraction = bucket.get("remainingFraction").and_then(Value::as_f64);
            if model_id.is_empty() || remaining_fraction.is_none() {
                continue;
            }
            let remaining_fraction = remaining_fraction.unwrap();
            let total = 1000.0_f64;
            let remaining = (total * remaining_fraction).round();
            let used = (total - remaining).max(0.0);
            quotas.insert(model_id.to_string(), json!({"used": jnum(used), "total": jnum(total), "resetAt": bucket.get("resetTime").map(parse_reset_time).unwrap_or(Value::Null), "remainingPercentage": jnum(remaining_fraction*100.0), "unlimited": false}));
        }
    }
    json!({"plan": plan, "quotas": Value::Object(quotas)})
}

async fn fetch_gemini_cli_usage(access_token: &str, project_id: &str) -> Value {
    let mut plan = "Free".to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut project = project_id.trim().to_string();
    if project.is_empty() {
        // best-effort loadCodeAssist to discover project
        let load = client.post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
            .header("Authorization", format!("Bearer {access_token}"))
            .header("Content-Type", "application/json")
            .body(r#"{"metadata":{"ideType":"ANTIGRAVITY","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"}}"#)
            .send().await;
        if let Ok(resp) = load {
            if resp.status().is_success() {
                let data: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .unwrap_or(Value::Null);
                project = data
                    .get("cloudaicompanionProject")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(name) = data
                    .get("currentTier")
                    .and_then(|t| t.get("name"))
                    .and_then(Value::as_str)
                {
                    if !name.is_empty() {
                        plan = name.to_string();
                    }
                }
            }
        }
    }
    if project.is_empty() {
        return json!({"plan": plan, "message":"Gemini CLI project ID not available. Reconnect Gemini CLI, or configure a Google Cloud project with Gemini Code Assist access before checking quota."});
    }
    let resp = match client
        .post("https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/json")
        .json(&json!({"project": project}))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json!({"plan": plan, "message": format!("Gemini CLI error: {e}")}),
    };
    let status = resp.status();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        return json!({"plan": plan, "message": format!("Gemini CLI quota error ({}).", status.as_u16())});
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    parse_gemini_cli_usage_response(&data, &plan)
}
fn parse_zed_usage_limit(limit: &Value) -> (bool, f64) {
    if limit.as_str() == Some("unlimited") {
        return (true, 0.0);
    }
    if let Some(n) = limit.as_f64() {
        return (false, n.max(0.0));
    }
    if let Some(obj) = limit.as_object() {
        if let Some(n) = obj.get("limited").and_then(Value::as_f64) {
            return (false, n.max(0.0));
        }
    }
    (false, 0.0)
}
fn zed_quota_row(used_raw: f64, limit: &Value, reset_at: Value) -> Value {
    let used = if used_raw.is_finite() && used_raw > 0.0 {
        used_raw
    } else {
        0.0
    };
    let (unlimited, total) = parse_zed_usage_limit(limit);
    if unlimited {
        return json!({"used":jnum(used),"total":0,"remainingPercentage":100,"resetAt":reset_at,"unlimited":true});
    }
    if total <= 0.0 {
        return json!({"used":jnum(used),"total":0,"remainingPercentage":0,"resetAt":reset_at,"unlimited":false});
    }
    let clamped = used.min(total);
    let remaining = (total - clamped).max(0.0);
    json!({"used":jnum(clamped),"total":jnum(total),"remainingPercentage": jnum((remaining/total)*100.0),"resetAt":reset_at,"unlimited":false})
}
fn format_zed_plan_label(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return "Zed".to_string();
    }
    let lower = s.to_lowercase();
    match lower.as_str() {
        "zed-pro" | "zed_pro" | "pro" => return "Pro".to_string(),
        "zed-student" | "zed_student" | "student" => return "Student".to_string(),
        "zed-free" | "zed_free" | "free" => return "Free".to_string(),
        _ => {}
    }
    s.chars()
        .map(|c| if c == '-' || c == '_' { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(f) => format!("{}{}", f.to_uppercase(), chars.as_str().to_lowercase()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
fn parse_zed_authenticated_user_usage(user: &Value) -> Value {
    let plan = user.get("plan").cloned().unwrap_or(json!({}));
    let raw_plan = plan
        .get("plan_v3")
        .or_else(|| plan.get("plan_v2"))
        .or_else(|| plan.get("plan"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let plan_label = format_zed_plan_label(raw_plan);
    let reset_at = user
        .get("subscription_period")
        .and_then(|p| p.get("ended_at"))
        .map(parse_reset_time)
        .unwrap_or(Value::Null);
    let usage = plan.get("usage").cloned().unwrap_or(json!({}));
    let edit = usage.get("edit_predictions");
    if edit.is_none() {
        return json!({"plan":plan_label,"message":"Zed connected. No usage quota reported for this account."});
    }
    let mut quotas = serde_json::Map::new();
    let edit = edit.unwrap();
    quotas.insert(
        "Edit Predictions".into(),
        zed_quota_row(
            to_finite_number(edit.get("used"), 0.0),
            edit.get("limit").unwrap_or(&Value::Null),
            reset_at.clone(),
        ),
    );
    let model_requests = usage.get("model_requests");
    if let Some(mr) = model_requests {
        let limit = mr
            .get("limit_raw")
            .cloned()
            .or_else(|| mr.get("limit").cloned())
            .unwrap_or(Value::Null);
        // token-billing marker: limited 0 on Pro/Student
        let token_billing = matches!(limit.get("limited").and_then(Value::as_f64), Some(n) if n == 0.0)
            && matches!(
                raw_plan.to_lowercase().as_str(),
                "zed-pro" | "zed_pro" | "pro" | "zed-student" | "zed_student" | "student"
            );
        if !token_billing {
            quotas.insert(
                "Model Requests".into(),
                zed_quota_row(
                    to_finite_number(mr.get("used"), 0.0),
                    &limit,
                    reset_at.clone(),
                ),
            );
        }
    }
    json!({"plan":plan_label,"quotas":Value::Object(quotas)})
}

async fn fetch_zed_usage(access_token: &str, user_id: &str) -> Value {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = match client
        .get("https://cloud.zed.dev/client/users/me")
        .header("Authorization", format!("{user_id} {access_token}"))
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("Zed error: {e}")}),
    };
    let status = resp.status();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return json!({"message":"Zed authentication failed. Sign in again from the dashboard or Zed editor."});
    }
    if !status.is_success() {
        return json!({"message": format!("Zed error: Failed to fetch quota ({})", status.as_u16())});
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    parse_zed_authenticated_user_usage(&data)
}
const CLAUDE_USAGE_CACHE_TTL_MS: i64 = 300_000;
const CLAUDE_OAUTH_429_COOLDOWN_MS: i64 = 180_000;
// Oracle: claude.js module-level usageCache/oauthCooldown (per-token).
// ponytail: no inflight dedup promise — TTL + stale-on-failure + cooldown only.
fn claude_usage_cache() -> &'static Mutex<HashMap<String, (Value, i64)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Value, i64)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}
fn claude_oauth_cooldown() -> &'static Mutex<HashMap<String, i64>> {
    static COOLDOWN: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    COOLDOWN.get_or_init(|| Mutex::new(HashMap::new()))
}
fn claude_usage_now_ms() -> i64 {
    now_unix_secs() * 1000
}

fn parse_claude_usage_response(data: &Value) -> Value {
    let mut quotas = serde_json::Map::new();
    let add = |quotas: &mut serde_json::Map<String, Value>, name: &str, window: &Value| {
        let util = window.get("utilization").and_then(Value::as_f64);
        if let Some(used) = util {
            let used = used.clamp(0.0, 100.0);
            let remaining = (100.0 - used).max(0.0);
            quotas.insert(name.to_string(), json!({"used": jnum(used), "total": 100, "remaining": jnum(remaining), "remainingPercentage": jnum(remaining), "resetAt": window.get("resets_at").map(parse_reset_time).unwrap_or(Value::Null), "unlimited": false}));
        }
    };
    if let Some(w) = data.get("five_hour") {
        add(&mut quotas, "session (5h)", w);
    }
    if let Some(w) = data.get("seven_day") {
        add(&mut quotas, "weekly (7d)", w);
    }
    if let Some(obj) = data.as_object() {
        for (k, v) in obj {
            if k.starts_with("seven_day_") && k != "seven_day" {
                let model = k.trim_start_matches("seven_day_");
                add(&mut quotas, &format!("weekly {model} (7d)"), v);
            }
        }
    }
    if let Some(limits) = data.get("limits").and_then(Value::as_array) {
        for limit in limits {
            if limit.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
                continue;
            }
            let model = limit
                .get("scope")
                .and_then(|s| s.get("model"))
                .and_then(|m| m.get("display_name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let pct = limit.get("percent").and_then(Value::as_f64);
            if model.is_empty() || pct.is_none() {
                continue;
            }
            let used = pct.unwrap().clamp(0.0, 100.0);
            let remaining = (100.0 - used).max(0.0);
            quotas.insert(format!("weekly {model} (7d)"), json!({"used": jnum(used), "total": 100, "remaining": jnum(remaining), "remainingPercentage": jnum(remaining), "resetAt": limit.get("resets_at").map(parse_reset_time).unwrap_or(Value::Null), "unlimited": false}));
        }
    }
    let reset_credits = openproxy_usage::services::parse_claude_reset_grants(
        data.get("cedar_ember").cloned().unwrap_or(Value::Null),
    )
    .unwrap_or(Value::Null);
    json!({"plan":"Claude Code","extraUsage": data.get("extra_usage").cloned().unwrap_or(Value::Null), "resetCredits": reset_credits, "quotas": Value::Object(quotas)})
}

async fn fetch_claude_usage_oauth(access_token: &str) -> Result<Value, (u16, String)> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .get("https://api.anthropic.com/api/oauth/usage?cedar_ember=1")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("anthropic-version", "2023-06-01")
        .header("User-Agent", "claude-cli/2.1.80 (external, cli)")
        .send()
        .await
        .map_err(|e| (0u16, e.to_string()))?;
    let status = resp.status().as_u16();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err((
            status,
            format!(
                "Claude connected. Usage API temporarily unavailable ({}).",
                status
            ),
        ));
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(parse_claude_usage_response(&data))
}

async fn fetch_claude_usage_legacy(access_token: &str) -> Value {
    // Oracle: claude.js getClaudeUsageLegacy (settings -> org usage; admin required).
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let settings = client
        .get("https://api.anthropic.com/v1/settings")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-version", "2023-06-01")
        .send()
        .await;
    let settings = match settings {
        Ok(r) => r,
        Err(e) => {
            return json!({"message": format!("Claude connected. Unable to fetch usage: {e}")});
        }
    };
    if !settings.status().is_success() {
        return json!({"message":"Claude connected. Usage API requires admin permissions."});
    }
    let settings: Value = read_json_capped::<Value>(settings, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    let org_id = settings
        .get("organization_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if org_id.is_empty() {
        return json!({"plan": settings.get("plan").cloned().unwrap_or(json!("Unknown")), "organization": settings.get("organization_name").cloned().unwrap_or(Value::Null), "message":"Claude connected. Usage details require admin access."});
    }
    let usage = client
        .get(format!(
            "https://api.anthropic.com/v1/organizations/{org_id}/usage"
        ))
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-version", "2023-06-01")
        .send()
        .await;
    match usage {
        Ok(r) if r.status().is_success() => {
            let usage: Value = read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or(Value::Null);
            json!({"plan": settings.get("plan").cloned().unwrap_or(json!("Unknown")), "organization": settings.get("organization_name").cloned().unwrap_or(Value::Null), "quotas": usage})
        }
        _ => {
            json!({"plan": settings.get("plan").cloned().unwrap_or(json!("Unknown")), "organization": settings.get("organization_name").cloned().unwrap_or(Value::Null), "message":"Claude connected. Usage details require admin access."})
        }
    }
}

async fn fetch_claude_usage(access_token: &str, force: bool) -> Value {
    // Oracle: claude.js getClaudeUsage + fetchClaudeUsageRaw (TTL 300s, 429 cooldown 180s, stale-on-failure).
    let now = claude_usage_now_ms();
    let stale = if !force {
        claude_usage_cache()
            .lock()
            .ok()
            .and_then(|m| m.get(access_token).cloned())
    } else {
        None
    };
    if let Some((cached, expires_at)) = stale.as_ref() {
        if *expires_at > now {
            return cached.clone();
        }
    }
    let cooling = if let Ok(m) = claude_oauth_cooldown().lock() {
        m.get(access_token).copied().unwrap_or(0) > now
    } else {
        false
    };
    let result = if cooling {
        fetch_claude_usage_legacy(access_token).await
    } else {
        match fetch_claude_usage_oauth(access_token).await {
            Ok(v) if v.get("quotas").is_some() => {
                if let Ok(mut m) = claude_usage_cache().lock() {
                    m.insert(
                        access_token.to_string(),
                        (v.clone(), now + CLAUDE_USAGE_CACHE_TTL_MS),
                    );
                }
                return v;
            }
            Ok(v) => {
                // Soft failure payload (no quotas): prefer stale, else payload.
                v
            }
            Err((status, _msg)) => {
                if status == 429 {
                    if let Ok(mut m) = claude_oauth_cooldown().lock() {
                        m.insert(access_token.to_string(), now + CLAUDE_OAUTH_429_COOLDOWN_MS);
                    }
                }
                // Oracle: on any non-ok oauth response, warn and fallback to legacy.
                fetch_claude_usage_legacy(access_token).await
            }
        }
    };
    if result.get("quotas").is_some() {
        if let Ok(mut m) = claude_usage_cache().lock() {
            m.insert(
                access_token.to_string(),
                (result.clone(), now + CLAUDE_USAGE_CACHE_TTL_MS),
            );
        }
        result
    } else {
        stale.as_ref().map(|(v, _)| v.clone()).unwrap_or(result)
    }
}

fn parse_codex_usage_response(data: &Value) -> Value {
    let rate_limit = data
        .get("rate_limit")
        .or_else(|| data.get("rate_limits"))
        .or_else(|| {
            data.get("rate_limits_by_limit_id")
                .and_then(|v| v.get("codex"))
        })
        .cloned()
        .unwrap_or(json!({}));
    let mut quotas = serde_json::Map::new();
    let add_pair = |quotas: &mut serde_json::Map<String, Value>, prefix: &str, snapshot: &Value| {
        let rl = snapshot
            .get("rate_limit")
            .cloned()
            .unwrap_or_else(|| snapshot.clone());
        if let Some(primary) = rl
            .get("primary_window")
            .or_else(|| rl.get("primary"))
            .or_else(|| snapshot.get("primary_window"))
            .or_else(|| snapshot.get("primary"))
        {
            let used = to_finite_number(
                primary
                    .get("used_percent")
                    .or_else(|| primary.get("percent_used")),
                0.0,
            )
            .clamp(0.0, 100.0);
            let key = if prefix.is_empty() {
                "session".to_string()
            } else {
                format!("{prefix}_session")
            };
            quotas.insert(key, json!({"used": jnum(used), "total": 100, "remaining": jnum((100.0-used).max(0.0)), "resetAt": primary.get("reset_at").or_else(|| primary.get("resets_at")).or_else(|| primary.get("resetAt")).map(parse_reset_time).unwrap_or(Value::Null), "unlimited": false}));
        }
        if let Some(secondary) = rl
            .get("secondary_window")
            .or_else(|| rl.get("secondary"))
            .or_else(|| snapshot.get("secondary_window"))
            .or_else(|| snapshot.get("secondary"))
        {
            let used = to_finite_number(
                secondary
                    .get("used_percent")
                    .or_else(|| secondary.get("percent_used")),
                0.0,
            )
            .clamp(0.0, 100.0);
            let key = if prefix.is_empty() {
                "weekly".to_string()
            } else {
                format!("{prefix}_weekly")
            };
            quotas.insert(key, json!({"used": jnum(used), "total": 100, "remaining": jnum((100.0-used).max(0.0)), "resetAt": secondary.get("reset_at").or_else(|| secondary.get("resets_at")).or_else(|| secondary.get("resetAt")).map(parse_reset_time).unwrap_or(Value::Null), "unlimited": false}));
        }
    };
    add_pair(&mut quotas, "", &rate_limit);
    let review = data
        .get("code_review_rate_limit")
        .or_else(|| data.get("review_rate_limit"))
        .cloned()
        .or_else(|| {
            let by = data.get("rate_limits_by_limit_id")?.as_object()?;
            by.get("code_review")
                .or_else(|| by.get("codex_review"))
                .or_else(|| by.get("review"))
                .cloned()
        })
        .or_else(|| {
            data.get("additional_rate_limits")?
                .as_array()?
                .iter()
                .find(|e| {
                    let id = e
                        .get("limit_name")
                        .or_else(|| e.get("metered_feature"))
                        .or_else(|| e.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase();
                    id == "code_review"
                        || id == "codex_review"
                        || id == "review"
                        || id.contains("review")
                })
                .cloned()
        });
    if let Some(r) = &review {
        add_pair(&mut quotas, "review", r);
    }
    let spark = data
        .get("spark_rate_limit")
        .or_else(|| data.get("gpt_5_3_codex_spark_rate_limit"))
        .cloned()
        .or_else(|| {
            let by = data.get("rate_limits_by_limit_id")?.as_object()?;
            by.get("gpt-5.3-codex-spark")
                .or_else(|| by.get("gpt_5_3_codex_spark"))
                .or_else(|| by.get("spark"))
                .cloned()
        })
        .or_else(|| {
            data.get("additional_rate_limits")?
                .as_array()?
                .iter()
                .find(|e| {
                    let id = e
                        .get("limit_name")
                        .or_else(|| e.get("metered_feature"))
                        .or_else(|| e.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase();
                    id.contains("spark") || id.contains("5.3-codex-spark")
                })
                .cloned()
        });
    if let Some(r) = &spark {
        add_pair(&mut quotas, "spark", r);
    }
    let available = to_finite_number(
        data.get("rate_limit_reset_credits")
            .and_then(|r| r.get("available_count")),
        0.0,
    )
    .max(0.0);
    fn rl_body(v: &Value) -> &Value {
        v.get("rate_limit").unwrap_or(v)
    }
    let limit_reached = rl_body(&rate_limit)
        .get("limit_reached")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let review_limit_reached = review
        .as_ref()
        .and_then(|r| rl_body(r).get("limit_reached").and_then(Value::as_bool))
        .unwrap_or(false);
    let spark_limit_reached = spark
        .as_ref()
        .and_then(|r| rl_body(r).get("limit_reached").and_then(Value::as_bool))
        .unwrap_or(false);
    json!({
        "plan": data.get("plan_type").or_else(|| data.get("summary").and_then(|s| s.get("plan"))).cloned().unwrap_or(json!("unknown")),
        "limitReached": limit_reached,
        "reviewLimitReached": review_limit_reached,
        "sparkLimitReached": spark_limit_reached,
        "resetCredits": {"availableCount": jnum(available)},
        "quotas": Value::Object(quotas)
    })
}

async fn fetch_codex_usage(access_token: &str, account_id: Option<&str>) -> Value {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut req = client
        .get("https://chatgpt.com/backend-api/wham/usage")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Accept", "application/json");
    if let Some(id) = account_id {
        req = req.header("ChatGPT-Account-ID", id);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("Failed to fetch Codex usage: {e}")}),
    };
    let status = resp.status();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        return json!({"message": format!("Codex connected. Usage API temporarily unavailable ({}).", status.as_u16())});
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    parse_codex_usage_response(&data)
}
fn parse_github_usage_response(data: &Value) -> Value {
    if let Some(snapshots) = data.get("quota_snapshots").and_then(Value::as_object) {
        let reset_at = data
            .get("quota_reset_date")
            .map(parse_reset_time)
            .unwrap_or(Value::Null);
        let mut quotas = serde_json::Map::new();
        for key in ["chat", "completions", "premium_interactions"] {
            if let Some(q) = snapshots.get(key) {
                let entitlement = to_finite_number(q.get("entitlement"), 0.0);
                let remaining = to_finite_number(q.get("remaining"), 0.0);
                let unlimited = q.get("unlimited").and_then(Value::as_bool).unwrap_or(false);
                let used = (entitlement - remaining).max(0.0);
                quotas.insert(key.to_string(), json!({"used": jnum(used), "total": jnum(entitlement), "remaining": jnum(remaining), "unlimited": unlimited, "resetAt": reset_at.clone()}));
            }
        }
        return json!({"plan": data.get("copilot_plan").cloned().unwrap_or(Value::Null), "resetDate": data.get("quota_reset_date").cloned().unwrap_or(Value::Null), "quotas": Value::Object(quotas)});
    }
    if data.get("monthly_quotas").is_some() || data.get("limited_user_quotas").is_some() {
        let monthly = data.get("monthly_quotas").cloned().unwrap_or(json!({}));
        let usedq = data
            .get("limited_user_quotas")
            .cloned()
            .unwrap_or(json!({}));
        let reset_at = data
            .get("limited_user_reset_date")
            .map(parse_reset_time)
            .unwrap_or(Value::Null);
        let mut quotas = serde_json::Map::new();
        for key in ["chat", "completions"] {
            quotas.insert(key.to_string(), json!({"used": jnum(to_finite_number(usedq.get(key), 0.0)), "total": jnum(to_finite_number(monthly.get(key), 0.0)), "unlimited": false, "resetAt": reset_at.clone()}));
        }
        return json!({"plan": data.get("copilot_plan").or_else(|| data.get("access_type_sku")).cloned().unwrap_or(Value::Null), "resetDate": data.get("limited_user_reset_date").cloned().unwrap_or(Value::Null), "quotas": Value::Object(quotas)});
    }
    json!({"message":"GitHub Copilot connected. Unable to parse quota data."})
}

async fn fetch_github_usage(access_token: &str) -> Value {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = match client
        .get("https://api.github.com/copilot_internal/user")
        .header("Authorization", format!("token {access_token}"))
        .header("Accept", "application/json")
        .header("X-GitHub-Api-Version", "2025-04-01")
        .header("User-Agent", "GitHubCopilotChat/0.38.0")
        .header("Editor-Version", "vscode/1.100.0")
        .header("Editor-Plugin-Version", "copilot-chat/0.26.7")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("GitHub API error: {e}")}),
    };
    let status = resp.status();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        return json!({"message": format!("GitHub API error: {text}")});
    }
    let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    parse_github_usage_response(&data)
}

async fn fetch_ollama_usage_full(api_key: &str) -> Value {
    let token = api_key.trim();
    if token.is_empty() {
        return json!({"message":"Ollama Cloud API key not available."});
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let usage_resp = match client
        .get("https://ollama.com/api/usage")
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return json!({"message": format!("Ollama Cloud error: {e}")}),
    };
    let status = usage_resp.status().as_u16();
    if status == 401 || status == 403 {
        return json!({"message":"Ollama Cloud API key invalid or expired."});
    }
    if !(200..300).contains(&status) {
        return json!({"message": format!("Ollama Cloud usage API error ({status}).")});
    }
    let data: Value = read_json_capped::<Value>(usage_resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    // plan label from /api/me best-effort
    let mut plan = "Ollama Cloud".to_string();
    let mut created_at: Option<String> = None;
    if let Ok(me_resp) = client
        .post("https://ollama.com/api/me")
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("Content-Length", "0")
        .send()
        .await
    {
        if me_resp.status().is_success() {
            if let Ok(me) = read_json_capped::<Value>(me_resp, MAX_UPSTREAM_BODY_BYTES).await {
                if let Some(p) = me.get("Plan").and_then(Value::as_str) {
                    let mut chars = p.chars();
                    plan = match chars.next() {
                        Some(f) => format!("{}{}", f.to_uppercase(), chars.as_str().to_lowercase()),
                        None => "Ollama Cloud".into(),
                    };
                }
                created_at = me
                    .get("CreatedAt")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
    }
    let mut quotas = serde_json::Map::new();
    let limits = data.get("limits").and_then(Value::as_object);
    let add_ratio = |quotas: &mut serde_json::Map<String, Value>,
                     key: &str,
                     label: &str,
                     reset_at: Value| {
        let raw = limits
            .and_then(|l| l.get(key))
            .and_then(|v| v.get("usage"))
            .and_then(Value::as_f64);
        if let Some(ratio) = raw {
            let used_pct = (ratio.clamp(0.0, 1.0) * 100.0).round() as i64;
            quotas.insert(label.to_string(), json!({"used":used_pct,"total":100,"remainingPercentage":100-used_pct,"resetAt":reset_at,"unlimited":false}));
        }
    };
    let monthly_reset_at = if plan.eq_ignore_ascii_case("free") {
        created_at
            .as_deref()
            .and_then(|c| next_monthly_reset_from_signup(c, &now_iso_utc()))
            .map(Value::String)
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    add_ratio(&mut quotas, "session", "Session (5h)", Value::Null);
    add_ratio(&mut quotas, "weekly", "Weekly (7d)", Value::Null);
    add_ratio(&mut quotas, "monthly", "Monthly", monthly_reset_at);
    if quotas.is_empty() {
        // fallback to /api/balance
        if let Ok(bal_resp) = client
            .get("https://ollama.com/api/balance")
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .send()
            .await
        {
            if bal_resp.status().is_success() {
                if let Ok(bal) = read_json_capped::<Value>(bal_resp, MAX_UPSTREAM_BODY_BYTES).await
                {
                    let inc = bal.get("included").cloned().unwrap_or(json!({}));
                    if let Some(s) = inc.get("session") {
                        let rem =
                            to_finite_number(s.get("remaining_percent"), 100.0).clamp(0.0, 100.0);
                        quotas.insert("Session (5h)".into(), json!({"used": jnum(((100.0-rem)*100.0).round()/100.0),"total":100,"remainingPercentage":jnum(rem),"resetAt": s.get("resets_at").cloned().unwrap_or(Value::Null),"unlimited":false}));
                    }
                    if let Some(w) = inc.get("weekly") {
                        let rem =
                            to_finite_number(w.get("remaining_percent"), 100.0).clamp(0.0, 100.0);
                        quotas.insert("Weekly (7d)".into(), json!({"used": jnum(((100.0-rem)*100.0).round()/100.0),"total":100,"remainingPercentage":jnum(rem),"resetAt": w.get("resets_at").cloned().unwrap_or(Value::Null),"unlimited":false}));
                    }
                    if inc.get("allowance_usd").is_some() || inc.get("balance_usd").is_some() {
                        let allowance = to_finite_number(inc.get("allowance_usd"), 0.0);
                        let balance = to_finite_number(inc.get("balance_usd"), 0.0);
                        let used = (allowance - balance).max(0.0);
                        let rem_pct = if allowance > 0.0 {
                            (balance / allowance) * 100.0
                        } else {
                            0.0
                        };
                        quotas.insert("Allowance ($)".into(), json!({"used":jnum((used*100.0).round()/100.0),"total":jnum(allowance),"remainingPercentage":jnum((rem_pct*100.0).round()/100.0),"resetAt": inc.get("period").and_then(|p| p.get("until")).cloned().unwrap_or(Value::Null),"unlimited":false,"unit":"USD"}));
                    }
                    let purchased = to_finite_number(
                        bal.get("purchased").and_then(|p| p.get("balance_usd")),
                        0.0,
                    );
                    if purchased > 0.0 {
                        quotas.insert("Purchased Credits".into(), json!({"used":0,"total":jnum(purchased),"remainingPercentage":100,"isCreditBalance":true,"currency":"$"}));
                    }
                }
            }
        }
    }
    if quotas.is_empty() {
        return json!({"plan":plan,"message":"Ollama Cloud connected. No usage limits reported.","quotas":{}});
    }
    json!({"plan":plan,"quotas":Value::Object(quotas)})
}
fn parse_ollama_usage_response(data: &Value) -> Value {
    let mut quotas = serde_json::Map::new();
    let limits = data.get("limits").and_then(Value::as_object);
    let mut add_window = |key: &str, label: &str, reset: Value| {
        let usage = limits
            .and_then(|l| l.get(key))
            .and_then(|w| w.get("usage"))
            .and_then(Value::as_f64);
        if let Some(ratio) = usage {
            let used_pct = (ratio.clamp(0.0, 1.0) * 100.0).round() as i64;
            quotas.insert(label.to_string(), json!({"used": used_pct, "total": 100, "remainingPercentage": 100-used_pct, "resetAt": reset, "unlimited": false}));
        }
    };
    add_window("session", "Session (5h)", Value::Null);
    add_window("weekly", "Weekly (7d)", Value::Null);
    add_window("monthly", "Monthly", Value::Null);
    // simple ollama /api/usage shape fallback
    if quotas.is_empty() {
        return json!({"plan":"Ollama Cloud","message":"Ollama Cloud connected. No usage limits reported.","quotas":{}});
    }
    json!({"plan":"Ollama Cloud","quotas":Value::Object(quotas)})
}
fn parse_vercel_ai_gateway_usage_response(data: &Value) -> Value {
    let balance = to_finite_number(data.get("balance"), 0.0);
    let total_used = to_finite_number(data.get("total_used"), 0.0);
    let monthly = 5.0_f64;
    let remaining_percentage = (balance / monthly) * 100.0;
    if balance <= 0.0 && total_used <= 0.0 {
        return json!({"plan":"Pay-as-you-go","message":"Vercel AI Gateway connected. No credit allocation found (BYOK or unfunded account).","quotas":{}});
    }
    json!({"plan":"Pay-as-you-go","quotas":{
        "Used (USD)": {"used": jnum(total_used), "total": 0, "remaining": 0, "remainingPercentage": 100, "unlimited": true},
        "Remaining (USD)": {"used": jnum(balance), "total": jnum(monthly), "remaining": jnum(balance), "remainingPercentage": jnum(remaining_percentage), "unlimited": false}
    }})
}

fn parse_qoder_usage_response(body: &Value) -> Value {
    if !body.is_object() {
        return json!({"message":"Qoder connected. Usage response was not JSON."});
    }
    let user = body.get("userQuota").cloned().unwrap_or(json!({}));
    let org = body.get("orgResourcePackage").cloned().unwrap_or(json!({}));
    let add = body.get("addOnQuota").cloned().unwrap_or(json!({}));
    let add_total = to_finite_number(add.get("total"), 0.0);
    let expires_ms = body.get("expiresAt").and_then(Value::as_i64).or_else(|| {
        body.get("expiresAt")
            .and_then(Value::as_f64)
            .map(|n| n as i64)
    });
    let no_reset_sentinel_ms: i64 = 253_402_214_400_000;
    let never_expires = expires_ms == Some(no_reset_sentinel_ms);
    let reset_at = match expires_ms {
        Some(ms) if ms > 0 && !never_expires => json!(chrono_like_iso_from_ms(ms)),
        _ => Value::Null,
    };
    let mk = |obj: &Value| -> Value {
        json!({
            "total": jnum(to_finite_number(obj.get("total"), 0.0)),
            "used": jnum(to_finite_number(obj.get("used"), 0.0)),
            "remaining": jnum(to_finite_number(obj.get("remaining"), 0.0)),
            "unit": obj.get("unit").and_then(Value::as_str).unwrap_or("credits"),
            "resetAt": reset_at.clone(),
            "neverExpires": never_expires,
        })
    };
    let mut quotas = serde_json::Map::new();
    quotas.insert("user".into(), mk(&user));
    quotas.insert("organization".into(), mk(&org));
    if add_total > 0.0 {
        let mut addq = serde_json::Map::new();
        addq.insert("total".into(), jnum(add_total));
        addq.insert("used".into(), jnum(to_finite_number(add.get("used"), 0.0)));
        addq.insert(
            "remaining".into(),
            jnum(to_finite_number(add.get("remaining"), 0.0)),
        );
        addq.insert(
            "unit".into(),
            Value::String(
                add.get("unit")
                    .and_then(Value::as_str)
                    .unwrap_or("credits")
                    .to_string(),
            ),
        );
        addq.insert("resetAt".into(), Value::Null);
        addq.insert("neverExpires".into(), Value::Bool(false));
        if let Some(u) = add.get("detailUrl").and_then(Value::as_str) {
            addq.insert("detailUrl".into(), Value::String(u.to_string()));
        }
        quotas.insert("addOn".into(), Value::Object(addq));
    }
    json!({
        "quotas": Value::Object(quotas),
        "totalUsagePercentage": jnum(to_finite_number(body.get("totalUsagePercentage"), 0.0)),
        "isQuotaExceeded": body.get("isQuotaExceeded").and_then(Value::as_bool).unwrap_or(false),
        "expiresAt": expires_ms.map(|ms| json!(ms)).unwrap_or(Value::Null),
    })
}

fn chrono_like_iso_from_ms(ms: i64) -> String {
    // minimal UTC ISO-8601 without chrono dep
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn add_utc_months_iso(created_iso: &str, months_add: i64) -> Option<String> {
    // Parse minimal ISO YYYY-MM-DDTHH:MM:SSZ
    let b = created_iso.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let y: i64 = created_iso.get(0..4)?.parse().ok()?;
    let m: i64 = created_iso.get(5..7)?.parse().ok()?;
    let d: i64 = created_iso.get(8..10)?.parse().ok()?;
    let hh: i64 = created_iso.get(11..13)?.parse().ok()?;
    let mm: i64 = created_iso.get(14..16)?.parse().ok()?;
    let ss: i64 = created_iso.get(17..19)?.parse().ok()?;
    let total = (m - 1) + months_add;
    let ny = y + total.div_euclid(12);
    let nm = (total.rem_euclid(12) + 1) as u32;
    let nd = (d as u32).min(days_in_month(ny, nm));
    Some(format!("{ny:04}-{nm:02}-{nd:02}T{hh:02}:{mm:02}:{ss:02}Z"))
}

fn next_monthly_reset_from_signup(created_at: &str, now_iso: &str) -> Option<String> {
    let now_ms = parse_iso_ms(now_iso)?;
    let created_ms = parse_iso_ms(created_at)?;
    if created_ms > now_ms {
        return add_utc_months_iso(created_at, 0);
    }
    // Estimate elapsed months from calendar fields.
    let cy: i64 = created_at.get(0..4)?.parse().ok()?;
    let cm: i64 = created_at.get(5..7)?.parse().ok()?;
    let ny: i64 = now_iso.get(0..4)?.parse().ok()?;
    let nm: i64 = now_iso.get(5..7)?.parse().ok()?;
    let elapsed = (ny - cy) * 12 + (nm - cm);
    for i in [elapsed.max(0), elapsed.max(0) + 1, elapsed.max(0) + 2] {
        if let Some(cand) = add_utc_months_iso(created_at, i) {
            if let Some(cms) = parse_iso_ms(&cand) {
                if cms > now_ms {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn now_iso_utc() -> String {
    chrono_like_iso_from_ms(now_unix_secs() * 1000)
}
fn parse_xiaomi_mimo_usage_response(data: &Value) -> Value {
    let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let inner = data.get("data").cloned().unwrap_or(Value::Null);
    if code != 0 || !inner.is_object() {
        return json!({"plan":"Xiaomi MiMo Desktop","message":"Usage endpoint returned unexpected response."});
    }
    let percent = inner.get("percent").and_then(Value::as_f64);
    let Some(percent) = percent else {
        return json!({"plan":"Xiaomi MiMo Desktop","message":"Usage data missing percent field."});
    };
    let remaining = percent.round().clamp(0.0, 100.0) as i64;
    let used = 100 - remaining;
    let reset_at = inner
        .get("resetDate")
        .and_then(Value::as_str)
        .and_then(|s| {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(json!(format!("{s}T00:00:00Z")))
            }
        })
        .unwrap_or(Value::Null);
    json!({"plan":"Xiaomi MiMo Desktop","quotas":{"Weekly":{"used":used,"total":100,"remainingPercentage":remaining,"resetAt":reset_at,"unlimited":false}}})
}
fn parse_clinepass_usage_response(body: &Value) -> Value {
    let limits = body
        .get("data")
        .and_then(|d| d.get("limits"))
        .and_then(Value::as_array)
        .or_else(|| body.get("limits").and_then(Value::as_array));
    let labels: [(&str, &str); 3] = [
        ("five_hour", "Session (5h)"),
        ("weekly", "Weekly (7d)"),
        ("monthly", "Monthly"),
    ];
    let mut quotas = serde_json::Map::new();
    if let Some(arr) = limits {
        for (typ, label) in labels {
            if let Some(item) = arr
                .iter()
                .find(|it| it.get("type").and_then(Value::as_str) == Some(typ))
            {
                let used = to_finite_number(item.get("percentUsed"), 0.0).clamp(0.0, 100.0);
                quotas.insert(label.to_string(), json!({
                    "used": jnum(used),
                    "total": 100,
                    "remainingPercentage": jnum((100.0-used).max(0.0)),
                    "resetAt": item.get("resetsAt").map(parse_reset_time).unwrap_or(Value::Null),
                }));
            }
        }
    }
    if quotas.is_empty() {
        return json!({"plan":"ClinePass","message":"ClinePass connected. No usage limits reported for this plan.","quotas":{}});
    }
    json!({"plan":"ClinePass","quotas":Value::Object(quotas)})
}

// ---------------------------------------------------------------------------
// Xiaomi MiMo account-session usage (oracle `open-sse/shared/mimoAccount.js`
// + `open-sse/services/usage/xiaomi-mimo.js`): the weekly quota lives on
// the mimo-server account service, authorized by a serviceToken cookie
// acquired via the Desktop 2-phase SSO handshake from the persisted
// passToken (connection psd, else MiMo Desktop's Chromium cookie DB).
// The sk- key fallback in `fetch_simple_bearer_usage` runs only when no
// account session is available. Operator/test seams (env only):
// `OPENPROXY_MIMO_ACCOUNT_BASE`, `OPENPROXY_MIMO_SERVER_BASE`,
// `OPENPROXY_MIMO_DESKTOP_COOKIES` (cookie DB path override).
// ---------------------------------------------------------------------------

const MIMO_API_UA: &str = "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";
const MIMO_SSO_UA: &str = "MiClaw/1.0";

fn mimo_server_base(psd: &Value) -> String {
    if let Ok(base) = std::env::var("OPENPROXY_MIMO_SERVER_BASE") {
        if !base.trim().is_empty() {
            return base.trim_end_matches('/').to_string();
        }
    }
    let region = psd
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    match region.as_str() {
        "cn" => "https://mimo-server-cn.xiaomimimo.com",
        "ams" => "https://mimo-server-ams.xiaomimimo.com",
        "ru" => "https://mimo-server-ru.xiaomimimo.com",
        "in" => "https://mimo-server-in.xiaomimimo.com",
        _ => "https://mimo-server-sgp.xiaomimimo.com",
    }
    .to_string()
}

fn mimo_sid_for_region(region: &str) -> &'static str {
    match region.to_lowercase().as_str() {
        "cn" => "mimopc",
        "ams" => "mimoams",
        "ru" => "mimoru",
        "in" => "mimoin",
        _ => "mimosgp",
    }
}

/// SHA-1 (hand-rolled; server crate has sha2/md-5 but no sha1 dep).
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// EncodeURIComponent(base64(sha1(
/// `nonce=<nonce>` + (`&<ssecurity>` when non-blank)))).
fn mimo_client_sign(nonce: &str, ssecurity: &str) -> String {
    use base64::Engine;
    let input = if ssecurity.trim().is_empty() {
        format!("nonce={nonce}")
    } else {
        format!("nonce={nonce}&{ssecurity}")
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(sha1_digest(input.as_bytes()));
    let mut out = String::new();
    for &b in b64.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn mimo_desktop_cookie_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("OPENPROXY_MIMO_DESKTOP_COOKIES") {
        if !p.trim().is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        appdata
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies")
    } else {
        home.join(".config")
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies")
    }
}

/// Copy the (possibly locked)
/// Chromium cookie DB, read `.account.xiaomi.com` rows; jar only when
/// a passToken is present. Also used by oauth auto-import/exchange.
pub(crate) fn read_mimo_desktop_cookies() -> Option<HashMap<String, String>> {
    let src = mimo_desktop_cookie_path();
    if !src.exists() {
        return None;
    }
    let tmp = std::env::temp_dir().join(format!(
        "9r-mimo-cookies-{}-{}.db",
        std::process::id(),
        now_unix_secs()
    ));
    std::fs::copy(&src, &tmp).ok()?;
    let result = (|| {
        let conn = rusqlite::Connection::open_with_flags(
            &tmp,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let mut stmt = conn
            .prepare("SELECT name, value FROM cookies WHERE host_key = ?")
            .ok()?;
        let rows = stmt
            .query_map([".account.xiaomi.com"], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .ok()?;
        let mut jar = HashMap::new();
        for (name, value) in rows.flatten() {
            jar.insert(name, value);
        }
        if jar.get("passToken").is_some_and(|v| !v.is_empty()) {
            Some(jar)
        } else {
            None
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

fn cookie_header(jar: &HashMap<String, String>) -> String {
    let mut pairs: Vec<String> = jar
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    pairs.sort();
    pairs.join("; ")
}

fn absorb_set_cookie(jar: &mut HashMap<String, String>, headers: &reqwest::header::HeaderMap) {
    for value in headers.get_all(reqwest::header::SET_COOKIE) {
        if let Ok(s) = value.to_str() {
            let pair = s.split(';').next().unwrap_or(s);
            if let Some((name, val)) = pair.trim().split_once('=') {
                if !val.is_empty() {
                    jar.insert(name.to_string(), val.to_string());
                }
            }
        }
    }
}

/// Phase 1 serviceLogin with the
/// passToken jar, phase 2 clientSign redirect chain with NO Cookie
/// header, absorbing Set-Cookie into the serviceToken jar.
async fn mimo_acquire_service_cookie(
    pass_jar: &HashMap<String, String>,
    region: &str,
) -> Option<String> {
    let sid = mimo_sid_for_region(region);
    let account_base = std::env::var("OPENPROXY_MIMO_ACCOUNT_BASE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| "https://account.xiaomi.com".to_string());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let mut jar = pass_jar.clone();
    let mut p1_jar = HashMap::new();
    for k in ["userId", "passToken", "cUserId"] {
        if let Some(v) = jar.get(k) {
            p1_jar.insert(k.to_string(), v.clone());
        }
    }
    let p1_url = format!(
        "{account_base}/pass/serviceLogin?_locale=zh_CN&_snsNone=true&sid={sid}&_json=true"
    );
    let p1 = client
        .get(&p1_url)
        .header("Cookie", cookie_header(&p1_jar))
        .header("User-Agent", MIMO_SSO_UA)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    absorb_set_cookie(&mut jar, p1.headers());
    let raw = read_text_capped(p1, MAX_UPSTREAM_BODY_BYTES).await.ok()?;
    let clean = raw.strip_prefix("&&&START&&&").unwrap_or(&raw);
    // Nonce > 2^53 loses precision in JSON — extract the raw literal.
    let raw_nonce = clean
        .split("\"nonce\"")
        .nth(1)
        .and_then(|rest| rest.split(':').nth(1))
        .map(|rest| {
            rest.trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
        })
        .filter(|s| !s.is_empty());
    let j: Value = serde_json::from_str(clean).ok()?;
    if j.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let location = j.get("location").and_then(Value::as_str)?;
    let ssecurity = j.get("ssecurity").and_then(Value::as_str)?;
    let nonce = raw_nonce.or_else(|| {
        j.get("nonce")
            .map(|n| match n {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .filter(|s| !s.is_empty())
    })?;
    // Phase 2 must not send any Cookie header (Desktop spec).
    let sep = if location.contains('?') { "&" } else { "?" };
    let mut current = format!(
        "{location}{sep}clientSign={}",
        mimo_client_sign(&nonce, ssecurity)
    );
    for _ in 0..8 {
        let res = client
            .get(&current)
            .header("User-Agent", MIMO_SSO_UA)
            .send()
            .await
            .ok()?;
        absorb_set_cookie(&mut jar, res.headers());
        let status = res.status().as_u16();
        let loc = res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if (300..400).contains(&status) {
            if let Some(loc) = loc {
                current = reqwest::Url::parse(&current)
                    .and_then(|base| base.join(&loc))
                    .map(|u| u.to_string())
                    .unwrap_or(loc);
                continue;
            }
        }
        break;
    }
    if !jar.contains_key("serviceToken") {
        if let Some(v) = jar.get(&format!("{sid}_serviceToken")).cloned() {
            jar.insert("serviceToken".to_string(), v);
        }
    }
    if !jar.contains_key("serviceToken") {
        return None;
    }
    let out: HashMap<String, String> = jar
        .into_iter()
        .filter(|(k, v)| {
            !v.is_empty()
                && (k == "serviceToken"
                    || k == "userId"
                    || k.ends_with("_ph")
                    || k.ends_with("_slh"))
        })
        .collect();
    Some(cookie_header(&out))
}

/// Cached (30min, per passToken+cluster)
/// service cookie → GET `{mimo-server}/api/user/usage`.
async fn fetch_mimo_account_usage(psd: &Value) -> Option<Value> {
    let pass_jar: HashMap<String, String> = match psd.get("mimoPassToken").and_then(Value::as_str) {
        Some(token) if !token.trim().is_empty() => {
            let mut jar = HashMap::new();
            jar.insert("passToken".to_string(), token.trim().to_string());
            if let Some(v) = psd.get("mimoUserId").and_then(Value::as_str) {
                jar.insert("userId".to_string(), v.to_string());
            }
            if let Some(v) = psd.get("mimoCUserId").and_then(Value::as_str) {
                jar.insert("cUserId".to_string(), v.to_string());
            }
            jar
        }
        _ => read_mimo_desktop_cookies()?,
    };
    let api_base = mimo_server_base(psd);
    let region = psd
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("sgp")
        .to_string();
    static CACHE: OnceLock<Mutex<HashMap<String, (String, i64)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cache_key = {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(format!(
            "{api_base}|{}",
            pass_jar.get("passToken").cloned().unwrap_or_default()
        ));
        format!("{:x}", hasher.finalize())
    };
    let now_ms = now_unix_secs() * 1000;
    let cached = cache.lock().ok().and_then(|guard| {
        guard
            .get(&cache_key)
            .filter(|(_, at)| now_ms - at < 30 * 60 * 1000)
            .map(|(cookie, _)| cookie.clone())
    });
    let cookie = match cached {
        Some(c) => c,
        None => {
            let acquired = mimo_acquire_service_cookie(&pass_jar, &region).await?;
            if let Ok(mut guard) = cache.lock() {
                guard.insert(cache_key, (acquired.clone(), now_ms));
            }
            acquired
        }
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{api_base}/api/user/usage"))
        .header("User-Agent", MIMO_API_UA)
        .header("Cookie", cookie)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let data: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .ok()?;
    if data.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let inner = data.get("data")?;
    let percent = inner.get("percent").and_then(Value::as_f64)?;
    if !percent.is_finite() {
        return None;
    }
    let remaining = percent.round().clamp(0.0, 100.0) as i64;
    let used = 100 - remaining;
    let reset_at = match inner.get("resetAt").and_then(Value::as_f64) {
        Some(secs) if secs > 0.0 => json!(iso_from_unix_ms((secs * 1000.0) as i64)),
        _ => inner
            .get("resetDate")
            .and_then(Value::as_str)
            .and_then(|s| parse_iso_ms(&format!("{s}T00:00:00Z")))
            .map(|ms| json!(iso_from_unix_ms(ms)))
            .unwrap_or(Value::Null),
    };
    Some(json!({
        "plan": "Xiaomi MiMo Desktop",
        "quotas": {
            "Weekly": {"used": used, "total": 100, "remainingPercentage": remaining, "resetAt": reset_at, "unlimited": false}
        }
    }))
}

/// Account-session primary; sk- fallback
/// (`accessToken || psd.apiKey`, plus the stored apiKey field) only
/// when no account session is available.
async fn fetch_xiaomi_mimo_usage(conn: &Value) -> Value {
    let psd = conn
        .get("providerSpecificData")
        .cloned()
        .unwrap_or(json!({}));
    if let Some(usage) = fetch_mimo_account_usage(&psd).await {
        return usage;
    }
    let key = [
        conn_str(conn, "accessToken"),
        conn_str(&psd, "apiKey"),
        conn_str(conn, "apiKey"),
    ]
    .into_iter()
    .find(|k| !k.is_empty())
    .unwrap_or("");
    if key.is_empty() {
        return json!({"message": "Xiaomi MiMo Desktop not connected. Add credentials to view usage."});
    }
    fetch_simple_bearer_usage(
        "xiaomi-mimo",
        &UsageCredential::ApiKey(key.to_string()),
        &psd,
    )
    .await
}

/// GET /api/usage/{connectionId} — oracle shape: 404 missing; eligible
/// (oauth / usage-apikey providers / lease) connections fetch live usage via
/// getUsageForProvider; others get 200
/// {message: "Usage not available for this connection"} without any provider
/// call. All 31 oracle `USAGE_HANDLERS` providers are wired live
/// (simple-bearer set + iflow/github/claude/codex/zed/gemini-cli/
/// antigravity/grok-cli/kiro/cursor/minimax-code lease+OAuth +
/// xiaomi-mimo account session); providers with no oracle handler
/// (e.g. trae) return the oracle's own 200
/// `{message: "Usage API not implemented for <provider>"}`.
/// Claude/Codex OAuth: refresh-before-fetch + one auth-expired retry (oracle parity).
pub async fn connection_usage_get(
    State(state): State<AppState>,
    Path(connection_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let force = query.get("force").map(|v| v == "1").unwrap_or(false);
    match state.store.get_provider_connection_by_id(&connection_id) {
        Ok(Some(conn)) => {
            let auth_type = conn.get("authType").and_then(Value::as_str).unwrap_or("");
            let provider_owned = conn
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let provider = provider_owned.as_str();
            let is_oauth = auth_type == "oauth";
            let is_apikey_eligible = (auth_type == "apikey" || auth_type == "api_key")
                && openproxy_http_api::catalog::USAGE_APIKEY.contains(&provider);
            let is_lease = auth_type == "mcode-lease";
            if !is_oauth && !is_apikey_eligible && !is_lease {
                return Json(json!({"message": "Usage not available for this connection"}))
                    .into_response();
            }
            if provider == "xiaomi-mimo" {
                return Json(fetch_xiaomi_mimo_usage(&conn).await).into_response();
            }
            if let Some((_, _, missing_key_message)) = simple_bearer_usage_target(provider) {
                // Credential sourcing mirrors the oracle handlers
                // (glm/kimi/clinepass/codebuddy/qoder fall back to the
                // OAuth accessToken); missing → oracle message (200).
                let Some(credential) = resolve_usage_credential(provider, &conn) else {
                    return Json(json!({"message": missing_key_message})).into_response();
                };
                let psd = conn
                    .get("providerSpecificData")
                    .cloned()
                    .unwrap_or(json!({}));
                let usage = fetch_simple_bearer_usage(provider, &credential, &psd).await;
                return Json(usage).into_response();
            }
            if provider == "iflow" {
                if is_oauth {
                    match refresh_iflow_oauth_connection(&state, &conn).await {
                        // Refresh persists inside the refresher; the
                        // static response below does not read `conn`.
                        Ok(_) => {}
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                return (
                    StatusCode::OK,
                    Json(json!({"message": "iFlow connected. Usage tracked per request."})),
                )
                    .into_response();
            }
            if provider == "github" {
                let mut conn = conn;
                if is_oauth {
                    match refresh_github_oauth_connection(&state, &conn).await {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .or_else(|| conn.get("apiKey").and_then(Value::as_str))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (StatusCode::OK, Json(json!({"message":"No GitHub access token available. Please re-authorize the connection."}))).into_response();
                }
                let mut usage = fetch_github_usage(&token).await;
                if is_oauth
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) = refresh_github_oauth_connection(&state, &conn).await {
                        conn = updated;
                        let retry_token = conn
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .or_else(|| conn.get("apiKey").and_then(Value::as_str))
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !retry_token.is_empty() {
                            usage = fetch_github_usage(&retry_token).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            if provider == "claude" {
                let mut conn = conn;
                if is_oauth {
                    // Oracle: refresh before usage fetch; on refresh failure return 401.
                    match refresh_claude_oauth_connection(&state, &conn).await {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = claude_access_token(&conn);
                if token.is_empty() {
                    return (
                        StatusCode::OK,
                        Json(json!({"message":"Claude connected. No access token available."})),
                    )
                        .into_response();
                }
                let mut usage = fetch_claude_usage(&token, force).await;
                if is_oauth
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) = refresh_claude_oauth_connection(&state, &conn).await {
                        conn = updated;
                        let retry_token = claude_access_token(&conn);
                        if !retry_token.is_empty() {
                            usage = fetch_claude_usage(&retry_token, force).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            if provider == "codex" {
                let mut conn = conn;
                if is_oauth {
                    match refresh_codex_oauth_connection(&state, &conn).await {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = codex_access_token(&conn);
                if token.is_empty() {
                    return (
                        StatusCode::OK,
                        Json(json!({"message":"Codex connected. No access token available."})),
                    )
                        .into_response();
                }
                let account_id = codex_account_id(&conn);
                let mut usage = fetch_codex_usage(&token, account_id.as_deref()).await;
                if is_oauth
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) = refresh_codex_oauth_connection(&state, &conn).await {
                        conn = updated;
                        let retry_token = codex_access_token(&conn);
                        let retry_account = codex_account_id(&conn);
                        if !retry_token.is_empty() {
                            usage = fetch_codex_usage(&retry_token, retry_account.as_deref()).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }

            if provider == "zed" {
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let user_id = conn
                    .get("providerSpecificData")
                    .and_then(|p| p.get("userId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (StatusCode::OK, Json(json!({"message":"Zed access token not available. Re-connect Zed to view quota."}))).into_response();
                }
                if user_id.is_empty() {
                    return (StatusCode::OK, Json(json!({"message":"Zed credential is missing user id. Re-connect Zed to view quota."}))).into_response();
                }
                return (
                    StatusCode::OK,
                    Json(fetch_zed_usage(&token, &user_id).await),
                )
                    .into_response();
            }
            if provider == "gemini-cli" {
                let mut conn = conn;
                if is_oauth {
                    match refresh_google_oauth_connection(
                        &state,
                        &conn,
                        "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
                        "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",
                    )
                    .await
                    {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (StatusCode::OK, Json(json!({"plan":"Free","message":"Gemini CLI access token not available."}))).into_response();
                }
                let project_id = conn
                    .get("providerSpecificData")
                    .and_then(|p| p.get("projectId"))
                    .and_then(Value::as_str)
                    .or_else(|| conn.get("projectId").and_then(Value::as_str))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut usage = fetch_gemini_cli_usage(&token, &project_id).await;
                if is_oauth
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) = refresh_google_oauth_connection(
                        &state,
                        &conn,
                        "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
                        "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",
                    )
                    .await
                    {
                        conn = updated;
                        let retry_token = conn
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let retry_project = conn
                            .get("providerSpecificData")
                            .and_then(|p| p.get("projectId"))
                            .and_then(Value::as_str)
                            .or_else(|| conn.get("projectId").and_then(Value::as_str))
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !retry_token.is_empty() {
                            usage = fetch_gemini_cli_usage(&retry_token, &retry_project).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            if provider == "antigravity" {
                let mut conn = conn;
                if is_oauth {
                    match refresh_google_oauth_connection(
                        &state,
                        &conn,
                        "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com",
                        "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",
                    )
                    .await
                    {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (
                        StatusCode::OK,
                        Json(json!({"message":"Antigravity access token not available."})),
                    )
                        .into_response();
                }
                let project_id = conn
                    .get("providerSpecificData")
                    .and_then(|p| p.get("projectId"))
                    .and_then(Value::as_str)
                    .or_else(|| conn.get("projectId").and_then(Value::as_str))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut usage = fetch_antigravity_usage(&token, &project_id).await;
                if is_oauth
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) = refresh_google_oauth_connection(
                        &state,
                        &conn,
                        "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com",
                        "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",
                    )
                    .await
                    {
                        conn = updated;
                        let retry_token = conn
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let retry_project = conn
                            .get("providerSpecificData")
                            .and_then(|p| p.get("projectId"))
                            .and_then(Value::as_str)
                            .or_else(|| conn.get("projectId").and_then(Value::as_str))
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !retry_token.is_empty() {
                            usage = fetch_antigravity_usage(&retry_token, &retry_project).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            if provider == "grok-cli" {
                let mut conn = conn;
                if is_oauth {
                    match refresh_xai_oauth_connection(&state, &conn).await {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (
                        StatusCode::OK,
                        Json(json!({"message":"Grok CLI access token not available."})),
                    )
                        .into_response();
                }
                let psd = conn
                    .get("providerSpecificData")
                    .cloned()
                    .unwrap_or(json!({}));
                let mut usage = fetch_grok_cli_usage(&token, &psd).await;
                if is_oauth
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) = refresh_xai_oauth_connection(&state, &conn).await {
                        conn = updated;
                        let retry_token = conn
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let retry_psd = conn
                            .get("providerSpecificData")
                            .cloned()
                            .unwrap_or(json!({}));
                        if !retry_token.is_empty() {
                            usage = fetch_grok_cli_usage(&retry_token, &retry_psd).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            if provider == "kiro" {
                let mut conn = conn;
                let psd0 = conn
                    .get("providerSpecificData")
                    .cloned()
                    .unwrap_or(json!({}));
                let auth_method = psd0.get("authMethod").and_then(Value::as_str).unwrap_or("");
                let can_refresh = is_oauth
                    && auth_method != "api_key"
                    && conn.get("refreshToken").and_then(Value::as_str).is_some();
                if can_refresh {
                    match refresh_kiro_oauth_connection(&state, &conn).await {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (StatusCode::OK, Json(json!({"message":"Kiro access token not available. Re-authorize the connection."}))).into_response();
                }
                let psd = conn
                    .get("providerSpecificData")
                    .cloned()
                    .unwrap_or(json!({}));
                let mut usage = fetch_kiro_usage(&token, &psd).await;
                if can_refresh && usage_value_auth_expired(&usage) {
                    if let Ok(updated) = refresh_kiro_oauth_connection(&state, &conn).await {
                        conn = updated;
                        let retry_token = conn
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let retry_psd = conn
                            .get("providerSpecificData")
                            .cloned()
                            .unwrap_or(json!({}));
                        if !retry_token.is_empty() {
                            usage = fetch_kiro_usage(&retry_token, &retry_psd).await;
                        }
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            if provider == "cursor" {
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return (StatusCode::OK, Json(json!({"message":"Cursor access token not available. Reconnect Cursor to view quota."}))).into_response();
                }
                let psd = conn
                    .get("providerSpecificData")
                    .cloned()
                    .unwrap_or(json!({}));
                return (StatusCode::OK, Json(fetch_cursor_usage(&token, &psd).await))
                    .into_response();
            }
            if provider == "minimax-code" || provider == "minimax-code-global" {
                let mut conn = conn;
                let is_lease = conn.get("authType").and_then(Value::as_str) == Some("mcode-lease");
                if is_oauth
                    && !is_lease
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    match refresh_minimax_code_oauth_connection(&state, &conn, provider).await {
                        Ok(updated) => conn = updated,
                        Err(e) => {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error": format!("Credential refresh failed: {e}")})),
                            )
                                .into_response();
                        }
                    }
                }
                let mut usage = fetch_minimax_code_usage(provider, &conn).await;
                if is_oauth
                    && !is_lease
                    && usage_value_auth_expired(&usage)
                    && conn.get("refreshToken").and_then(Value::as_str).is_some()
                {
                    if let Ok(updated) =
                        refresh_minimax_code_oauth_connection(&state, &conn, provider).await
                    {
                        conn = updated;
                        usage = fetch_minimax_code_usage(provider, &conn).await;
                    }
                }
                return (StatusCode::OK, Json(usage)).into_response();
            }
            // Oracle getUsageForProvider returns this message for unknown
            // providers (200 JSON), not a 501. Keep explicit.
            (
                StatusCode::OK,
                Json(json!({"message": format!("Usage API not implemented for {provider}")})),
            )
                .into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch connection",
        ),
    }
}

fn uuid_v4_simple() -> String {
    // ponytail: not cryptographic; sufficient for redeem_request_id correlation.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{nanos:x}-{:x}-4{:x}-{:x}",
        std::process::id(),
        nanos >> 16,
        nanos >> 32
    )
}

fn claude_access_token(conn: &Value) -> String {
    conn.get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}
fn codex_access_token(conn: &Value) -> String {
    claude_access_token(conn)
}

fn usage_auth_expired_message(msg: &str) -> bool {
    let m = msg.to_lowercase();
    [
        "expired",
        "authentication",
        "unauthorized",
        "401",
        "re-authorize",
    ]
    .iter()
    .any(|p| m.contains(p))
}
fn usage_value_auth_expired(v: &Value) -> bool {
    v.get("message")
        .and_then(Value::as_str)
        .map(usage_auth_expired_message)
        .unwrap_or(false)
}

pub(crate) async fn refresh_claude_oauth_connection(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    // Oracle: refreshAndUpdateCredentials -> executor.refreshFromGrant (claude json body).
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .post("https://api.anthropic.com/v1/oauth/token")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&json!({
            "grant_type":"refresh_token",
            "refresh_token": refresh_token,
            "client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e"
        }))
        .send()
        .await
        .map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string();
        let lower = err_text.to_lowercase();
        if lower.contains("invalid_grant")
            || lower.contains("refresh_token_reused")
            || lower.contains("invalid_request")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}

pub(crate) async fn refresh_codex_oauth_connection(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    // Oracle: refreshCodexToken (openai token endpoint, JSON body).
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .post("https://auth.openai.com/oauth/token")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&json!({
            "client_id":"app_EMoamEEZ73f0CkXaXp7hrann",
            "grant_type":"refresh_token",
            "refresh_token": refresh_token
        }))
        .send()
        .await
        .map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string();
        let lower = err_text.to_lowercase();
        if lower.contains("invalid_grant")
            || lower.contains("refresh_token_reused")
            || lower.contains("invalid_request")
            || lower.contains("unauthorized_client")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(idt) = body
        .get("id_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("idToken".into(), Value::String(idt.to_string()));
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}

pub(crate) async fn refresh_google_oauth_connection(
    state: &AppState,
    conn: &Value,
    client_id: &str,
    client_secret: &str,
) -> Result<Value, String> {
    // Oracle: gemini-cli/antigravity executor.refreshCredentials (form refresh).
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let form = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}&client_secret={}",
        percent_encode_path_query(refresh_token),
        percent_encode_path_query(client_id),
        percent_encode_path_query(client_secret)
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form)
        .send()
        .await
        .map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string().to_lowercase();
        if err_text.contains("invalid_grant")
            || err_text.contains("refresh_token_reused")
            || err_text.contains("invalid_request")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}
pub(crate) async fn refresh_github_oauth_connection(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    // Oracle: executors/github.refreshGitHubToken (form, client_id only; secret optional).
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut form = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        percent_encode_path_query(refresh_token),
        percent_encode_path_query("Iv1.b507a08c87ecfe98")
    );
    // clientSecret omitted when absent (oracle parity)
    let _ = &mut form;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .post("https://github.com/login/oauth/access_token")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form)
        .send()
        .await
        .map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string().to_lowercase();
        if err_text.contains("invalid_grant")
            || err_text.contains("bad_refresh_token")
            || err_text.contains("unauthorized")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}

/// Boxed non-inlined boundary (round 39 binary trim, same pattern
/// as `precise_dispatch::precise_chat_attempt`): the plain
/// `async fn` poll was cloned into 8 codegen units (179,802 B
/// total in the retained release rlib). Behavior is unchanged
/// apart from one allocation per call, on a path that already
/// does an upstream token-refresh HTTP request.
#[inline(never)]
pub(crate) fn refresh_kiro_oauth_connection<'a>(
    state: &'a AppState,
    conn: &'a Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send + 'a>> {
    Box::pin(refresh_kiro_oauth_connection_inner(state, conn))
}

async fn refresh_kiro_oauth_connection_inner(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    // Oracle subset: tokenRefresh/providers.js refreshKiroToken (idc/builder-id style).
    // external_idp requires endpoint-specific params not modeled in Rust usage path.
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    let psd = conn
        .get("providerSpecificData")
        .cloned()
        .unwrap_or(json!({}));
    let auth_method = psd
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("builder-id");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    if auth_method == "external_idp" {
        // Oracle: tokenRefresh/providers.js + kiroExternalIdp.buildExternalIdpRefreshParams.
        let client_id = psd
            .get("clientId")
            .and_then(Value::as_str)
            .or_else(|| psd.get("client_id").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
        let token_endpoint_raw = psd
            .get("tokenEndpoint")
            .and_then(Value::as_str)
            .or_else(|| psd.get("token_endpoint").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
        if client_id.is_empty() {
            return Err("Kiro external_idp refresh missing clientId".to_string());
        }
        let token_endpoint =
            openproxy_providers::kiro_external_idp::validate_microsoft_token_endpoint(Some(
                &token_endpoint_raw,
            ))
            .map_err(|e| format!("Kiro external_idp refresh invalid token endpoint: {e}"))?;
        let scope = match psd.get("scope").or_else(|| psd.get("scopes")) {
            Some(Value::String(s)) => openproxy_providers::kiro_external_idp::normalize_scope(
                openproxy_providers::kiro_external_idp::ScopeInput::Single(s),
            ),
            Some(Value::Array(arr)) => {
                let vals: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                openproxy_providers::kiro_external_idp::normalize_scope(
                    openproxy_providers::kiro_external_idp::ScopeInput::Multiple(&vals),
                )
            }
            _ => String::new(),
        };
        if scope.is_empty() {
            return Err("Kiro external_idp refresh missing scope".to_string());
        }
        let form = format!(
            "grant_type=refresh_token&client_id={}&refresh_token={}&scope={}",
            percent_encode_path_query(&client_id),
            percent_encode_path_query(refresh_token),
            percent_encode_path_query(&scope),
        );
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let resp = client
            .post(&token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .body(form)
            .send()
            .await
            .map_err(|e| format!("Credential refresh failed: {e}"))?;
        let status = resp.status();
        let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or(Value::Null);
        if !status.is_success() {
            let err_text = body.to_string().to_lowercase();
            if err_text.contains("invalid_grant")
                || err_text.contains("unauthorized")
                || err_text.contains("expired")
            {
                return Err(
                    "Refresh token invalid or reused. Please re-authorize the connection."
                        .to_string(),
                );
            }
            return Err(
                "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
            );
        }
        let access_token = body
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if access_token.is_empty() {
            return Err(
                "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
            );
        }
        let mut patch = serde_json::Map::new();
        patch.insert("accessToken".into(), Value::String(access_token));
        if let Some(rt) = body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            patch.insert("refreshToken".into(), Value::String(rt.to_string()));
        }
        if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
            let expires_at =
                chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
            patch.insert("expiresAt".into(), Value::String(expires_at));
            patch.insert("expiresIn".into(), json!(exp as i64));
        }
        // Oracle returns merged providerSpecificData; keep existing + normalized authMethod/clientId/tokenEndpoint/scope.
        let mut psd_patch = psd.clone();
        if let Some(obj) = psd_patch.as_object_mut() {
            obj.insert("authMethod".into(), Value::String("external_idp".into()));
            obj.insert("clientId".into(), Value::String(client_id.clone()));
            obj.insert(
                "tokenEndpoint".into(),
                Value::String(token_endpoint.clone()),
            );
            obj.insert("scope".into(), Value::String(scope.clone()));
        }
        patch.insert("providerSpecificData".into(), psd_patch);
        patch.insert(
            "updatedAt".into(),
            Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
        );
        let updated = state
            .store
            .update_provider_connection(id, &Value::Object(patch))
            .map_err(|_| {
                "Failed to refresh credentials. Please re-authorize the connection.".to_string()
            })?;
        return updated.ok_or_else(|| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        });
    }
    let client_id = psd
        .get("clientId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client_secret = psd
        .get("clientSecret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let region = psd
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("us-east-1");
    let endpoint = format!("https://oidc.{region}.amazonaws.com/token");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = if !client_id.is_empty() && !client_secret.is_empty() {
        client.post(&endpoint).header("Content-Type","application/json").json(&json!({"clientId":client_id,"clientSecret":client_secret,"refreshToken":refresh_token,"grantType":"refresh_token"})).send().await
    } else {
        client.post(&endpoint).header("Content-Type","application/json").json(&json!({"refreshToken":refresh_token})).send().await
    }.map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string().to_lowercase();
        if err_text.contains("invalid_grant")
            || err_text.contains("unauthorized")
            || err_text.contains("expired")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("accessToken")
        .and_then(Value::as_str)
        .or_else(|| body.get("access_token").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refreshToken")
        .and_then(Value::as_str)
        .or_else(|| body.get("refresh_token").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(exp) = body
        .get("expiresIn")
        .and_then(Value::as_f64)
        .or_else(|| body.get("expires_in").and_then(Value::as_f64))
    {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}
pub(crate) async fn refresh_iflow_oauth_connection(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    // Oracle: REFRESH_PROFILES.iflow -> Basic Auth + form (grant_type,refresh_token,client_id,client_secret).
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let client_id = "10009311001";
    let client_secret = "4Z3YjXycVsQvyGF1etiNlIBB4RsqSDtW";
    let form = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}&client_secret={}",
        percent_encode_path_query(refresh_token),
        percent_encode_path_query(client_id),
        percent_encode_path_query(client_secret),
    );
    let basic = b64_encode(format!("{client_id}:{client_secret}").as_bytes());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .post("https://iflow.cn/oauth/token")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .header("Authorization", format!("Basic {basic}"))
        .body(form)
        .send()
        .await
        .map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string().to_lowercase();
        if err_text.contains("invalid_grant")
            || err_text.contains("refresh_token_reused")
            || err_text.contains("invalid_request")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}

pub(crate) async fn refresh_xai_oauth_connection(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    // Oracle: XaiService.refreshAccessToken (static/fallback tokenUrl, form POST, no secret).
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let form = format!(
        "grant_type=refresh_token&client_id={}&refresh_token={}",
        percent_encode_path_query("b1a00492-073a-47ea-816f-4c329264a828"),
        percent_encode_path_query(refresh_token),
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = client
        .post("https://auth.x.ai/oauth2/token")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form)
        .send()
        .await
        .map_err(|e| format!("Credential refresh failed: {e}"))?;
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() {
        let err_text = body.to_string().to_lowercase();
        if err_text.contains("invalid_grant")
            || err_text.contains("refresh_token_reused")
            || err_text.contains("invalid_request")
        {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}

pub(crate) async fn refresh_minimax_code_oauth_connection(
    state: &AppState,
    conn: &Value,
    provider: &str,
) -> Result<Value, String> {
    // Oracle: refreshMiniMaxCodeToken (form, mcode-public, single-use rotate; invalid_grant = sign-in gone).
    // Oracle keeps existing token on non-invalid_grant refresh errors; mirror that by returning conn unchanged.
    let id = conn.get("id").and_then(Value::as_str).unwrap_or("");
    let refresh_token = conn
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if id.is_empty() || refresh_token.is_empty() {
        return Err(
            "Failed to refresh credentials. Please re-authorize the connection.".to_string(),
        );
    }
    let token_url = if provider == "minimax-code-global" {
        "https://account.minimax.io/oauth2/token"
    } else {
        "https://account.minimax.cn/oauth2/token"
    };
    let form = format!(
        "grant_type=refresh_token&refresh_token={}&client_id=mcode-public&scope=agent.default&audience=agent-backend",
        percent_encode_path_query(refresh_token),
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let resp = match client
        .post(token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Ok(conn.clone()), // oracle soft-fail
    };
    let status = resp.status();
    let body: Value = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    if !status.is_success() || body.get("error").and_then(Value::as_str).is_some() {
        let err = body.get("error").and_then(Value::as_str).unwrap_or("");
        if status.as_u16() == 400 && err == "invalid_grant" {
            return Err(
                "Refresh token invalid or reused. Please re-authorize the connection.".to_string(),
            );
        }
        return Ok(conn.clone()); // oracle soft-fail: keep current access token
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Ok(conn.clone());
    }
    let mut patch = serde_json::Map::new();
    patch.insert("accessToken".into(), Value::String(access_token));
    if let Some(rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patch.insert("refreshToken".into(), Value::String(rt.to_string()));
    } else {
        patch.insert(
            "refreshToken".into(),
            Value::String(refresh_token.to_string()),
        );
    }
    if let Some(exp) = body.get("expires_in").and_then(Value::as_f64) {
        let expires_at =
            chrono_like_iso_from_ms((now_unix_secs() as f64 + exp).max(0.0) as i64 * 1000);
        patch.insert("expiresAt".into(), Value::String(expires_at));
        patch.insert("expiresIn".into(), json!(exp as i64));
    }
    patch.insert(
        "updatedAt".into(),
        Value::String(chrono_like_iso_from_ms(now_unix_secs() * 1000)),
    );
    let updated = state
        .store
        .update_provider_connection(id, &Value::Object(patch))
        .map_err(|_| {
            "Failed to refresh credentials. Please re-authorize the connection.".to_string()
        })?;
    updated.ok_or_else(|| {
        "Failed to refresh credentials. Please re-authorize the connection.".to_string()
    })
}

pub(crate) fn b64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn codex_account_id(conn: &Value) -> Option<String> {
    let psd = conn.get("providerSpecificData");
    for key in ["workspaceId", "accountId", "chatgptAccountId"] {
        if let Some(v) = psd
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(v.to_string());
        }
    }
    None
}

/// POST /api/usage/{connectionId}/claude-reset — oracle: 404 missing;
/// 400 unless claude+oauth; spend one reset grant (profile->org, POST reset).
/// Refreshes credentials first (oracle parity); cache evicted on successful reset.
pub async fn claude_reset_post(
    State(state): State<AppState>,
    Path(connection_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    match state.store.get_provider_connection_by_id(&connection_id) {
        Ok(Some(conn)) => {
            let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
            let auth_type = conn.get("authType").and_then(Value::as_str).unwrap_or("");
            if provider != "claude" || auth_type != "oauth" {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Limit reset is only available for Claude OAuth connections.",
                );
            }
            let grant_id = body.get("grantId").and_then(Value::as_str).unwrap_or("");
            if grant_id.is_empty()
                || grant_id.len() > 40
                || !grant_id
                    .chars()
                    .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || c == '_' || c == '-')
            {
                return err(StatusCode::INTERNAL_SERVER_ERROR, "Invalid reset grant id.");
            }
            let conn = match refresh_claude_oauth_connection(&state, &conn).await {
                Ok(updated) => updated,
                Err(e) => {
                    let status = if e.contains("reused") || e.contains("invalid or reused") {
                        StatusCode::UNAUTHORIZED
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    return err(status, &format!("Credential refresh failed: {e}"));
                }
            };
            let token = conn
                .get("accessToken")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if token.is_empty() {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "No Claude access token available. Please re-authorize the connection.",
                );
            }
            let client = reqwest::Client::new();
            let headers = |req: reqwest::RequestBuilder| {
                req.header("Authorization", format!("Bearer {token}"))
                    .header("anthropic-beta", "oauth-2025-04-20")
                    .header("anthropic-version", "2023-06-01")
                    .header("User-Agent", "claude-cli/2.1.76 (external, cli)")
            };
            let profile = headers(client.get("https://api.anthropic.com/api/oauth/profile"))
                .send()
                .await;
            let profile: Value = match profile {
                Ok(r) => read_json_capped::<Value>(r, MAX_UPSTREAM_BODY_BYTES)
                    .await
                    .unwrap_or(Value::Null),
                Err(e) => return err(StatusCode::BAD_GATEWAY, &e.to_string()),
            };
            let org_id = profile
                .get("organization")
                .and_then(|o| o.get("uuid"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if org_id.is_empty() {
                return err(
                    StatusCode::BAD_GATEWAY,
                    "Cannot resolve Claude organization.",
                );
            }
            let url =
                format!("https://api.anthropic.com/api/organizations/{org_id}/reset_rate_limits");
            let res = headers(client.post(&url)).header("Content-Type", "application/json")
                .json(&json!({"program":"cedar_ember","grant_id":grant_id,"request_id":uuid_v4_simple()}))
                .send().await;
            let res = match res {
                Ok(r) => r,
                Err(e) => return err(StatusCode::BAD_GATEWAY, &e.to_string()),
            };
            let status = res.status();
            let data: Value = read_json_capped::<Value>(res, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or(Value::Null);
            let ok =
                status.is_success() && data.get("result").and_then(Value::as_str) == Some("reset");
            let mut out = json!({"ok": ok, "status": status.as_u16(), "result": data.get("result"), "reason": data.get("reason"), "resetsLeft": data.get("resets_left"), "message": data.get("error").and_then(|e| e.get("message")).and_then(Value::as_str)});
            if ok {
                if let Ok(mut m) = claude_usage_cache().lock() {
                    m.remove(&token);
                }
            }
            if !ok {
                let code = if status.as_u16() >= 400 && status.as_u16() < 500 {
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::CONFLICT)
                } else {
                    StatusCode::CONFLICT
                };
                let msg = data
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!(
                            "Reset not applied: {}",
                            data.get("reason")
                                .and_then(Value::as_str)
                                .or(data.get("result").and_then(Value::as_str))
                                .unwrap_or("unknown")
                        )
                    });
                if let Some(o) = out.as_object_mut() {
                    o.insert("message".into(), Value::String(msg));
                }
                return (code, Json(out)).into_response();
            }
            Json(out).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch connection",
        ),
    }
}

/// GET /api/usage/{connectionId}/codex-reset-credits — oracle: 404 missing;
/// 400 unless codex/oauth|access_token; lists reset credits (wham GET).
/// OAuth: refresh-first + one auth-expired retry (oracle parity).
pub async fn codex_reset_credits_get(
    State(state): State<AppState>,
    Path(connection_id): Path<String>,
) -> Response {
    match state.store.get_provider_connection_by_id(&connection_id) {
        Ok(Some(mut conn)) => {
            let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
            if provider != "codex" {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Codex reset credits are only available for Codex connections.",
                );
            }
            let auth_type = conn
                .get("authType")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let is_oauth = auth_type == "oauth";
            if auth_type != "oauth" && auth_type != "access_token" {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Codex reset credits require an OAuth or access-token connection.",
                );
            }
            if is_oauth {
                match refresh_codex_oauth_connection(&state, &conn).await {
                    Ok(updated) => conn = updated,
                    Err(e) => {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": format!("Credential refresh failed: {e}")})),
                        )
                            .into_response();
                    }
                }
            }
            let send = |conn: &Value| {
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let account_id = codex_account_id(conn);
                async move {
                    if token.is_empty() {
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "No Codex access token available. Please re-authorize the connection."
                                .to_string(),
                        ));
                    }
                    let mut req = reqwest::Client::new()
                        .get("https://chatgpt.com/backend-api/wham/rate-limit-reset-credits")
                        .header("Authorization", format!("Bearer {token}"))
                        .header("Accept", "application/json")
                        .header("OpenAI-Beta", "codex-1")
                        .header("originator", "codex_cli_rs");
                    if let Some(account_id) = account_id {
                        req = req.header("ChatGPT-Account-ID", account_id);
                    }
                    let res = req
                        .send()
                        .await
                        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    let status = res.status();
                    let data: Value = read_json_capped::<Value>(res, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or(Value::Null);
                    Ok((status, data))
                }
            };
            let (status, data) = match send(&conn).await {
                Ok(v) => v,
                Err((s, m)) => return err(s, &m),
            };
            let (status, data) = if !status.is_success()
                && is_oauth
                && conn.get("refreshToken").and_then(Value::as_str).is_some()
            {
                let msg = data
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| data.get("error").and_then(Value::as_str))
                    .or_else(|| data.get("detail").and_then(Value::as_str))
                    .unwrap_or("");
                if usage_auth_expired_message(msg) || status.as_u16() == 401 {
                    if let Ok(updated) = refresh_codex_oauth_connection(&state, &conn).await {
                        conn = updated;
                        match send(&conn).await {
                            Ok(v) => v,
                            Err((s, m)) => return err(s, &m),
                        }
                    } else {
                        (status, data)
                    }
                } else {
                    (status, data)
                }
            } else {
                (status, data)
            };
            if !status.is_success() {
                let msg = data
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| data.get("error").and_then(Value::as_str))
                    .or_else(|| data.get("detail").and_then(Value::as_str))
                    .unwrap_or(&format!(
                        "Codex reset credits API unavailable ({}).",
                        status.as_u16()
                    ))
                    .to_string();
                return err(StatusCode::INTERNAL_SERVER_ERROR, &msg);
            }
            let credits = data
                .get("credits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mapped: Vec<Value> = credits.into_iter().map(|c| {
                let iso = |v: &Value| -> Value {
                    if let Some(s)=v.as_str() { return Value::String(s.to_string()); }
                    if let Some(n)=v.as_f64() {
                        let ms = if n < 1e12 { n*1000.0 } else { n };
                        return Value::String(chrono_like_iso_from_ms(ms as i64));
                    }
                    Value::Null
                };
                json!({
                    "status": c.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                    "grantedAt": c.get("granted_at").map(iso).or_else(|| c.get("grantedAt").cloned()).unwrap_or(Value::Null),
                    "expiresAt": c.get("expires_at").map(iso).or_else(|| c.get("expiresAt").cloned()).unwrap_or(Value::Null),
                })
            }).collect();
            let available = to_finite_number(
                data.get("available_count")
                    .or_else(|| data.get("availableCount")),
                0.0,
            )
            .max(0.0);
            Json(json!({"availableCount": available, "credits": mapped})).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch connection",
        ),
    }
}

/// POST /api/usage/{connectionId}/codex-reset-credits — oracle: 404 missing;
/// 400 unless codex/oauth|access_token; consumes a reset credit (POST consume).
/// OAuth: refresh-first + one auth-expired retry (oracle parity).
pub async fn codex_reset_credits_post(
    State(state): State<AppState>,
    Path(connection_id): Path<String>,
) -> Response {
    match state.store.get_provider_connection_by_id(&connection_id) {
        Ok(Some(mut conn)) => {
            let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
            if provider != "codex" {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Codex reset credits are only available for Codex connections.",
                );
            }
            let auth_type = conn
                .get("authType")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let is_oauth = auth_type == "oauth";
            if auth_type != "oauth" && auth_type != "access_token" {
                return err(
                    StatusCode::BAD_REQUEST,
                    "Codex reset credits require an OAuth or access-token connection.",
                );
            }
            if is_oauth {
                match refresh_codex_oauth_connection(&state, &conn).await {
                    Ok(updated) => conn = updated,
                    Err(e) => {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": format!("Credential refresh failed: {e}")})),
                        )
                            .into_response();
                    }
                }
            }
            let redeem_request_id = uuid_v4_simple();
            let do_consume = |conn: &Value, rid: String| {
                let token = conn
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let account_id = codex_account_id(conn);
                async move {
                    if token.is_empty() {
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "No Codex access token available. Please re-authorize the connection."
                                .to_string(),
                        ));
                    }
                    let mut req = reqwest::Client::new()
                        .post(
                            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume",
                        )
                        .header("Authorization", format!("Bearer {token}"))
                        .header("Accept", "application/json")
                        .header("Content-Type", "application/json")
                        .json(&json!({"redeem_request_id": rid}));
                    if let Some(account_id) = account_id {
                        req = req.header("ChatGPT-Account-ID", account_id);
                    }
                    let res = req.send().await.map_err(|e| {
                        (
                            StatusCode::BAD_GATEWAY,
                            format!("Failed to consume Codex reset credit: {e}"),
                        )
                    })?;
                    let status = res.status();
                    let data: Value = read_json_capped::<Value>(res, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or(Value::Null);
                    Ok((status, data))
                }
            };
            let (status, data) = match do_consume(&conn, redeem_request_id.clone()).await {
                Ok(v) => v,
                Err((s, m)) => return err(s, &m),
            };
            let auth_expired = {
                let code = data.get("code").and_then(Value::as_str).unwrap_or("");
                let msg = data.get("message").and_then(Value::as_str).unwrap_or("");
                usage_auth_expired_message(msg)
                    || usage_auth_expired_message(code)
                    || status.as_u16() == 401
            };
            let (status, data) = if is_oauth
                && auth_expired
                && conn.get("refreshToken").and_then(Value::as_str).is_some()
            {
                if let Ok(updated) = refresh_codex_oauth_connection(&state, &conn).await {
                    conn = updated;
                    match do_consume(&conn, redeem_request_id.clone()).await {
                        Ok(v) => v,
                        Err((s, m)) => return err(s, &m),
                    }
                } else {
                    (status, data)
                }
            } else {
                (status, data)
            };
            let code = data
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let windows_reset = data
                .get("windows_reset")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let success = status.is_success() && (code == "reset" || windows_reset > 0.0);
            if success {
                return Json(json!({"code":code,"reset":true,"windows_reset":windows_reset,"redeemRequestId":redeem_request_id,"credit":data.get("credit").cloned().unwrap_or(Value::Null)})).into_response();
            }
            if status.is_success() && code == "no_credit" {
                return (StatusCode::CONFLICT, Json(json!({"code":"no_credit","reset":false,"windows_reset":windows_reset,"message":"No Codex reset credits available."}))).into_response();
            }
            let msg = data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Codex reset credit consume returned an unexpected response.")
                .to_string();
            let out_status = if status.as_u16() >= 400 && status.as_u16() < 500 {
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY)
            } else {
                StatusCode::BAD_GATEWAY
            };
            (out_status, Json(json!({"code": if code.is_empty(){Value::String("unknown_response".into())} else {Value::String(code)}, "reset":false, "windows_reset":windows_reset, "message": msg}))).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch connection",
        ),
    }
}

/// Background-refresh dispatch: route a
/// due OAuth connection to the same per-provider refreshers the usage
/// paths use. Unknown providers error explicitly (logged by scheduler).
pub(crate) async fn refresh_oauth_connection_dispatch(
    state: &AppState,
    conn: &Value,
) -> Result<Value, String> {
    let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
    match provider {
        "claude" => refresh_claude_oauth_connection(state, conn).await,
        "codex" => refresh_codex_oauth_connection(state, conn).await,
        "github" | "copilot" => refresh_github_oauth_connection(state, conn).await,
        "kiro" => refresh_kiro_oauth_connection(state, conn).await,
        "iflow" => refresh_iflow_oauth_connection(state, conn).await,
        "xai" | "grok-cli" => refresh_xai_oauth_connection(state, conn).await,
        "minimax-code" | "minimax-code-global" => {
            refresh_minimax_code_oauth_connection(state, conn, provider).await
        }
        "gemini-cli" => {
            refresh_google_oauth_connection(
                state,
                conn,
                "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
                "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",
            )
            .await
        }
        "antigravity" => {
            refresh_google_oauth_connection(
                state,
                conn,
                "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com",
                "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",
            )
            .await
        }
        other => Err(format!("no OAuth refresher for provider {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn period_validation_accepts_valid_and_rejects_invalid() {
        assert!(is_valid_period("today"));
        assert!(is_valid_period("24h"));
        assert!(is_valid_period("7d"));
        assert!(is_valid_period("30d"));
        assert!(is_valid_period("60d"));
        assert!(is_valid_period("all"));
        assert!(!is_valid_period("bogus"));
        assert!(!is_valid_period(""));
        assert!(parse_period(&q(&[]), "7d").is_ok());
        assert_eq!(parse_period(&q(&[]), "7d").unwrap(), "7d");
        assert!(parse_period(&q(&[("period", "nope")]), "7d").is_err());
    }

    #[test]
    fn empty_stats_shape_has_oracle_keys() {
        let body = empty_stats_body();
        for key in [
            "totalRequests",
            "totalPromptTokens",
            "totalCompletionTokens",
            "totalCachedTokens",
            "totalCost",
            "byProvider",
            "byModel",
            "byAccount",
            "byApiKey",
            "byEndpoint",
            "last10Minutes",
            "pending",
            "activeRequests",
            "recentRequests",
            "errorProvider",
        ] {
            assert!(body.get(key).is_some(), "missing key {key}");
        }
        assert_eq!(body["totalRequests"], json!(0));
        assert_eq!(body["last10Minutes"].as_array().unwrap().len(), 10);
        assert_eq!(body["last10Minutes"][0]["requests"], json!(0));
        assert_eq!(body["pending"]["byModel"], json!({}));
        assert_eq!(body["errorProvider"], json!(""));
    }

    #[test]
    fn chart_zero_fill_counts() {
        assert_eq!(chart_zero_fill("today").as_array().unwrap().len(), 24);
        assert_eq!(chart_zero_fill("24h").as_array().unwrap().len(), 24);
        assert_eq!(chart_zero_fill("7d").as_array().unwrap().len(), 7);
        assert_eq!(chart_zero_fill("30d").as_array().unwrap().len(), 30);
        assert_eq!(chart_zero_fill("60d").as_array().unwrap().len(), 60);
        assert_eq!(chart_zero_fill("all").as_array().unwrap().len(), 0);
        let bucket = chart_zero_fill("7d")[0].clone();
        assert_eq!(bucket["tokens"], json!(0));
        assert_eq!(bucket["cost"], json!(0));
        assert_eq!(bucket["requests"], json!(0));
        assert!(bucket["label"].as_str().is_some());
        let hour_bucket = chart_zero_fill("24h")[0].clone();
        assert_eq!(hour_bucket["label"].as_str().unwrap().len(), 5);
    }

    #[test]
    fn redact_replaces_payload_keys() {
        let detail = json!({
            "id": "d1", "model": "gpt-4o", "provider": "openai",
            "request": {"messages": ["secret"]},
            "providerRequest": {"x": 1},
            "providerResponse": {"y": 2},
            "response": {"z": 3}
        });
        let redacted = redact_detail(&detail);
        assert_eq!(redacted["request"], json!({"redacted": true}));
        assert_eq!(redacted["providerRequest"], json!({"redacted": true}));
        assert_eq!(redacted["providerResponse"], json!({"redacted": true}));
        assert_eq!(redacted["response"], json!({"redacted": true}));
        assert_eq!(redacted["model"], json!("gpt-4o"));
        // Absent keys stay absent.
        let plain = redact_detail(&json!({"id": "d2"}));
        assert!(plain.get("request").is_none());
    }

    #[test]
    fn request_details_pagination_and_filter() {
        let rows: Vec<(String, Value)> = (0..25)
            .map(|i| {
                (
                    format!("k{i}"),
                    json!({
                        "id": format!("d{i}"),
                        "provider": if i % 2 == 0 { "openai" } else { "anthropic" },
                        "model": "m1",
                        "timestamp": format!("2026-01-{:02}T00:00:00.000Z", i + 1),
                        "request": {"secret": i}
                    }),
                )
            })
            .collect();

        let empty_q = RequestDetailsQuery::default();
        let page1 = build_request_details(&rows, &empty_q);
        assert_eq!(page1["details"].as_array().unwrap().len(), 20);
        assert_eq!(page1["pagination"]["totalItems"], json!(25));
        assert_eq!(page1["pagination"]["totalPages"], json!(2));
        assert_eq!(page1["pagination"]["hasNext"], json!(true));
        assert_eq!(page1["pagination"]["hasPrev"], json!(false));
        // Newest first + redacted.
        assert_eq!(page1["details"][0]["request"], json!({"redacted": true}));

        let page2_q = RequestDetailsQuery {
            page: Some("2".to_string()),
            ..Default::default()
        };
        let page2 = build_request_details(&rows, &page2_q);
        assert_eq!(page2["details"].as_array().unwrap().len(), 5);
        assert_eq!(page2["pagination"]["hasPrev"], json!(true));

        let filtered_q = RequestDetailsQuery {
            provider: Some("anthropic".to_string()),
            ..Default::default()
        };
        let filtered = build_request_details(&rows, &filtered_q);
        assert_eq!(filtered["pagination"]["totalItems"], json!(12));
        assert!(filtered["details"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["provider"] == json!("anthropic")));
    }

    #[test]
    fn parse_js_int_defaults() {
        assert_eq!(parse_js_int(None, 1), 1);
        assert_eq!(parse_js_int(Some(&"3".to_string()), 20), 3);
        assert_eq!(parse_js_int(Some(&"abc".to_string()), 20), 20);
        assert_eq!(parse_js_int(Some(&"0".to_string()), 1), 0);
    }

    #[test]
    fn deepseek_usage_parses_balance_infos() {
        let data = json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "usd", "total_balance": "10.50", "granted_balance": "1.00", "topped_up_balance": "9.50"},
                {"currency": "", "total_balance": "5"},
                {"currency": "CNY", "total_balance": 3}
            ]
        });
        let out = parse_deepseek_usage(&data);
        assert_eq!(out["plan"], json!("DeepSeek"));
        assert_eq!(out["quotas"]["Balance (USD)"]["total"], json!(10.5));
        assert_eq!(out["quotas"]["Balance (CNY)"]["total"], json!(3));
        assert_eq!(out["quotas"]["Balance (CNY)"]["currency"], json!("CNY"));
        assert_eq!(
            out["quotas"]["Balance (CNY)"]["isCreditBalance"],
            json!(true)
        );

        let empty = parse_deepseek_usage(&json!({"balance_infos": []}));
        assert_eq!(
            empty["message"],
            json!("DeepSeek connected. No balance data returned.")
        );
    }

    #[test]
    fn opencode_usage_parses_period_quotas() {
        let data = json!({
            "usage": {
                "rolling": {"percent": 10, "resetsAt": "2026-12-11T00:00:00.000Z"},
                "weekly": {"percent": "25.5"},
                "monthly": {"percent": "bogus"},
                "extra": {"percent": 1}
            }
        });
        let out = parse_opencode_usage(&data, "OpenCode Go").unwrap();
        assert_eq!(out["plan"], json!("OpenCode Go"));
        assert_eq!(out["quotas"]["Rolling"]["used"], json!(10));
        assert_eq!(out["quotas"]["Rolling"]["remainingPercentage"], json!(90));
        assert_eq!(
            out["quotas"]["Rolling"]["resetAt"],
            json!("2026-12-11T00:00:00.000Z")
        );
        assert_eq!(out["quotas"]["Weekly"]["used"], json!(25.5));
        assert!(out["quotas"].get("Monthly").is_none());
        assert!(parse_opencode_usage(&json!({}), "OpenCode Zen").is_none());
    }

    #[test]
    fn synthetic_usage_parses_subscription() {
        let data =
            json!({"subscription": {"limit": 1000, "requests": 250, "renewsAt": 1767225600}});
        let out = parse_synthetic_usage(&data);
        let q = &out["quotas"]["Requests"];
        assert_eq!(q["used"], json!(250));
        assert_eq!(q["total"], json!(1000));
        assert_eq!(q["percentage"], json!(25));
        assert_eq!(q["remaining"], json!(750));
        assert_eq!(q["resetAt"], json!("2026-01-01T00:00:00.000Z"));
        assert_eq!(
            parse_synthetic_usage(&json!({}))["message"],
            json!("Synthetic returned no subscription quota.")
        );
    }

    #[test]
    fn groq_duration_and_headers_parse() {
        assert_eq!(parse_groq_duration_ms("2m59.56s"), Some(179_560.0));
        assert_eq!(parse_groq_duration_ms("7.66s"), Some(7_660.0));
        assert_eq!(parse_groq_duration_ms(""), None);
        assert_eq!(parse_groq_duration_ms("soon"), None);

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-ratelimit-limit-requests", "100".parse().unwrap());
        headers.insert("x-ratelimit-remaining-requests", "40".parse().unwrap());
        let out = groq_usage_from_headers(&headers, 0);
        assert_eq!(out["quotas"]["Requests"]["used"], json!(60));
        assert_eq!(out["quotas"]["Requests"]["total"], json!(100));
        assert!(out["quotas"].get("Tokens").is_none());

        let none = groq_usage_from_headers(&reqwest::header::HeaderMap::new(), 0);
        assert_eq!(
            none["message"],
            json!("Groq connected. No rate-limit data reported for this key yet.")
        );
    }

    #[test]
    fn simple_bearer_targets_are_exact() {
        assert_eq!(
            simple_bearer_usage_target("deepseek").map(|(u, _, _)| u),
            Some("https://api.deepseek.com/user/balance")
        );
        assert_eq!(
            simple_bearer_usage_target("groq").map(|(u, _, _)| u),
            Some("https://api.groq.com/openai/v1/models")
        );
        assert_eq!(
            simple_bearer_usage_target("opencode-go").map(|(u, _, _)| u),
            Some("https://opencode.ai/inference/go/v1/usage")
        );
        assert_eq!(
            simple_bearer_usage_target("opencode-zen").map(|(u, _, _)| u),
            Some("https://opencode.ai/zen/v1/usage")
        );
        assert_eq!(
            simple_bearer_usage_target("synthetic").map(|(u, _, _)| u),
            Some("https://api.synthetic.new/v2/quotas")
        );
        assert_eq!(
            simple_bearer_usage_target("glm").map(|(u, _, _)| u),
            Some("https://api.z.ai/api/monitor/usage/quota/limit")
        );
        assert_eq!(
            simple_bearer_usage_target("glm-cn").map(|(u, _, _)| u),
            Some("https://open.bigmodel.cn/api/monitor/usage/quota/limit")
        );
        assert_eq!(
            simple_bearer_usage_target("kimi").map(|(u, _, _)| u),
            Some("https://api.kimi.com/coding/v1/usages")
        );
        assert_eq!(
            simple_bearer_usage_target("minimax").map(|(u, _, _)| u),
            Some("https://api.minimax.io/v1/api/openplatform/coding_plan/remains")
        );
        assert_eq!(
            simple_bearer_usage_target("minimax-cn").map(|(u, _, _)| u),
            Some("https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains")
        );
        assert_eq!(
            simple_bearer_usage_target("clinepass").map(|(u, _, _)| u),
            Some("https://api.cline.bot/api/v1/users/me/plan/usage-limits")
        );
        assert_eq!(
            simple_bearer_usage_target("commandcode").map(|(u, _, _)| u),
            Some("https://api.commandcode.ai/alpha/whoami?limits=1")
        );
        assert_eq!(
            simple_bearer_usage_target("codebuddy-cn").map(|(u, _, _)| u),
            Some("https://copilot.tencent.com/v2/billing/meter/get-user-resource")
        );
        assert_eq!(
            simple_bearer_usage_target("codebuddy-intl").map(|(u, _, _)| u),
            Some("https://copilot.tencent.com/v2/billing/meter/get-user-resource")
        );
        // Providers without a simple wired call have no oracle handler
        // in this set (they are special-cased or oracle-unimplemented).
        for p in ["openai", "claude", "codex", "iflow", "github", "cursor"] {
            assert!(
                simple_bearer_usage_target(p).is_none(),
                "{p} must not be wired"
            );
        }
    }

    #[test]
    fn usage_credential_sourcing_matches_oracle_handlers() {
        let oauth_only = json!({"accessToken": "tok", "apiKey": ""});
        // glm OAuth coding-plan key lives on accessToken.
        assert_eq!(
            resolve_usage_credential("glm", &oauth_only),
            Some(UsageCredential::ApiKey("tok".into()))
        );
        assert_eq!(
            resolve_usage_credential("glm-cn", &json!({"apiKey": "k", "accessToken": "t"})),
            Some(UsageCredential::ApiKey("k".into()))
        );
        // kimi/clinepass: apiKey wins, else OAuth accessToken variant.
        assert_eq!(
            resolve_usage_credential("kimi", &oauth_only),
            Some(UsageCredential::AccessToken("tok".into()))
        );
        assert_eq!(
            resolve_usage_credential("kimi", &json!({"apiKey": "k", "accessToken": "t"})),
            Some(UsageCredential::ApiKey("k".into()))
        );
        assert_eq!(
            resolve_usage_credential("clinepass", &oauth_only),
            Some(UsageCredential::AccessToken("tok".into()))
        );
        // codebuddy: accessToken first; qoder: apiKey first.
        assert_eq!(
            resolve_usage_credential("codebuddy-cn", &json!({"apiKey": "k", "accessToken": "t"})),
            Some(UsageCredential::ApiKey("t".into()))
        );
        assert_eq!(
            resolve_usage_credential("qoder", &json!({"apiKey": "pt-x", "accessToken": "t"})),
            Some(UsageCredential::ApiKey("pt-x".into()))
        );
        // apiKey-only providers do not fall back to accessToken.
        assert_eq!(resolve_usage_credential("deepseek", &oauth_only), None);
        assert_eq!(resolve_usage_credential("glm", &json!({})), None);
    }

    #[test]
    fn cline_access_token_workos_normalization() {
        assert_eq!(cline_access_token("workos:abc"), "workos:abc");
        assert_eq!(cline_access_token("WorkOS:abc"), "WorkOS:abc");
        assert_eq!(
            cline_access_token("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig"),
            "workos:eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig"
        );
        assert_eq!(cline_access_token(" plain-key "), "plain-key");
    }

    #[test]
    fn mimo_sha1_and_client_sign_vectors() {
        // FIPS 180-1 vectors.
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha1_digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1_digest(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        // clientSign = encodeURIComponent(base64(sha1("nonce=123&sec")))
        // — cross-checked against Node crypto.
        assert_eq!(
            mimo_client_sign("123", "sec"),
            "BAIxzFdclO9Lfvgul2UbTLVvV5Q%3D"
        );
        assert!(!mimo_client_sign("123", "").is_empty());
        assert_eq!(mimo_sid_for_region("cn"), "mimopc");
        assert_eq!(mimo_sid_for_region(""), "mimosgp");
        assert_eq!(mimo_sid_for_region("AMS"), "mimoams");
    }

    #[test]
    fn providers_distinct_sorted_and_node_named() {
        let mut node_map: HashMap<String, String> = HashMap::new();
        node_map.insert("openai-compat-x".to_string(), "My Node".to_string());
        let body = build_providers_list(
            &["anthropic".to_string(), "openai-compat-x".to_string()],
            &node_map,
        );
        let providers = body["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0]["id"], json!("anthropic"));
        assert_eq!(providers[1]["name"], json!("My Node"));
    }

    #[test]
    fn request_details_includes_legacy_table_rows_and_redacts() {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().expect("store");
        // Use record_request_detail (public API) then read via compat readers.
        let detail = json!({"timestamp":"2026-12-11T00:00:00.000Z","provider":"openai","model":"gpt-5","connectionId":"conn1","status":"ok","request":{"messages":[{"role":"user","content":"secret"}]},"response":{"ok":true}});
        record_request_detail(&store, &detail).expect("record");
        let mut rows = store.kv_get_all("usageDetails").expect("rows");
        rows.extend(store.kv_get_all("requestDetails").expect("rd"));
        let q = RequestDetailsQuery {
            page: Some("1".into()),
            page_size: Some("20".into()),
            provider: None,
            model: None,
            connection_id: None,
            account_id: None,
            api_key_id: None,
            status: None,
            start_date: None,
            end_date: None,
        };
        let body = build_request_details(&rows, &q);
        let details = body["details"].as_array().expect("details");
        // One recorded request = one row, even though it exists as
        // both a kv row and a requestDetails mirror.
        assert_eq!(details.len(), 1, "details: {details:?}");
        assert_eq!(details[0]["provider"], "openai");
        assert_eq!(details[0]["request"]["redacted"], true);
        // Flat token fields surface in the nested shape the UI reads.
        assert_eq!(details[0]["tokens"]["prompt_tokens"], json!(0.0));
    }

    #[test]
    fn grok_plan_from_access_token_decodes_tier() {
        // {"tier":1} => eyJ0aWVyIjoxfQ, {"tier":0} => eyJ0aWVyIjowfQ
        assert_eq!(
            grok_plan_from_access_token("hdr.eyJ0aWVyIjoxfQ.sig"),
            "SuperGrok"
        );
        assert_eq!(
            grok_plan_from_access_token("hdr.eyJ0aWVyIjowfQ.sig"),
            "Free"
        );
        assert_eq!(grok_plan_from_access_token("not-a-jwt"), "");
    }

    #[test]
    fn antigravity_reconcile_weekly_caps_exhausted_family_session() {
        let mut quotas = serde_json::Map::new();
        quotas.insert("gemini-3-flash".into(), json!({"used":1000,"total":1000,"remainingPercentage":0,"resetAt":"2026-12-12T00:00:00Z"}));
        quotas.insert("gemini_session".into(), json!({"used":10,"total":100,"remainingPercentage":90,"resetAt":"2026-12-11T00:00:00Z"}));
        antigravity_reconcile_weekly(&mut quotas);
        assert_eq!(quotas["gemini_session"]["remainingPercentage"], json!(0));
        assert_eq!(quotas["gemini_session"]["used"], json!(100));
        assert_eq!(
            quotas["gemini_session"]["resetAt"],
            json!("2026-12-12T00:00:00Z")
        );
    }

    #[test]
    fn next_monthly_reset_from_signup_matches_oracle() {
        // signup 2026-01-15, now 2026-12-11 -> next reset 2026-12-15
        assert_eq!(
            next_monthly_reset_from_signup("2026-01-15T10:30:00Z", "2026-12-11T00:00:00Z"),
            Some("2026-12-15T10:30:00Z".to_string())
        );
        // clamp day in shorter month
        assert_eq!(
            next_monthly_reset_from_signup("2026-01-31T00:00:00Z", "2026-02-01T00:00:00Z"),
            Some("2026-02-28T00:00:00Z".to_string())
        );
        assert_eq!(
            next_monthly_reset_from_signup("invalid", "2026-12-11T00:00:00Z"),
            None
        );
    }

    #[test]
    fn antigravity_free_tier_skips_per_model_quotas() {
        let data = serde_json::json!({
            "models": {
                "gemini-4-carbon-high": {"quotaInfo": {"remainingFraction": 0.25, "resetTime": "2026-12-11T10:00:00Z"}, "displayName": "Carbon High"},
                "internal-nope": {"isInternal": true, "quotaInfo": {"remainingFraction": 1.0}},
                "unknown-model": {"quotaInfo": {"remainingFraction": 0.5}}
            }
        });
        let out = parse_antigravity_usage_response(&data, "Free", false);
        assert_eq!(out.get("plan").and_then(|v| v.as_str()), Some("Free"));
        assert_eq!(
            out.get("quotas")
                .and_then(|v| v.as_object())
                .map(|m| m.len()),
            Some(0)
        );

        let paid = parse_antigravity_usage_response(&data, "Pro", true);
        let q = paid.get("quotas").and_then(|v| v.as_object()).unwrap();
        assert!(q.contains_key("gemini-4-carbon-high"));
        assert!(!q.contains_key("internal-nope"));
        assert!(!q.contains_key("unknown-model"));
    }

    #[test]
    fn codex_account_id_prefers_workspace_then_account_then_chatgpt() {
        let conn = json!({"providerSpecificData":{"chatgptAccountId":"c1","accountId":"a1","workspaceId":"w1"}});
        assert_eq!(codex_account_id(&conn).as_deref(), Some("w1"));
        let conn = json!({"providerSpecificData":{"chatgptAccountId":"c1","accountId":"a1"}});
        assert_eq!(codex_account_id(&conn).as_deref(), Some("a1"));
        let conn = json!({"providerSpecificData":{"chatgptAccountId":"c1"}});
        assert_eq!(codex_account_id(&conn).as_deref(), Some("c1"));
        let conn = json!({"providerSpecificData":{}});
        assert_eq!(codex_account_id(&conn), None);
    }
    #[test]
    fn codex_usage_parse_review_spark_and_limit_reached() {
        let data = json!({
            "plan_type": "plus",
            "rate_limit_reset_credits": {"available_count": 2},
            "rate_limits_by_limit_id": {
                "codex": {"rate_limit": {"limit_reached": true, "primary_window": {"used_percent": 10, "reset_at": 1767225600}, "secondary_window": {"used_percent": 20, "reset_at": 1767225600}}},
                "code_review": {"rate_limit": {"limit_reached": true, "primary_window": {"used_percent": 30, "reset_at": 1767225600}}}
            },
            "additional_rate_limits": [{"id": "gpt-5.3-codex-spark", "rate_limit": {"primary_window": {"used_percent": 40, "reset_at": 1767225600}}}]
        });
        let out = parse_codex_usage_response(&data);
        assert_eq!(out["limitReached"], json!(true));
        assert_eq!(out["reviewLimitReached"], json!(true));
        assert_eq!(out["resetCredits"]["availableCount"], json!(2));
        assert!(out["quotas"].get("session").is_some());
        assert!(out["quotas"].get("review_session").is_some());
        assert!(out["quotas"].get("spark_session").is_some());
    }

    #[test]
    fn claude_usage_parse_includes_reset_credits_block() {
        let data = json!({
            "five_hour": {"utilization": 10, "resets_at": "2026-12-11T00:00:00.000Z"},
            "cedar_ember": {"eligible": true, "next_grant_id": "g1", "grants": [{"id": "g1", "resets_left": 1, "resets_total": 1, "ends_at": "2027-01-01T00:00:00.000Z", "clears": ["five_hour"]}]}
        });
        let out = parse_claude_usage_response(&data);
        assert_eq!(out["plan"], json!("Claude Code"));
        let rc = &out["resetCredits"];
        assert!(
            rc.get("nextGrantId").is_some()
                || rc
                    .as_object()
                    .map(|o| o.contains_key("next_grant_id"))
                    .unwrap_or(false)
        );
        assert!(out["quotas"].get("session (5h)").is_some());
    }

    #[test]
    fn claude_usage_cache_helpers_roundtrip() {
        let token = "test-token-xyz-1";
        let now = 1_700_000_000_000i64;
        let val = json!({"plan":"Claude Code","quotas":{"session (5h)":{"used":0}}});
        if let Ok(mut m) = claude_usage_cache().lock() {
            m.insert(
                token.to_string(),
                (val.clone(), now + CLAUDE_USAGE_CACHE_TTL_MS),
            );
            assert_eq!(m.get(token).map(|(v, _)| v.clone()).unwrap(), val);
            m.remove(token);
            assert!(m.get(token).is_none());
        }
        if let Ok(mut m) = claude_oauth_cooldown().lock() {
            m.insert(token.to_string(), now + CLAUDE_OAUTH_429_COOLDOWN_MS);
            assert!(m.get(token).copied().unwrap_or(0) > now);
            m.remove(token);
        }
    }

    #[test]
    fn usage_log_lines_match_oracle_shape() {
        let mut conn_map = HashMap::new();
        conn_map.insert("conn1".to_string(), "MyAccount".to_string());
        let rows = vec![(
            "k".to_string(),
            json!({"timestamp":"2026-12-11T10:30:45.000Z","provider":"openai","model":"gpt-5","connectionId":"conn1","promptTokens":12,"completionTokens":34,"status":"ok"}),
        )];
        let lines = build_usage_log_lines(&rows, &conn_map);
        assert_eq!(lines.len(), 1);
        let line = lines[0].as_str().unwrap();
        assert!(line.contains(" | gpt-5 | OPENAI | MyAccount | 12 | 34 | ok"));
        assert!(line.ends_with("ok"));
    }

    #[test]
    fn request_details_filters_account_id() {
        let rows = vec![
            (
                "a".to_string(),
                json!({"id":"1","timestamp":"2026-12-11T00:00:00Z","provider":"openai","model":"m","connectionId":"c1","status":"ok"}),
            ),
            (
                "b".to_string(),
                json!({"id":"2","timestamp":"2026-12-10T00:00:00Z","provider":"openai","model":"m","connectionId":"c2","status":"ok"}),
            ),
        ];
        let q = RequestDetailsQuery {
            page: Some("1".into()),
            page_size: Some("20".into()),
            provider: None,
            model: None,
            connection_id: None,
            account_id: Some("c2".into()),
            api_key_id: None,
            status: None,
            start_date: None,
            end_date: None,
        };
        let body = build_request_details(&rows, &q);
        let details = body["details"].as_array().unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0]["connectionId"], "c2");
    }

    #[test]
    fn recent_requests_dedupes_zero_token_rows() {
        let rows = vec![
            (
                "a".to_string(),
                json!({"timestamp":"2026-12-11T10:30:10.000Z","provider":"openai","model":"m","promptTokens":10,"completionTokens":5,"cachedTokens":2,"status":"ok"}),
            ),
            (
                "b".to_string(),
                json!({"timestamp":"2026-12-11T10:30:45.000Z","provider":"openai","model":"m","promptTokens":10,"completionTokens":5,"cachedTokens":2,"status":"ok"}),
            ),
            (
                "c".to_string(),
                json!({"timestamp":"2026-12-11T10:31:00.000Z","provider":"openai","model":"m","promptTokens":0,"completionTokens":0,"status":"ok"}),
            ),
        ];
        let body = build_stats_body(&rows, 1_700_000_100_000);
        let recent = body["recentRequests"].as_array().unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0]["cachedTokens"], json!(2));
    }

    #[test]
    fn stats_counters_aggregate_across_rows() {
        // Rows deliberately out of timestamp order; aggregation must
        // still sum every dimension and keep first-seen (earliest)
        // `lastUsed` extra, matching the pre-optimization behavior.
        let rows = vec![
            (
                "b".to_string(),
                json!({"timestamp":"2026-12-11T10:31:00.000Z","provider":"openai","model":"m","connectionId":"c1","endpoint":"/v1/chat/completions","promptTokens":10,"completionTokens":5,"cachedTokens":2,"cost":0.5}),
            ),
            (
                "a".to_string(),
                json!({"timestamp":"2026-12-11T10:30:00.000Z","provider":"openai","model":"m","connectionId":"c1","endpoint":"/v1/chat/completions","promptTokens":1,"completionTokens":2,"cachedTokens":3,"cost":0.25}),
            ),
            (
                "c".to_string(),
                json!({"timestamp":"2026-12-11T10:32:00.000Z","provider":"anthropic","model":"n","promptTokens":4,"completionTokens":1,"cachedTokens":0,"cost":1}),
            ),
        ];
        let body = build_stats_body(&rows, 1_700_000_100_000);
        assert_eq!(body["totalRequests"], json!(3));
        assert_eq!(body["totalPromptTokens"], json!(15));
        assert_eq!(body["totalCost"], json!(1.75));
        let by_provider = &body["byProvider"]["openai"];
        assert_eq!(by_provider["requests"], json!(2));
        assert_eq!(by_provider["promptTokens"], json!(11));
        assert_eq!(by_provider["cost"], json!(0.75));
        let by_model = &body["byModel"]["m (openai)"];
        assert_eq!(by_model["requests"], json!(2));
        assert_eq!(by_model["rawModel"], json!("m"));
        assert_eq!(by_model["lastUsed"], json!("2026-12-11T10:30:00.000Z"));
        assert_eq!(body["byAccount"]["m (openai)"]["connectionId"], json!("c1"));
        assert_eq!(
            body["byEndpoint"]["/v1/chat/completions"]["requests"],
            json!(2)
        );
        // Borrowed-filter path (period=all) aggregates identically.
        let refs = filtered_rows(&rows, "all");
        assert_eq!(build_stats_body_refs(&refs, 1_700_000_100_000), body);
    }
}
