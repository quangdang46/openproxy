#![forbid(unsafe_code)]

use serde_json::Value;

/// `applyKiroSessionReplay(props)` — see module docs.
///
/// `props` is the single destructured argument; `null` reproduces
/// the JS destructure TypeError, any other non-object behaves like
/// `{}` (JS default).
pub fn apply_kiro_session_replay(props: &Value) -> Result<Value, String> {
    apply_kiro_session_replay_value(props.clone())
}

/// `clearKiroSessionReplayStore()` — JS returns `undefined`; the
/// typed API returns `()`.
pub fn clear_kiro_session_replay_store() {
    let _ = clear_kiro_session_replay_store_value();
}

//
// (GOAL.md directive 4). Pure-Rust consumers (other crates' `port` modules)
// that also avoids the shared `rustAnythingWireInit` export collision when
// several crates are compiled into one cdylib.

// ---- ported engine section ----
use serde_json::Map;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

const MAX_SESSION_STARTS: usize = 5000;
const SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Object(_) => !is_undef(v),
        Value::Array(_) => true,
    }
}

/// JS `===` for the values that can cross the wire: primitives by value,
/// objects/arrays never equal (identity can't survive serialization).
fn js_strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(_), Value::Object(_)) if is_undef(a) && is_undef(b) => true,
        _ => false,
    }
}

fn js_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                js_values::js::number_to_string(f)
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$bytes").is_some() {
                "[object Uint8Array]".to_string()
            } else if marker(v, "$map").is_some() {
                "[object Map]".to_string()
            } else if marker(v, "$set").is_some() {
                "[object Set]".to_string()
            } else if marker(v, "$undefined").is_some() {
                "undefined".to_string()
            } else if marker(v, "$date").is_some() {
                "[object Date]".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------- clone(): JSON.parse(JSON.stringify(value)) ----------

/// `JSON.stringify` semantics on a wire value: `undefined`/functions drop out
/// of objects and become `null` in arrays; bigint throws.
fn json_roundtrip(v: &Value) -> Result<Value, String> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Bool(b) => Ok(Value::Bool(*b)),
        Value::Number(n) => Ok(Value::Number(n.clone())),
        Value::String(s) => Ok(Value::String(s.clone())),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for x in items {
                out.push(if is_undef(x) {
                    Value::Null
                } else {
                    json_roundtrip(x)?
                });
            }
            Ok(Value::Array(out))
        }
        Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                // $num: NaN/±Infinity → null, -0 → 0, finite → number
                return Ok(if f.is_nan() || f.is_infinite() {
                    Value::Null
                } else if f == 0.0 {
                    Value::from(0)
                } else {
                    let s = js_values::js::number_to_string(f);
                    serde_json::from_str(&s).unwrap_or(Value::Null)
                });
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(Value::String(String::from_utf16_lossy(&units)));
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                // Date.prototype.toJSON → toISOString; Invalid Date → null
                return Ok(if d == "Invalid" {
                    Value::Null
                } else {
                    Value::String(d.to_string())
                });
            }
            if let Some(b) = marker(v, "$bytes").and_then(|b| b.as_array()) {
                // Uint8Array → {"0": b0, "1": b1, ...}
                let mut o = Map::new();
                for (i, n) in b.iter().enumerate() {
                    o.insert(i.to_string(), n.clone());
                }
                return Ok(Value::Object(o));
            }
            if let Some(buf) = marker(v, "$buffer").and_then(|b| b.as_array()) {
                // Buffer → {"type":"Buffer","data":[...]}
                let mut o = Map::new();
                o.insert("type".into(), Value::String("Buffer".into()));
                o.insert(
                    "data".into(),
                    Value::Array(
                        buf.iter()
                            .map(json_roundtrip)
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                );
                return Ok(Value::Object(o));
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                // Map/Set have no own enumerable props → {}
                return Ok(Value::Object(Map::new()));
            }
            // plain object: drop undefined-valued keys
            let mut o = Map::new();
            if let Some(obj) = v.as_object() {
                for (k, x) in obj {
                    if is_undef(x) {
                        continue;
                    }
                    o.insert(k.clone(), json_roundtrip(x)?);
                }
            }
            Ok(Value::Object(o))
        }
    }
}

/// `clone(value)` — null/undefined pass through untouched.
fn clone_value(v: &Value) -> Result<Value, String> {
    if matches!(v, Value::Null) || is_undef(v) {
        return Ok(v.clone());
    }
    json_roundtrip(v)
}

// ---------- session store ----------

struct SessionEntry {
    session_start: Value,
    model_id: Value,
    system_prompt: Value,
    last_used: i64,
}

struct Store {
    map: HashMap<String, SessionEntry>,
    order: VecDeque<String>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn session_key(connection_id: &Value, conversation_id: &Value) -> String {
    // `${connectionId || ""}:${conversationId || ""}`
    let a = if truthy(connection_id) {
        js_to_string(connection_id)
    } else {
        String::new()
    };
    let b = if truthy(conversation_id) {
        js_to_string(conversation_id)
    } else {
        String::new()
    };
    format!("{a}:{b}")
}

fn store_get(key: &str) -> Option<SessionEntry> {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.as_mut()?;
    // Lazy TTL: the JS setInterval cleanup is approximated on access.
    if let Some(e) = s.map.get(key)
        && now_ms() - e.last_used > SESSION_TTL_MS
    {
        s.map.remove(key);
        s.order.retain(|k| k != key);
        return None;
    }
    s.map.get(key).map(|e| SessionEntry {
        session_start: e.session_start.clone(),
        model_id: e.model_id.clone(),
        system_prompt: e.system_prompt.clone(),
        last_used: e.last_used,
    })
}

fn store_touch(key: &str) {
    if let Some(s) = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        && let Some(e) = s.map.get_mut(key)
    {
        e.last_used = now_ms();
    }
}

fn store_set(key: String, entry: SessionEntry) {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(|| Store {
        map: HashMap::new(),
        order: VecDeque::new(),
    });
    // Map.set on an existing key keeps its original position.
    if s.map.insert(key.clone(), entry).is_some() {
        return;
    }
    if s.map.len() > MAX_SESSION_STARTS
        && let Some(oldest) = s.order.pop_front()
    {
        s.map.remove(&oldest);
    }
    s.order.push_back(key);
}

// ---------- helpers ----------

/// `message?.userInputMessage && !message.userInputMessage.modelId && modelId`
fn ensure_user_message_model_id(message: &mut Value, model_id: &Value) {
    let Some(obj) = message.as_object_mut() else {
        return;
    };
    let Some(uim) = obj.get_mut("userInputMessage") else {
        return;
    };
    let Some(uim_obj) = uim.as_object_mut() else {
        return;
    };
    let has_model = uim_obj.get("modelId").is_some_and(truthy);
    if !has_model && truthy(model_id) {
        uim_obj.insert("modelId".into(), model_id.clone());
    }
}

fn ensure_history_model_ids(history: &mut Value, model_id: &Value) {
    if let Value::Array(items) = history {
        for item in items.iter_mut() {
            ensure_user_message_model_id(item, model_id);
        }
    }
}

/// `prefixUserMessage(message, contentPrefix, modelId)`.
fn prefix_user_message(
    message: &Value,
    content_prefix: &Value,
    model_id: &Value,
) -> Result<Value, String> {
    let mut out = match clone_value(message)? {
        v if matches!(v, Value::Null) || is_undef(&v) => {
            serde_json::json!({ "userInputMessage": { "content": "" } })
        }
        v => v,
    };
    // `if (!out.userInputMessage) out.userInputMessage = { content: "" }`
    let needs_uim = match out.as_object() {
        Some(o) => !o.get("userInputMessage").is_some_and(truthy),
        None => {
            // strict-mode assignment on a primitive → TypeError
            return Err(format!(
                "TypeError: Cannot create property 'userInputMessage' on {}",
                primitive_desc(&out)
            ));
        }
    };
    if needs_uim && let Some(o) = out.as_object_mut() {
        o.insert(
            "userInputMessage".into(),
            serde_json::json!({ "content": "" }),
        );
    }
    ensure_user_message_model_id(&mut out, model_id);
    if truthy(content_prefix) {
        let content = out
            .get("userInputMessage")
            .and_then(|u| u.get("content"))
            .cloned()
            .unwrap_or(Value::Null);
        let content_s = if truthy(&content) {
            js_to_string(&content)
        } else {
            String::new()
        };
        let prefix_s = js_to_string(content_prefix);
        let new_content = if content_s.is_empty() {
            prefix_s
        } else {
            format!("{prefix_s}\n\n{content_s}")
        };
        if let Some(uim) = out
            .get_mut("userInputMessage")
            .and_then(|u| u.as_object_mut())
        {
            uim.insert("content".into(), Value::String(new_content));
        }
    }
    Ok(out)
}

fn primitive_desc(v: &Value) -> String {
    match v {
        Value::Number(n) => format!(
            "number '{}'",
            js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
        ),
        Value::String(s) => format!("string '{s}'"),
        Value::Bool(b) => format!("boolean '{b}'"),
        _ => "object".to_string(),
    }
}

fn find_first_user_index(history: &Value) -> Result<i64, String> {
    let Some(items) = history.as_array() else {
        return Err("TypeError: history.findIndex is not a function".into());
    };
    for (i, item) in items.iter().enumerate() {
        if item.get("userInputMessage").is_some_and(truthy) {
            return Ok(i as i64);
        }
    }
    Ok(-1)
}

fn has_tool_results(message: Option<&Value>) -> bool {
    // `!!message?.userInputMessage?.userInputMessageContext?.toolResults?.length`
    message
        .and_then(|m| m.get("userInputMessage"))
        .and_then(|u| u.get("userInputMessageContext"))
        .and_then(|c| c.get("toolResults"))
        .and_then(|t| t.get("length"))
        .is_some_and(truthy)
}

fn can_replace_session_start(history: &Value, first_user_index: i64) -> bool {
    if first_user_index != 0 {
        return false;
    }
    !has_tool_results(history.as_array().and_then(|a| a.first()))
}

/// Destructure `{conversationId, connectionId, modelId, systemPrompt = "",
/// contentPrefix = "", currentContentPrefix = "", history = [],
/// currentMessage} = {}`.
fn destructure(arg0: &Value) -> Result<Map<String, Value>, String> {
    match arg0 {
        Value::Null => Err(
            "TypeError: Cannot destructure property 'conversationId' of '(intermediate value)(intermediate value)(intermediate value)' as it is null."
                .into(),
        ),
        v if is_undef(v) => Ok(Map::new()), // undefined → default {}
        Value::Object(o) => Ok(o.clone()),
        _ => Ok(Map::new()),
    }
}

fn prop_or_default<'a>(m: &'a Map<String, Value>, key: &str, default: &'a Value) -> &'a Value {
    match m.get(key) {
        Some(v) if is_undef(v) => default,
        Some(v) => v,
        None => default,
    }
}

fn result_obj(history: Value, current: Value, replayed: bool) -> Value {
    let mut o = Map::new();
    o.insert("history".into(), history);
    o.insert("currentMessage".into(), current);
    o.insert("replayed".into(), Value::Bool(replayed));
    Value::Object(o)
}

/// Port of `applyKiroSessionReplay` (`kiroSessionReplay.js:65`).
pub fn apply_kiro_session_replay_value(arg0: Value) -> Result<Value, String> {
    let props = destructure(&arg0)?;
    let empty_str = Value::String(String::new());
    let empty_arr = Value::Array(Vec::new());
    let undef_v = js_values::js::undefined();

    let conversation_id = props.get("conversationId");
    let connection_id = props.get("connectionId");
    let model_id = props
        .get("modelId")
        .cloned()
        .unwrap_or_else(|| undef_v.clone());
    let system_prompt = prop_or_default(&props, "systemPrompt", &empty_str).clone();
    let content_prefix = prop_or_default(&props, "contentPrefix", &empty_str).clone();
    let current_content_prefix =
        prop_or_default(&props, "currentContentPrefix", &empty_str).clone();
    let history_v = prop_or_default(&props, "history", &empty_arr).clone();
    let current_message = props.get("currentMessage").cloned();

    let key = session_key(
        connection_id.unwrap_or(&Value::Null),
        conversation_id.unwrap_or(&Value::Null),
    );
    let existing = if truthy(conversation_id.unwrap_or(&Value::Null)) {
        store_get(&key)
    } else {
        None
    };
    let mut base_history = match clone_value(&history_v)? {
        v if matches!(v, Value::Null) || is_undef(&v) => Value::Array(Vec::new()),
        v => v,
    };
    let base_current = match current_message.as_ref().map(clone_value).transpose()? {
        Some(v) if !(matches!(v, Value::Null) || is_undef(&v)) => v,
        _ => serde_json::json!({ "userInputMessage": { "content": "" } }),
    };

    // `existing && existing.modelId === modelId && existing.systemPrompt === systemPrompt`
    if let Some(existing) = existing
        && js_strict_eq(&existing.model_id, &model_id)
        && js_strict_eq(&existing.system_prompt, &system_prompt)
    {
        store_touch(&key);
        let first_user_index = find_first_user_index(&base_history)?;
        let mut session_start = clone_value(&existing.session_start)?;
        ensure_user_message_model_id(&mut session_start, &model_id);
        if can_replace_session_start(&base_history, first_user_index) {
            if let Value::Array(items) = &mut base_history
                && let Some(slot) = items.get_mut(first_user_index as usize)
            {
                *slot = session_start;
            }
        } else if let Value::Array(items) = &mut base_history {
            items.insert(0, session_start);
            if items.len() == 1 {
                items.push(serde_json::json!({
                    "assistantResponseMessage": { "content": "..." }
                }));
            }
        }
        ensure_history_model_ids(&mut base_history, &model_id);
        let current = prefix_user_message(&base_current, &current_content_prefix, &model_id)?;
        return Ok(result_obj(base_history, current, true));
    }

    // first-turn path
    let first_user_index = find_first_user_index(&base_history)?;
    let (session_start, next_current) =
        if can_replace_session_start(&base_history, first_user_index) {
            let target = base_history
                .as_array()
                .and_then(|a| a.get(first_user_index as usize))
                .cloned()
                .unwrap_or(Value::Null);
            let ss = prefix_user_message(&target, &content_prefix, &model_id)?;
            if let Value::Array(items) = &mut base_history
                && let Some(slot) = items.get_mut(first_user_index as usize)
            {
                *slot = clone_value(&ss)?;
            }
            let nc = prefix_user_message(&base_current, &current_content_prefix, &model_id)?;
            (ss, nc)
        } else if first_user_index >= 0 {
            let ss = prefix_user_message(
                &serde_json::json!({
                    "userInputMessage": { "content": "", "modelId": model_id }
                }),
                &content_prefix,
                &model_id,
            )?;
            if let Value::Array(items) = &mut base_history {
                items.insert(0, clone_value(&ss)?);
            }
            let nc = prefix_user_message(&base_current, &current_content_prefix, &model_id)?;
            (ss, nc)
        } else {
            let ss = prefix_user_message(&base_current, &content_prefix, &model_id)?;
            let nc = clone_value(&ss)?;
            (ss, nc)
        };

    if truthy(conversation_id.unwrap_or(&Value::Null)) {
        store_set(
            key,
            SessionEntry {
                session_start: clone_value(&session_start)?,
                model_id: model_id.clone(),
                system_prompt: system_prompt.clone(),
                last_used: now_ms(),
            },
        );
    }

    ensure_history_model_ids(&mut base_history, &model_id);
    Ok(result_obj(base_history, next_current, false))
}

/// Port of `clearKiroSessionReplayStore` (`kiroSessionReplay.js:134`).
pub fn clear_kiro_session_replay_store_value() -> Result<Value, String> {
    if let Some(s) = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        s.map.clear();
        s.order.clear();
    }
    // JS returns undefined.
    Ok(js_values::js::undefined())
}
