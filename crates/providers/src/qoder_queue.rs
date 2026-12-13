#![forbid(unsafe_code)]

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::LazyLock;

static RE_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+(?:\.\d+)?$").unwrap());

const QODER_QUEUE_CODE: &str = "10605";
const DEFAULT_RETRY_MS: f64 = 30_000.0;
const MIN_RETRY_MS: f64 = 15_000.0;
const MAX_RETRY_MS: f64 = 60_000.0;
const STATUS_HINT_FLOOR_MS: f64 = 30_000.0;
const NESTED_KEYS: [&str; 7] = [
    "error", "data", "body", "message", "cause", "result", "payload",
];

// ---- JS-semantics helpers (plain JSON only) --------------------------------

/// JS truthiness for plain JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `v !== null && typeof v === "object" && !Array.isArray(v)`.
fn is_plain_object(v: &Value) -> bool {
    matches!(v, Value::Object(_))
}

/// `obj[key]` member access.
fn get<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `toNumber(v)` — finite number or numeric string, else `None`
/// (JS `undefined`).
fn to_number(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    match v {
        Value::Number(n) => {
            let f = n.as_f64()?;
            if f.is_finite() { Some(f) } else { None }
        }
        Value::String(s) => {
            let t = s.trim();
            if RE_NUM.is_match(t) {
                t.parse::<f64>().ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `toString(v)` — non-blank string trimmed, else `None`.
fn to_js_string(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        _ => None,
    }
}

/// `toBool(v)` — strict booleans and exact `"true"`/`"false"` strings.
fn to_bool(v: Option<&Value>) -> Option<bool> {
    match v {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) if s == "true" => Some(true),
        Some(Value::String(s)) if s == "false" => Some(false),
        _ => None,
    }
}

/// `tryParse(value)` — JSON.parse of strings starting with `{` or `[`
/// that yield an object or array.
fn try_parse(value: &Value) -> Option<Value> {
    let s = match value {
        Value::String(s) => s,
        _ => return None,
    };
    let t = s.trim();
    if t.is_empty() || !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let parsed: Value = serde_json::from_str(t).ok()?;
    if is_plain_object(&parsed) || matches!(parsed, Value::Array(_)) {
        Some(parsed)
    } else {
        None
    }
}

/// `walkObjects(root)` — BFS over nested objects and JSON-encoded
/// strings. Wire inputs are trees (no shared refs/cycles), so identity
/// dedup of objects is unnecessary; string dedup is kept for parity of
/// work done.
fn walk_objects(root: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen_strings: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<Value> = VecDeque::from([root.clone()]);
    while let Some(node) = queue.pop_front() {
        if is_plain_object(&node) {
            out.push(node.clone());
            if let Value::Object(m) = &node {
                for key in NESTED_KEYS {
                    let v = m.get(key);
                    match v {
                        Some(v) if is_plain_object(v) || matches!(v, Value::Array(_)) => {
                            queue.push_back(v.clone());
                        }
                        Some(Value::String(s)) => {
                            if seen_strings.insert(s.clone())
                                && let Some(parsed) = try_parse(&Value::String(s.clone()))
                            {
                                queue.push_back(parsed);
                            }
                        }
                        _ => {}
                    }
                }
            }
        } else if let Value::Array(items) = &node {
            for item in items {
                if is_plain_object(item) || matches!(item, Value::Array(_)) {
                    queue.push_back(item.clone());
                }
            }
        }
    }
    out
}

// ---- public types -------------------------------------------------------------

/// The queue-info object produced by [`parse_qoder_queue_info`] —
/// every field `Option` (JS `undefined` → `None`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct QoderQueueInfo {
    pub code: Option<String>,
    pub sub_code: Option<String>,
    pub is_queued: Option<bool>,
    pub model_key: Option<String>,
    pub queue_type: Option<String>,
    pub queue_count: Option<f64>,
    pub service_available: Option<bool>,
    pub retry_after_seconds: Option<f64>,
    pub wait_time: Option<f64>,
}

impl QoderQueueInfo {
    /// The JS-shaped result object — all nine keys always present;
    /// `None` fields emit `null` (JS emitted `undefined`, which the
    /// typed domain cannot express).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("code".into(), opt_str(&self.code));
        m.insert("subCode".into(), opt_str(&self.sub_code));
        m.insert("isQueued".into(), opt_bool(&self.is_queued));
        m.insert("modelKey".into(), opt_str(&self.model_key));
        m.insert("queueType".into(), opt_str(&self.queue_type));
        m.insert("queueCount".into(), opt_num(&self.queue_count));
        m.insert("serviceAvailable".into(), opt_bool(&self.service_available));
        m.insert(
            "retryAfterSeconds".into(),
            opt_num(&self.retry_after_seconds),
        );
        m.insert("waitTime".into(), opt_num(&self.wait_time));
        Value::Object(m)
    }
}

fn opt_str(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| Value::String(s.clone()))
}

fn opt_bool(v: &Option<bool>) -> Value {
    v.map_or(Value::Null, Value::Bool)
}

fn opt_num(v: &Option<f64>) -> Value {
    v.map_or(Value::Null, |n| {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    })
}

/// The status object produced by [`parse_qoder_queue_status`].
#[derive(Debug, Clone, PartialEq)]
pub struct QoderQueueStatus {
    pub is_queued: bool,
    pub service_available: Option<bool>,
    pub model_key: Option<String>,
    pub queue_type: Option<String>,
    pub queue_count: Option<f64>,
    pub retry_after_seconds: Option<f64>,
    pub wait_time: Option<f64>,
}

impl QoderQueueStatus {
    /// The JS-shaped result object (`isQueued` always present).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("isQueued".into(), Value::Bool(self.is_queued));
        m.insert("serviceAvailable".into(), opt_bool(&self.service_available));
        m.insert("modelKey".into(), opt_str(&self.model_key));
        m.insert("queueType".into(), opt_str(&self.queue_type));
        m.insert("queueCount".into(), opt_num(&self.queue_count));
        m.insert(
            "retryAfterSeconds".into(),
            opt_num(&self.retry_after_seconds),
        );
        m.insert("waitTime".into(), opt_num(&self.wait_time));
        Value::Object(m)
    }
}

// ---- exports ------------------------------------------------------------------

/// `parseQoderQueueInfo(input)` — `Some(QoderQueueInfo)` when the
/// queued predicate holds, `None` otherwise (JS `null`).
pub fn parse_qoder_queue_info(input: &Value) -> Option<QoderQueueInfo> {
    let root = match input {
        Value::String(_) => try_parse(input),
        _ => Some(input.clone()),
    };
    let root = root.filter(js_truthy)?;

    let objects = walk_objects(&root);
    // info slots: first non-undefined value wins.
    let mut code: Option<String> = None;
    let mut sub_code: Option<String> = None;
    let mut is_queued: Option<bool> = None;
    let mut model_key: Option<String> = None;
    let mut queue_type: Option<String> = None;
    let mut queue_count: Option<f64> = None;
    let mut service_available: Option<bool> = None;
    let mut retry_after: Option<f64> = None;
    let mut wait_time: Option<f64> = None;

    for obj in &objects {
        if code.is_none() {
            code = to_js_string(get(obj, "code"));
        }
        if sub_code.is_none() {
            sub_code = to_js_string(get(obj, "subCode"));
        }
        if is_queued.is_none() {
            is_queued = to_bool(get(obj, "isQueued"));
        }
        if model_key.is_none() {
            model_key = to_js_string(get(obj, "modelKey"));
        }
        if queue_type.is_none() {
            queue_type = to_js_string(get(obj, "queueType"));
        }
        if queue_count.is_none() {
            queue_count = to_number(get(obj, "queueCount"));
        }
        if service_available.is_none() {
            service_available = to_bool(get(obj, "serviceAvailable"));
        }
        if retry_after.is_none() {
            retry_after = to_number(get(obj, "retryAfterSeconds"));
        }
        if wait_time.is_none() {
            wait_time = to_number(get(obj, "waitTime"));
        }
    }

    // `info.isQueued === true || info.serviceAvailable === false ||
    //  info.subCode === "RESOURCE_LIMIT" || info.code === "10605"`
    let queued = is_queued == Some(true)
        || service_available == Some(false)
        || sub_code.as_deref() == Some("RESOURCE_LIMIT")
        || code.as_deref() == Some(QODER_QUEUE_CODE);
    if !queued {
        return None;
    }

    Some(QoderQueueInfo {
        code,
        sub_code,
        is_queued,
        model_key,
        queue_type,
        queue_count,
        service_available,
        retry_after_seconds: retry_after,
        wait_time,
    })
}

/// `isQoderQueuedBody(input)` — `parseQoderQueueInfo(input) != null`.
pub fn is_qoder_queued_body(input: &Value) -> bool {
    parse_qoder_queue_info(input).is_some()
}

/// `computeQoderQueueDelayMs(info, { fromStatus })`.
///
/// `info` supplies the `retryAfterSeconds`/`waitTime` hints (already
/// `toNumber`-coerced `Option<f64>` — see [`QoderQueueInfo`]);
/// `from_status` is the destructured `fromStatus` flag.
///
/// `(hint ?? 30_000) * 1000`… precisely: `hint_ms = hint.unwrap_or(30_000)`,
/// floored at 30_000 when `from_status`, clamped to [15_000, 60_000].
pub fn compute_qoder_queue_delay_ms(
    retry_after_seconds: Option<f64>,
    wait_time: Option<f64>,
    from_status: bool,
) -> f64 {
    // `info?.retryAfterSeconds ?? info?.waitTime` through toNumber.
    let hint = retry_after_seconds.or(wait_time);
    let mut ms = match hint {
        Some(h) => h * 1000.0,
        None => DEFAULT_RETRY_MS,
    };
    if from_status {
        ms = ms.max(STATUS_HINT_FLOOR_MS);
    }
    ms.clamp(MIN_RETRY_MS, MAX_RETRY_MS)
}

/// `parseQoderQueueStatus(input)` — `Some(QoderQueueStatus)` when the
/// root object carries a strict-boolean `isQueued`, else `None`.
pub fn parse_qoder_queue_status(input: &Value) -> Option<QoderQueueStatus> {
    let root = match input {
        Value::String(_) => try_parse(input),
        _ => Some(input.clone()),
    };
    let root = root?;
    if !is_plain_object(&root) {
        return None;
    }
    let is_queued = to_bool(get(&root, "isQueued"))?;
    Some(QoderQueueStatus {
        is_queued,
        service_available: to_bool(get(&root, "serviceAvailable")),
        model_key: to_js_string(get(&root, "modelKey")),
        queue_type: to_js_string(get(&root, "queueType")),
        queue_count: to_number(get(&root, "queueCount")),
        retry_after_seconds: to_number(get(&root, "retryAfterSeconds")),
        wait_time: to_number(get(&root, "waitTime")),
    })
}

// ---- ported engine section ----

static RE_NUM_ENGINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+(?:\.\d+)?$").unwrap());

const QODER_QUEUE_CODE_ENGINE: &str = "10605";
const DEFAULT_RETRY_MS_ENGINE: f64 = 30_000.0;
const MIN_RETRY_MS_ENGINE: f64 = 15_000.0;
const MAX_RETRY_MS_ENGINE: f64 = 60_000.0;
const STATUS_HINT_FLOOR_MS_ENGINE: f64 = 30_000.0;
const NESTED_KEYS_ENGINE: [&str; 7] = [
    "error", "data", "body", "message", "cause", "result", "payload",
];

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn undef() -> Value {
    js_values::js::undefined()
}

/// `v !== null && typeof v === "object" && !Array.isArray(v)` — the
/// `{$undefined}` marker is `undefined` in JS, not an object.
fn is_plain_object_value(v: &Value) -> bool {
    matches!(v, Value::Object(_)) && !is_undef(v)
}

/// `obj[key]` member access.
fn get_value<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `toNumber(v)` — finite number or numeric string, else undefined.
fn to_number_value(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    if is_undef(v) {
        return None;
    }
    match v {
        Value::Number(_) => {
            let n = js_values::js::as_number(v)?;
            if n.is_finite() { Some(n) } else { None }
        }
        Value::String(s) => {
            let t = s.trim();
            if RE_NUM_ENGINE.is_match(t) {
                t.parse::<f64>().ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `toString(v)` — non-blank string trimmed, else undefined.
fn to_js_string_value(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        _ => None,
    }
}

/// `toBool(v)` — strict booleans and exact "true"/"false" strings.
fn to_bool_value(v: Option<&Value>) -> Option<bool> {
    match v {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) if s == "true" => Some(true),
        Some(Value::String(s)) if s == "false" => Some(false),
        _ => None,
    }
}

/// `tryParse(value)` — JSON.parse of strings starting with { or [ that yield
/// an object or array.
fn try_parse_value(value: &Value) -> Option<Value> {
    let s = match value {
        Value::String(s) => s,
        _ => return None,
    };
    let t = s.trim();
    if t.is_empty() || !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let parsed: Value = serde_json::from_str(t).ok()?;
    if is_plain_object_value(&parsed) || matches!(parsed, Value::Array(_)) {
        Some(parsed)
    } else {
        None
    }
}

/// `walkObjects(root)` — BFS over nested objects and JSON-encoded strings.
/// Wire inputs are trees (no shared refs/cycles), so identity dedup of
/// objects is unnecessary; string dedup is kept for parity of work done.
fn walk_objects_value(root: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen_strings: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<Value> = VecDeque::from([root.clone()]);
    while let Some(node) = queue.pop_front() {
        if is_plain_object_value(&node) {
            out.push(node.clone());
            if let Value::Object(m) = &node {
                for key in NESTED_KEYS_ENGINE {
                    let v = m.get(key);
                    match v {
                        Some(v) if is_plain_object_value(v) || matches!(v, Value::Array(_)) => {
                            queue.push_back(v.clone());
                        }
                        Some(Value::String(s)) => {
                            if seen_strings.insert(s.clone())
                                && let Some(parsed) = try_parse_value(&Value::String(s.clone()))
                            {
                                queue.push_back(parsed);
                            }
                        }
                        _ => {}
                    }
                }
            }
        } else if let Value::Array(items) = &node {
            for item in items {
                if is_plain_object_value(item) || matches!(item, Value::Array(_)) {
                    queue.push_back(item.clone());
                }
            }
        }
    }
    out
}

fn info_field(out: &mut Map<String, Value>, key: &str, v: Option<Value>) {
    out.insert(key.to_string(), v.unwrap_or_else(undef));
}

/// Port of `parseQoderQueueInfo` (`open-sse/shared/qoder/queue.js:118`).
pub fn parse_qoder_queue_info_value(input: Value) -> Result<Value, String> {
    let root = match &input {
        Value::String(_) => try_parse_value(&input),
        _ => Some(input.clone()),
    };
    let Some(root) = root.filter(js_truthy) else {
        return Ok(Value::Null);
    };

    let objects = walk_objects_value(&root);
    // info slots: undefined until first non-undefined value wins.
    let mut code: Option<Value> = None;
    let mut sub_code: Option<Value> = None;
    let mut is_queued: Option<Value> = None;
    let mut model_key: Option<Value> = None;
    let mut queue_type: Option<Value> = None;
    let mut queue_count: Option<Value> = None;
    let mut service_available: Option<Value> = None;
    let mut retry_after: Option<Value> = None;
    let mut wait_time: Option<Value> = None;

    for obj in &objects {
        if code.is_none() {
            code = to_js_string_value(get_value(obj, "code")).map(Value::String);
        }
        if sub_code.is_none() {
            sub_code = to_js_string_value(get_value(obj, "subCode")).map(Value::String);
        }
        if is_queued.is_none() {
            is_queued = to_bool_value(get_value(obj, "isQueued")).map(Value::Bool);
        }
        if model_key.is_none() {
            model_key = to_js_string_value(get_value(obj, "modelKey")).map(Value::String);
        }
        if queue_type.is_none() {
            queue_type = to_js_string_value(get_value(obj, "queueType")).map(Value::String);
        }
        if queue_count.is_none() {
            queue_count = to_number_value(get_value(obj, "queueCount")).map(js_values::js::number);
        }
        if service_available.is_none() {
            service_available = to_bool_value(get_value(obj, "serviceAvailable")).map(Value::Bool);
        }
        if retry_after.is_none() {
            retry_after =
                to_number_value(get_value(obj, "retryAfterSeconds")).map(js_values::js::number);
        }
        if wait_time.is_none() {
            wait_time = to_number_value(get_value(obj, "waitTime")).map(js_values::js::number);
        }
    }

    // `info.isQueued === true || info.serviceAvailable === false ||
    //  info.subCode === "RESOURCE_LIMIT" || info.code === "10605"`
    let queued = is_queued.as_ref() == Some(&Value::Bool(true))
        || service_available.as_ref() == Some(&Value::Bool(false))
        || sub_code.as_ref().and_then(|v| v.as_str()) == Some("RESOURCE_LIMIT")
        || code.as_ref().and_then(|v| v.as_str()) == Some(QODER_QUEUE_CODE_ENGINE);
    if !queued {
        return Ok(Value::Null);
    }

    let mut out = Map::new();
    info_field(&mut out, "code", code);
    info_field(&mut out, "subCode", sub_code);
    info_field(&mut out, "isQueued", is_queued);
    info_field(&mut out, "modelKey", model_key);
    info_field(&mut out, "queueType", queue_type);
    info_field(&mut out, "queueCount", queue_count);
    info_field(&mut out, "serviceAvailable", service_available);
    info_field(&mut out, "retryAfterSeconds", retry_after);
    info_field(&mut out, "waitTime", wait_time);
    Ok(Value::Object(out))
}

/// Port of `isQoderQueuedBody` (`open-sse/shared/qoder/queue.js:161`).
pub fn is_qoder_queued_body_value(input: Value) -> Result<Value, String> {
    let info = parse_qoder_queue_info_value(input)?;
    Ok(Value::Bool(!info.is_null()))
}

/// Port of `computeQoderQueueDelayMs` (`open-sse/shared/qoder/queue.js:179`).
pub fn compute_qoder_queue_delay_ms_value(info: Value, arg1: Value) -> Result<Value, String> {
    // `{ fromStatus = false } = {}` — undefined → {}, null → TypeError,
    // primitives destructure to undefined props.
    let options = if is_undef(&arg1) {
        Value::Object(Map::new())
    } else {
        arg1
    };
    if options.is_null() {
        return Err(
            "Cannot destructure property 'fromStatus' of 'null' as it is null.".to_string(),
        );
    }
    let from_status = get_value(&options, "fromStatus").is_some_and(js_truthy);
    // `info?.retryAfterSeconds ?? info?.waitTime` passed through toNumber each.
    let hint = to_number_value(get_value(&info, "retryAfterSeconds"))
        .or_else(|| to_number_value(get_value(&info, "waitTime")));
    let mut ms = match hint {
        Some(h) => h * 1000.0,
        None => DEFAULT_RETRY_MS_ENGINE,
    };
    if from_status {
        ms = ms.max(STATUS_HINT_FLOOR_MS_ENGINE);
    }
    let out = ms.clamp(MIN_RETRY_MS_ENGINE, MAX_RETRY_MS_ENGINE);
    Ok(js_values::js::number(out))
}

/// Port of `parseQoderQueueStatus` (`open-sse/shared/qoder/queue.js:210`).
pub fn parse_qoder_queue_status_value(input: Value) -> Result<Value, String> {
    let root = match &input {
        Value::String(_) => try_parse_value(&input),
        _ => Some(input.clone()),
    };
    let Some(root) = root else {
        return Ok(Value::Null);
    };
    if !is_plain_object_value(&root) {
        return Ok(Value::Null);
    }
    let is_queued = to_bool_value(get_value(&root, "isQueued"));
    let Some(is_queued) = is_queued else {
        return Ok(Value::Null);
    };
    let mut out = Map::new();
    out.insert("isQueued".into(), Value::Bool(is_queued));
    info_field(
        &mut out,
        "serviceAvailable",
        to_bool_value(get_value(&root, "serviceAvailable")).map(Value::Bool),
    );
    info_field(
        &mut out,
        "modelKey",
        to_js_string_value(get_value(&root, "modelKey")).map(Value::String),
    );
    info_field(
        &mut out,
        "queueType",
        to_js_string_value(get_value(&root, "queueType")).map(Value::String),
    );
    info_field(
        &mut out,
        "queueCount",
        to_number_value(get_value(&root, "queueCount")).map(js_values::js::number),
    );
    info_field(
        &mut out,
        "retryAfterSeconds",
        to_number_value(get_value(&root, "retryAfterSeconds")).map(js_values::js::number),
    );
    info_field(
        &mut out,
        "waitTime",
        to_number_value(get_value(&root, "waitTime")).map(js_values::js::number),
    );
    Ok(Value::Object(out))
}
