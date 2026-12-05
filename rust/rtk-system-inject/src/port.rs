//! Port of `open-sse/rtk/systemInject.js` — `injectSystemPrompt`.
//!
//! The JS function mutates `body` in place inside per-site fail-open
//! try/catch blocks and returns `undefined`. Frozen/proxy receivers that
//! make those catches observable cannot cross the wire, so the port
//! records at most one edit per call (`set` or `insert`) which the JS
//! adapter replays onto `body`.

use serde_json::{Map, Value, json};

const SEP: &str = "\n\n";

fn is_undef(v: &Value) -> bool {
    crate::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = crate::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = crate::js::string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

fn js_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => crate::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
    }
}

/// JS `String(v)` / template-literal coercion (subset: no Map/Set/Date).
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => crate::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = crate::js::as_number(v) {
                    return crate::js::number_to_string(x);
                }
                if let Some(u) = crate::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
            }
            "[object Object]".to_string()
        }
    }
}

fn js_strict_eq(a: &Value, b: &Value) -> bool {
    if is_undef(a) || is_undef(b) {
        return is_undef(a) && is_undef(b);
    }
    match (crate::js::as_number(a), crate::js::as_number(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    match (js_str(a), js_str(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    a == b
}

fn array_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    match prop(v, key) {
        Some(Value::Array(a)) => Some(a),
        _ => None,
    }
}

fn val_at<'a>(v: &'a Value, path: &[Value]) -> Option<&'a Value> {
    let mut cur = v;
    for p in path {
        cur = match p {
            Value::String(k) => prop(cur, k)?,
            Value::Number(n) => cur.as_array()?.get(n.as_u64()? as usize)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Object-path mutation on the working clone: set a prop preserving JS
/// key order (existing keys keep position).
fn js_set(m: &mut Map<String, Value>, k: &str, v: Value) {
    if m.contains_key(k) {
        let mut nm = Map::with_capacity(m.len());
        for (ek, ev) in m.iter() {
            if ek == k {
                nm.insert(ek.clone(), v.clone());
            } else {
                nm.insert(ek.clone(), ev.clone());
            }
        }
        *m = nm;
    } else {
        m.insert(k.to_string(), v);
    }
}

fn set_at(work: &mut Value, path: &[Value], value: Value) {
    let mut cur = work;
    for p in &path[..path.len() - 1] {
        cur = match p {
            Value::String(k) => match cur {
                Value::Object(m) => m.get_mut(k.as_str()).unwrap(),
                _ => return,
            },
            Value::Number(n) => match cur {
                Value::Array(a) => &mut a[n.as_u64().unwrap() as usize],
                _ => return,
            },
            _ => return,
        };
    }
    if let (Value::String(k), Value::Object(m)) = (&path[path.len() - 1], cur) {
        js_set(m, k, value);
    }
}

fn insert_at(work: &mut Value, arr_path: &[Value], index: usize, value: Value) {
    let mut cur = work;
    for p in arr_path {
        cur = match p {
            Value::String(k) => match cur {
                Value::Object(m) => match m.get_mut(k.as_str()) {
                    Some(v) => v,
                    None => return,
                },
                _ => return,
            },
            Value::Number(n) => match cur {
                Value::Array(a) => match a.get_mut(n.as_u64().unwrap() as usize) {
                    Some(v) => v,
                    None => return,
                },
                _ => return,
            },
            _ => return,
        };
    }
    if let Value::Array(a) = cur {
        a.insert(index.min(a.len()), value);
    }
}

// ---- edits ----------------------------------------------------------------

enum Edit {
    Set {
        path: Vec<Value>,
        value: Value,
    },
    Insert {
        path: Vec<Value>,
        index: usize,
        value: Value,
    },
}

fn edits_json(edits: &[Edit]) -> Value {
    Value::Array(
        edits
            .iter()
            .map(|e| match e {
                Edit::Set { path, value } => json!({
                    "op": "set",
                    "path": path,
                    "value": value,
                }),
                Edit::Insert { path, index, value } => json!({
                    "op": "insert",
                    "path": path,
                    "index": index,
                    "value": value,
                }),
            })
            .collect(),
    )
}

fn push_set(edits: &mut Vec<Edit>, work: &mut Value, path: Vec<Value>, value: Value) {
    set_at(work, &path, value.clone());
    edits.push(Edit::Set { path, value });
}

fn push_insert(
    edits: &mut Vec<Edit>,
    work: &mut Value,
    arr_path: Vec<Value>,
    index: usize,
    value: Value,
) {
    insert_at(work, &arr_path, index, value.clone());
    edits.push(Edit::Insert {
        path: arr_path,
        index,
        value,
    });
}

// ---- shared predicates -----------------------------------------------------

/// `isKiroBody(body)`.
fn is_kiro_body(body: &Value) -> bool {
    let Some(cs) = prop(body, "conversationState") else {
        return false;
    };
    if !matches!(cs, Value::Object(_)) {
        return false;
    }
    let history_turn = array_prop(cs, "history").is_some_and(|h| {
        h.iter().any(|it| {
            js_truthy(it)
                && (js_truthy(prop(it, "userInputMessage").unwrap_or(&Value::Null))
                    || js_truthy(prop(it, "assistantResponseMessage").unwrap_or(&Value::Null)))
        })
    });
    if history_turn {
        return true;
    }
    let cm = prop(cs, "currentMessage");
    cm.is_some_and(js_truthy) && prop(cm.unwrap(), "userInputMessage").is_some_and(js_truthy)
}

/// `hasPrompt(haystack, prompt)` — haystack is a JS string here.
fn has_prompt(haystack: &str, prompt: &Value) -> bool {
    if haystack.is_empty() {
        return false;
    }
    if js_strict_eq(&json!(haystack), prompt) {
        return true;
    }
    haystack
        .split(SEP)
        .any(|seg| js_strict_eq(&json!(seg), prompt))
}

/// `dedupStringAppend(curr, prompt)` — curr is a string (possibly "").
fn dedup_string_append(curr: &Value, prompt: &Value) -> Value {
    if !js_truthy(curr) {
        return prompt.clone();
    }
    let c = js_str(curr).unwrap_or_default();
    if has_prompt(&c, prompt) {
        return curr.clone();
    }
    json!(format!("{}{}{}", c, SEP, js_to_string(prompt)))
}

// ---- injectors --------------------------------------------------------------

fn inject_instructions(work: &mut Value, prompt: &Value, edits: &mut Vec<Edit>) {
    let Some(curr) = prop(work, "instructions").cloned() else {
        return;
    };
    if js_str(&curr).is_none() {
        return;
    }
    let c = js_str(&curr).unwrap_or_default();
    if has_prompt(&c, prompt) {
        return;
    }
    let next = if js_truthy(&curr) {
        json!(format!("{}{}{}", c, SEP, js_to_string(prompt)))
    } else {
        prompt.clone()
    };
    push_set(edits, work, vec![json!("instructions")], next);
}

fn role_is_system_or_dev(m: &Value) -> bool {
    matches!(
        prop(m, "role").and_then(js_str).as_deref(),
        Some("system") | Some("developer")
    )
}

fn contains_prompt_in_messages(arr: &[Value], prompt: &Value) -> bool {
    for m in arr {
        if !js_truthy(m) || !role_is_system_or_dev(m) {
            continue;
        }
        let Some(c) = prop(m, "content") else {
            continue;
        };
        if let Some(s) = js_str(c) {
            if has_prompt(&s, prompt) {
                return true;
            }
            continue;
        }
        if let Value::Array(parts) = c {
            for part in parts {
                if js_truthy(part)
                    && let Some(t) = prop(part, "text").and_then(js_str)
                    && has_prompt(&t, prompt)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn append_to_chat_message(
    base: Vec<Value>,
    msg: &Value,
    prompt: &Value,
    work: &mut Value,
    edits: &mut Vec<Edit>,
) {
    if !js_truthy(msg) || !matches!(msg, Value::Object(_)) {
        return;
    }
    let c = prop(msg, "content").cloned().unwrap_or(Value::Null);
    if js_str(&c).is_some() {
        let next = dedup_string_append(&c, prompt);
        if js_strict_eq(&next, &c) {
            return;
        }
        let mut p = base;
        p.push(json!("content"));
        push_set(edits, work, p, next);
        return;
    }
    if let Value::Array(parts) = &c {
        let dup = parts
            .iter()
            .any(|b| js_truthy(b) && prop(b, "text").is_some_and(|t| js_strict_eq(t, prompt)));
        if dup {
            return;
        }
        let mut p = base;
        p.push(json!("content"));
        push_insert(
            edits,
            work,
            p,
            parts.len(),
            json!({ "type": "text", "text": prompt }),
        );
        return;
    }
    let mut p = base;
    p.push(json!("content"));
    push_set(edits, work, p, prompt.clone());
}

fn inject_chat(work: &mut Value, prompt: &Value, edits: &mut Vec<Edit>) {
    let Some(arr) = array_prop(work, "messages").cloned() else {
        return;
    };
    if contains_prompt_in_messages(&arr, prompt) {
        return;
    }
    let idx = arr
        .iter()
        .position(|m| js_truthy(m) && role_is_system_or_dev(m));
    match idx {
        Some(i) => {
            let base = vec![json!("messages"), json!(i)];
            let msg = arr[i].clone();
            append_to_chat_message(base, &msg, prompt, work, edits);
        }
        None => push_insert(
            edits,
            work,
            vec![json!("messages")],
            0,
            json!({ "role": "system", "content": prompt }),
        ),
    }
}

fn contains_prompt_in_responses_input(arr: &[Value], prompt: &Value) -> bool {
    for item in arr {
        if !js_truthy(item)
            || prop(item, "type").and_then(js_str).as_deref() != Some("message")
            || !role_is_system_or_dev(item)
        {
            continue;
        }
        let Some(c) = prop(item, "content") else {
            continue;
        };
        if let Some(s) = js_str(c) {
            if has_prompt(&s, prompt) {
                return true;
            }
            continue;
        }
        if let Value::Array(parts) = c {
            for part in parts {
                if js_truthy(part)
                    && let Some(t) = prop(part, "text").and_then(js_str)
                    && has_prompt(&t, prompt)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn append_to_responses_message(
    base: Vec<Value>,
    msg: &Value,
    prompt: &Value,
    work: &mut Value,
    edits: &mut Vec<Edit>,
) {
    if !js_truthy(msg) || !matches!(msg, Value::Object(_)) {
        return;
    }
    let c = prop(msg, "content").cloned().unwrap_or(Value::Null);
    if js_str(&c).is_some() {
        let next = dedup_string_append(&c, prompt);
        if js_strict_eq(&next, &c) {
            return;
        }
        let mut p = base;
        p.push(json!("content"));
        push_set(edits, work, p, next);
        return;
    }
    if let Value::Array(parts) = &c {
        let dup = parts
            .iter()
            .any(|b| js_truthy(b) && prop(b, "text").is_some_and(|t| js_strict_eq(t, prompt)));
        if dup {
            return;
        }
        let mut p = base;
        p.push(json!("content"));
        push_insert(
            edits,
            work,
            p,
            parts.len(),
            json!({ "type": "input_text", "text": prompt }),
        );
        return;
    }
    let mut p = base;
    p.push(json!("content"));
    push_set(
        edits,
        work,
        p,
        json!([{ "type": "input_text", "text": prompt }]),
    );
}

fn inject_responses_input(work: &mut Value, prompt: &Value, edits: &mut Vec<Edit>) {
    let Some(arr) = array_prop(work, "input").cloned() else {
        return;
    };
    if contains_prompt_in_responses_input(&arr, prompt) {
        return;
    }
    let idx = arr.iter().position(|m| {
        js_truthy(m)
            && prop(m, "type").and_then(js_str).as_deref() == Some("message")
            && role_is_system_or_dev(m)
    });
    match idx {
        Some(i) => {
            let base = vec![json!("input"), json!(i)];
            let msg = arr[i].clone();
            append_to_responses_message(base, &msg, prompt, work, edits);
        }
        None => push_insert(
            edits,
            work,
            vec![json!("input")],
            0,
            json!({
                "type": "message",
                "role": "system",
                "content": [{ "type": "input_text", "text": prompt }],
            }),
        ),
    }
}

fn inject_claude(work: &mut Value, prompt: &Value, edits: &mut Vec<Edit>) {
    let sys = prop(work, "system").cloned();
    if let Some(sv) = &sys
        && js_str(sv).is_some()
    {
        let s = js_str(sv).unwrap_or_default();
        if has_prompt(&s, prompt) {
            return;
        }
        let next = if s.is_empty() {
            prompt.clone()
        } else {
            json!(format!("{}{}{}", s, SEP, js_to_string(prompt)))
        };
        push_set(edits, work, vec![json!("system")], next);
        return;
    }
    if let Some(Value::Array(blocks)) = &sys {
        let dup = blocks
            .iter()
            .any(|b| js_truthy(b) && prop(b, "text").is_some_and(|t| js_strict_eq(t, prompt)));
        if dup {
            return;
        }
        let mut last_cache = None;
        for (i, b) in blocks.iter().enumerate().rev() {
            if prop(b, "cache_control").is_some_and(js_truthy) {
                last_cache = Some(i);
                break;
            }
        }
        let index = last_cache.unwrap_or(blocks.len());
        push_insert(
            edits,
            work,
            vec![json!("system")],
            index,
            json!({ "type": "text", "text": prompt }),
        );
        return;
    }
    push_set(edits, work, vec![json!("system")], prompt.clone());
}

fn inject_gemini(work: &mut Value, prompt: &Value, edits: &mut Vec<Edit>) {
    // `body.request && typeof === "object"` → target = body.request.
    let use_req = prop(work, "request")
        .is_some_and(|r| js_truthy(r) && matches!(r, Value::Object(_) | Value::Array(_)));
    let base: Vec<Value> = if use_req {
        vec![json!("request")]
    } else {
        Vec::new()
    };
    // `hasOwnProperty(target, "system_instruction")` — own key incl. undefined.
    let target = val_at(work, &base).cloned().unwrap_or(Value::Null);
    let use_snake = match &target {
        Value::Object(m) => m.contains_key("system_instruction"),
        _ => false,
    };
    let key = if use_snake {
        "system_instruction"
    } else {
        "systemInstruction"
    };
    let mut sys_path = base.clone();
    sys_path.push(json!(key));
    let sys = val_at(work, &sys_path).cloned();
    if let Some(sv) = &sys
        && js_truthy(sv)
        && let Some(parts) = array_prop(sv, "parts")
    {
        let dup = parts
            .iter()
            .any(|p| js_truthy(p) && prop(p, "text").is_some_and(|t| js_strict_eq(t, prompt)));
        if dup {
            return;
        }
        let mut p = sys_path;
        p.push(json!("parts"));
        push_insert(edits, work, p, parts.len(), json!({ "text": prompt }));
        return;
    }
    push_set(
        edits,
        work,
        sys_path,
        json!({ "parts": [{ "text": prompt }] }),
    );
}

fn inject_kiro(work: &mut Value, prompt: &Value, edits: &mut Vec<Edit>) {
    let cs = prop(work, "conversationState").cloned();
    let mut target_path: Option<Vec<Value>> = None;
    if let Some(cs_v) = &cs
        && let Some(hist) = array_prop(cs_v, "history")
    {
        for (i, item) in hist.iter().enumerate() {
            if js_truthy(item) && js_truthy(prop(item, "userInputMessage").unwrap_or(&Value::Null))
            {
                target_path = Some(vec![
                    json!("conversationState"),
                    json!("history"),
                    json!(i),
                    json!("userInputMessage"),
                ]);
                break;
            }
        }
    }
    if target_path.is_none()
        && let Some(cs_v) = &cs
    {
        let cm = prop(cs_v, "currentMessage");
        if cm.is_some_and(js_truthy)
            && js_truthy(prop(cm.unwrap(), "userInputMessage").unwrap_or(&Value::Null))
        {
            target_path = Some(vec![
                json!("conversationState"),
                json!("currentMessage"),
                json!("userInputMessage"),
            ]);
        }
    }
    let Some(mut path) = target_path else {
        return;
    };
    let msg = val_at(work, &path).cloned().unwrap_or(Value::Null);
    if !js_truthy(&msg) {
        return;
    }
    let content = prop(&msg, "content").cloned().unwrap_or(Value::Null);
    let content_str = js_str(&content).unwrap_or_default();
    let content_val = if js_str(&content).is_some() {
        content
    } else {
        json!("")
    };
    let next = dedup_string_append(&content_val, prompt);
    if js_strict_eq(&next, &content_val) {
        return;
    }
    path.push(json!("content"));
    push_set(edits, work, path, next);
    let _ = content_str;
}

/// `injectSystemPromptEdits(body, format, prompt)` → `{ edits }`.
pub fn inject_system_prompt_edits(
    body: Value,
    format: Value,
    prompt: Value,
) -> Result<Value, String> {
    let mut edits: Vec<Edit> = Vec::new();
    // `try { if (!body || !prompt) return; if (typeof body !== "object") return;`
    if !js_truthy(&body) || !js_truthy(&prompt) {
        return Ok(json!({ "edits": edits_json(&edits) }));
    }
    if !matches!(body, Value::Object(_) | Value::Array(_)) {
        return Ok(json!({ "edits": edits_json(&edits) }));
    }
    let mut work = body.clone();
    let fmt = js_str(&format);

    if is_kiro_body(&work) || fmt.as_deref() == Some("kiro") {
        inject_kiro(&mut work, &prompt, &mut edits);
    } else if fmt.as_deref() == Some("claude") {
        inject_claude(&mut work, &prompt, &mut edits);
    } else if matches!(
        fmt.as_deref(),
        Some("gemini") | Some("gemini-cli") | Some("vertex") | Some("antigravity")
    ) {
        inject_gemini(&mut work, &prompt, &mut edits);
    } else if prop(&work, "instructions").is_some_and(|v| js_str(v).is_some()) {
        inject_instructions(&mut work, &prompt, &mut edits);
    } else if array_prop(&work, "messages").is_some() {
        inject_chat(&mut work, &prompt, &mut edits);
    } else if array_prop(&work, "input").is_some() {
        inject_responses_input(&mut work, &prompt, &mut edits);
    }
    // `typeof body.input === "string"` → untouched; anything else → no-op.
    Ok(json!({ "edits": edits_json(&edits) }))
}
