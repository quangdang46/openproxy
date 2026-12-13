#![forbid(unsafe_code)]

use serde_json::Value;

use js_values::js;

// ─── JS value model (same conventions as sibling crates) ─────────────────────

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

fn unwrap_object(v: &Value) -> &Value {
    match marker(v, "$object") {
        Some(inner) if inner.is_object() && !inner.is_array() => inner,
        _ => v,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    js::as_number(v)
}

fn byte_list(v: &Value) -> Option<Vec<u8>> {
    // Byte inputs arrive as `{"$bytes"|"$buffer": [...]}` markers; callers also
    // pass the bare array (kind() detection, slices). Unwrap the marker first.
    let inner = marker(v, "$bytes")
        .or_else(|| marker(v, "$buffer"))
        .unwrap_or(v);
    inner
        .as_array()?
        .iter()
        .map(|n| n.as_u64().and_then(|u| u8::try_from(u).ok()))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Undef,
    Null,
    Bool,
    Num,
    Big,
    Str,
    Bytes,
    Date,
    Map,
    Set,
    Arr,
    Obj,
}

fn kind(v: &Value) -> Kind {
    let v = unwrap_object(v);
    match v {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Bool,
        Value::Number(_) => Kind::Num,
        Value::String(_) => Kind::Str,
        Value::Array(_) => Kind::Arr,
        Value::Object(_) => {
            if js::is_undefined(v) {
                Kind::Undef
            } else if as_f64(v).is_some() {
                Kind::Num
            } else if js::string_units(v).is_some() {
                Kind::Str
            } else if marker(v, "$bigint")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                Kind::Big
            } else if marker(v, "$date").and_then(Value::as_str).is_some() {
                Kind::Date
            } else if marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(byte_list)
                .is_some()
            {
                Kind::Bytes
            } else if marker(v, "$map")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().all(|p| p.as_array().is_some_and(|x| x.len() == 2)))
            {
                Kind::Map
            } else if marker(v, "$set").and_then(Value::as_array).is_some() {
                Kind::Set
            } else {
                Kind::Obj
            }
        }
    }
}

fn undef() -> Value {
    js::undefined()
}

// ─── UTF-16 string helpers ───────────────────────────────────────────────────

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn is_js_whitespace(u: u16) -> bool {
    matches!(
        u,
        0x0009..=0x000D
            | 0x0020
            | 0x00A0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

/// JS `String.prototype.trim` on code units.
fn trim_units(units: &[u16]) -> Vec<u16> {
    let start = units
        .iter()
        .position(|&u| !is_js_whitespace(u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|&u| !is_js_whitespace(u))
        .map_or(start, |i| i + 1);
    units[start..end].to_vec()
}

fn units_eq(a: &[u16], b: &str) -> bool {
    let b: Vec<u16> = b.encode_utf16().collect();
    a == b.as_slice()
}

// ─── Property access ─────────────────────────────────────────────────────────

/// `obj[key]` for string keys; throws the JS TypeError on null/undefined.
fn get_named(v: &Value, key: &str) -> Result<Value, String> {
    let v = unwrap_object(v);
    match kind(v) {
        Kind::Undef => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        Kind::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        )),
        Kind::Str => {
            if key == "length" {
                let n = js::string_units(v).map_or(0, |u| u.len());
                return Ok(Value::from(n as u64));
            }
            Ok(undef())
        }
        Kind::Bytes => {
            if key == "length" {
                return Ok(Value::from(byte_list(v).map_or(0, |b| b.len()) as u64));
            }
            Ok(undef())
        }
        Kind::Arr => {
            if key == "length" {
                return Ok(Value::from(v.as_array().map_or(0, |a| a.len()) as u64));
            }
            Ok(undef())
        }
        Kind::Obj => Ok(v
            .as_object()
            .and_then(|o| o.get(key))
            .cloned()
            .unwrap_or_else(undef)),
        _ => Ok(undef()),
    }
}

/// `typeof v === "string"` — plain strings and `$utf16` markers both count.
fn is_string(v: &Value) -> bool {
    kind(v) == Kind::Str
}

/// Strict `===` between a possibly-marked string and an ASCII literal.
fn str_eq(v: &Value, lit: &str) -> bool {
    kind(v) == Kind::Str && js::string_units(v).is_some_and(|u| units_eq(&u, lit))
}

/// `messages.filter` availability: only arrays have `.filter`.
fn require_array<'a>(v: &'a Value, name: &str) -> Result<&'a [Value], String> {
    match kind(v) {
        Kind::Arr => Ok(v.as_array().map(Vec::as_slice).unwrap_or(&[])),
        Kind::Undef | Kind::Null => {
            let which = if kind(v) == Kind::Undef {
                "undefined"
            } else {
                "null"
            };
            Err(format!(
                "TypeError: Cannot read properties of {which} (reading 'filter')"
            ))
        }
        _ => Err(format!("TypeError: {name}.filter is not a function")),
    }
}

fn units_of(v: &Value) -> Vec<u16> {
    js::string_units(v).unwrap_or_default()
}

// ─── Exports ─────────────────────────────────────────────────────────────────

/// Port of `buildGeminiPrompt` (`open-sse/executors/gemini-web.js:103`).
pub fn build_gemini_prompt(messages: serde_json::Value) -> Result<serde_json::Value, String> {
    let items = require_array(&messages, "messages")?;

    // textMessages: typeof m.content === "string" && m.content.trim().length > 0
    // (indices into `items`; `m.content` on null/undefined throws.)
    let mut text_idx: Vec<usize> = Vec::new();
    for (i, m) in items.iter().enumerate() {
        let content = get_named(m, "content")?;
        if is_string(&content) && !trim_units(&units_of(&content)).is_empty() {
            text_idx.push(i);
        }
    }

    // userMessages / lastUser / lastUserIdx
    let role_of = |i: usize| -> Result<Value, String> { get_named(&items[i], "role") };
    let mut last_user_text_pos: Option<usize> = None;
    for (pos, &mi) in text_idx.iter().enumerate() {
        if str_eq(&role_of(mi)?, "user") {
            last_user_text_pos = Some(pos);
        }
    }
    // JS `lastUserIdx` is -1 when there is no user turn; `i < -1` is never
    // true, so `priorTurns` stays empty. Keep it signed.
    let mut last_user_content = Value::String(String::new());
    let last_user_idx: i64 = match last_user_text_pos {
        Some(pos) => {
            let mi = text_idx[pos];
            last_user_content = get_named(&items[mi], "content")?;
            pos as i64
        }
        None => -1,
    };

    // priorTurns: text-position < lastUserIdx and role user|assistant
    let mut prior: Vec<usize> = Vec::new(); // positions in text_idx
    for (pos, &mi) in text_idx.iter().enumerate() {
        if pos as i64 >= last_user_idx {
            continue;
        }
        let role = role_of(mi)?;
        if str_eq(&role, "user") || str_eq(&role, "assistant") {
            prior.push(pos);
        }
    }

    // systemText = system messages' content joined "\n\n"
    let mut sys_units: Vec<u16> = Vec::new();
    let mut sys_first = true;
    for &mi in &text_idx {
        if str_eq(&role_of(mi)?, "system") {
            let content = get_named(&items[mi], "content")?;
            if !sys_first {
                sys_units.extend(u16s("\n\n"));
            }
            sys_first = false;
            sys_units.extend(units_of(&content));
        }
    }

    let luc_units = if last_user_text_pos.is_some() {
        units_of(&last_user_content)
    } else {
        Vec::new()
    };

    // Single-turn paths.
    if prior.is_empty() {
        if sys_units.is_empty() {
            return Ok(last_user_content);
        }
        let mut out = u16s("System:\n");
        out.extend(&sys_units);
        out.extend(u16s("\n\n"));
        out.extend(&luc_units);
        return Ok(js::utf16_string(&out));
    }

    // historyLines
    let mut hist_units: Vec<u16> = Vec::new();
    let mut hist_first = true;
    for &pos in &prior {
        let mi = text_idx[pos];
        let role = role_of(mi)?;
        let content = get_named(&items[mi], "content")?;
        if !hist_first {
            hist_units.extend(u16s("\n\n"));
        }
        hist_first = false;
        hist_units.extend(if str_eq(&role, "assistant") {
            u16s("Assistant: ")
        } else {
            u16s("User: ")
        });
        hist_units.extend(units_of(&content));
    }

    let mut parts: Vec<Vec<u16>> = Vec::new();
    if !sys_units.is_empty() {
        let mut p = u16s("System:\n");
        p.extend(&sys_units);
        parts.push(p);
    }
    let mut prev = u16s("Previous conversation:\n");
    prev.extend(&hist_units);
    parts.push(prev);
    let mut cur = u16s("Current user message:\n");
    cur.extend(&luc_units);
    parts.push(cur);

    let mut out: Vec<u16> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend(u16s("\n\n"));
        }
        out.extend(p);
    }
    Ok(js::utf16_string(&out))
}

/// Port of `buildGeminiToolPrompt` (`open-sse/executors/gemini-web.js:160`).
pub fn build_gemini_tool_prompt(
    effective_messages: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let items = require_array(&effective_messages, "effectiveMessages")?;

    // toolPrompt: role === "system" && typeof content === "string", join "\n\n".
    // `m.role` throws on null/undefined elements.
    let mut tool_units: Vec<u16> = Vec::new();
    let mut tool_first = true;
    for m in items.iter() {
        let role = get_named(m, "role")?;
        if str_eq(&role, "system") {
            let content = get_named(m, "content")?;
            if is_string(&content) {
                if !tool_first {
                    tool_units.extend(u16s("\n\n"));
                }
                tool_first = false;
                tool_units.extend(units_of(&content));
            }
        }
    }

    // lastUserIdx = map(m => m.role).lastIndexOf("user")
    let mut last_user_idx: i64 = -1;
    for (i, m) in items.iter().enumerate() {
        let role = get_named(m, "role")?;
        if str_eq(&role, "user") {
            last_user_idx = i as i64;
        }
    }
    let user_text_units: Vec<u16> = if last_user_idx >= 0 {
        let m = &items[last_user_idx as usize];
        let content = get_named(m, "content")?;
        if is_string(&content) {
            units_of(&content)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    // prior turns
    let mut prior: Vec<Vec<u16>> = Vec::new();
    for (index, m) in items.iter().enumerate() {
        if index as i64 == last_user_idx {
            continue;
        }
        let content = get_named(m, "content")?;
        if is_string(&content) && !trim_units(&units_of(&content)).is_empty() {
            let role = get_named(m, "role")?;
            let c_units = units_of(&content);
            if str_eq(&role, "user") {
                let mut p = u16s("User: ");
                p.extend(&c_units);
                prior.push(p);
            } else if str_eq(&role, "assistant") {
                let mut p = u16s("Assistant: ");
                p.extend(&c_units);
                prior.push(p);
            } else if str_eq(&role, "tool") {
                let id = get_named(m, "tool_call_id")?;
                // `id ? ... : ...` — an empty-string id is falsy too.
                let id_units = if is_string(&id) {
                    units_of(&id)
                } else {
                    Vec::new()
                };
                let mut p = if !id_units.is_empty() {
                    let mut q = u16s("Tool result [");
                    q.extend(&id_units);
                    q.extend(u16s("]: "));
                    q
                } else {
                    u16s("Tool result: ")
                };
                p.extend(&c_units);
                prior.push(p);
            }
        }
        // tool_calls rendering — runs even when content was skipped.
        let calls = get_named(m, "tool_calls")?;
        let call_list: &[Value] = match kind(&calls) {
            Kind::Arr => calls.as_array().map(Vec::as_slice).unwrap_or(&[]),
            _ => &[],
        };
        for call in call_list {
            // `call.function?.name` — `call.function` on null throws.
            let func = get_named(call, "function")?;
            let name_raw = if matches!(kind(&func), Kind::Undef | Kind::Null) {
                undef()
            } else {
                get_named(&func, "name")?
            };
            let name_units = if is_string(&name_raw) {
                units_of(&name_raw)
            } else {
                u16s("tool")
            };
            let args_raw = if matches!(kind(&func), Kind::Undef | Kind::Null) {
                undef()
            } else {
                get_named(&func, "arguments")?
            };
            let args_units = if is_string(&args_raw) {
                units_of(&args_raw)
            } else {
                u16s("{}")
            };
            let id_raw = get_named(call, "id")?;
            let mut p = u16s("Assistant requested tool");
            if is_string(&id_raw) {
                p.extend(u16s(" ["));
                p.extend(units_of(&id_raw));
                p.push(0x5D); // ']'
            }
            p.extend(u16s(": "));
            p.extend(&name_units);
            p.push(0x28); // '('
            p.extend(&args_units);
            p.push(0x29); // ')'
            prior.push(p);
        }
    }

    if prior.is_empty() {
        if tool_units.is_empty() {
            return Ok(js::utf16_string(&user_text_units));
        }
        let mut out = tool_units;
        out.extend(u16s("\n\n"));
        out.extend(&user_text_units);
        return Ok(js::utf16_string(&out));
    }

    let mut parts: Vec<Vec<u16>> = Vec::new();
    if !tool_units.is_empty() {
        parts.push(tool_units);
    }
    let mut prev = u16s("Previous conversation:\n");
    for (i, p) in prior.iter().enumerate() {
        if i > 0 {
            prev.extend(u16s("\n\n"));
        }
        prev.extend(p);
    }
    parts.push(prev);
    let mut cur = u16s("Current user message:\n");
    cur.extend(&user_text_units);
    parts.push(cur);

    let mut out: Vec<u16> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend(u16s("\n\n"));
        }
        out.extend(p);
    }
    Ok(js::utf16_string(&out))
}

/// Port of `buildGeminiToolResponse` (`open-sse/executors/gemini-web.js:140-152`)
/// and `buildToolModeResponse` (`chatgptWebTools.js:106-119`) as a
/// response descriptor `{status, headers, body}`: buffered JSON, or
/// SSE text when `stream` is truthy. Tool parsing via
/// `webtools_engine::build_tool_aware_result` (idSeed `"gwe"`).
pub async fn build_gemini_tool_response(
    response_text: serde_json::Value,
    requested_tools: serde_json::Value,
    stream: serde_json::Value,
    model: serde_json::Value,
    cid: serde_json::Value,
    created: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let now_ms = crate::entropy::now_ms();
    let model_str = model.as_str().unwrap_or_default().to_string();
    // formatChatCompletion (gemini-web.js:58-67)
    let completion = serde_json::json!({
        "id": format!("chatcmpl-{now_ms}"),
        "object": "chat.completion",
        "created": now_ms / 1000,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": response_text},
            "finish_reason": "stop",
            "logprobs": Value::Null,
        }],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    });
    let raw_content = completion["choices"][0]["message"]["content"].clone();
    let parsed = crate::webtools_engine::build_tool_aware_result(
        raw_content,
        requested_tools,
        serde_json::Value::String("gwe".into()),
        None,
    )?;
    let body_text = crate::executors_chatgpt_web_tools::apply_tool_calls_to_json(
        &completion.to_string(),
        &parsed,
    );
    let streaming =
        matches!(stream, serde_json::Value::Bool(true)) || stream.as_str() == Some("true");
    if !streaming {
        return Ok(serde_json::json!({
            "status": 200,
            "headers": {"Content-Type": "application/json"},
            "body": body_text,
        }));
    }
    let final_completion: serde_json::Value =
        serde_json::from_str(&body_text).unwrap_or(completion);
    let cid_str = cid.as_str().unwrap_or_default().to_string();
    let chunks = crate::executors_chatgpt_web_tools::tool_completion_sse_chunks(
        &final_completion,
        &cid_str,
        &created,
        &model_str,
    );
    Ok(serde_json::json!({
        "status": 200,
        "headers": crate::executors_chatgpt_web_tools::sse_headers(),
        "body": chunks.concat(),
    }))
}
