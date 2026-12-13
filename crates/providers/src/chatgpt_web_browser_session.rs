#![forbid(unsafe_code)]

use serde_json::{Map, Value};

use crate::chatgpt_web_delta::{ChatGptWebDeltaDecoder, SseEvent, parse_chatgpt_web_encoded_item};

// ---- JS value helpers ---------------------------------------------------------

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` over the wire representation.
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if marker(v, "$undefined").is_some() {
                "undefined"
            } else if marker(v, "$num").is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$utf16").is_some() {
                "string"
            } else {
                "object"
            }
        }
    }
}

/// `typeof value === "object" && value !== null && !Array.isArray(value)`.
fn is_record(v: &Value) -> bool {
    js_typeof(v) == "object" && !v.is_null() && !matches!(v, Value::Array(_))
}

/// Property read `v[key]`; only null/undefined raise (V8 TypeError text).
fn prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match js_typeof(v) {
        "undefined" => {
            return Err(format!(
                "TypeError: Cannot read properties of undefined (reading '{key}')"
            ));
        }
        "object" if v.is_null() => {
            return Err(format!(
                "TypeError: Cannot read properties of null (reading '{key}')"
            ));
        }
        _ => {}
    }
    Ok(v.as_object().and_then(|o| o.get(key)))
}

fn js_string(v: &Value) -> String {
    match js_values::js::string_units(v) {
        Some(units) => String::from_utf16_lossy(&units),
        None => String::new(),
    }
}

fn string_eq(a: Option<&Value>, b: &str) -> bool {
    match a {
        Some(v) => js_typeof(v) == "string" && js_string(v) == b,
        None => false,
    }
}

/// UTF-16 code units of a JS string value.
fn units_of(v: &Value) -> Vec<u16> {
    js_values::js::string_units(v).unwrap_or_default()
}

/// `parts.join("")` over JS strings — concatenates UTF-16 units.
fn join_strings(parts: &[Value]) -> Value {
    let mut out: Vec<u16> = Vec::new();
    for p in parts {
        out.extend(units_of(p));
    }
    js_values::js::utf16_string(&out)
}

// ---- JSON.stringify ------------------------------------------------------------

fn json_quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `JSON.stringify(value)`; `Ok(None)` is JS `undefined` (dropped by objects,
/// `null` inside arrays).
fn js_json_stringify(v: &Value) -> Result<Option<String>, String> {
    match js_typeof(v) {
        "undefined" => Ok(None),
        "string" => {
            let mut s = String::new();
            json_quote(&js_string(v), &mut s);
            Ok(Some(s))
        }
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            if n.is_nan() || n.is_infinite() {
                Ok(Some("null".into()))
            } else if n == 0.0 {
                Ok(Some("0".into())) // -0 stringifies as 0
            } else {
                Ok(Some(js_values::js::number_to_string(n)))
            }
        }
        "boolean" => Ok(Some(if matches!(v, Value::Bool(true)) {
            "true".into()
        } else {
            "false".into()
        })),
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        "object" => {
            if v.is_null() {
                return Ok(Some("null".into()));
            }
            if let Some(items) = marker(v, "$map").and_then(Value::as_array) {
                // Map/Set serialize as {} (no enumerable own props).
                let _ = items;
                return Ok(Some("{}".into()));
            }
            if marker(v, "$set").is_some() {
                return Ok(Some("{}".into()));
            }
            if let Some(d) = marker(v, "$date") {
                // Date.prototype.toJSON -> ISO string or null.
                return match d.as_str() {
                    Some("Invalid") | None if d.is_null() => Ok(Some("null".into())),
                    Some(s) => {
                        let mut out = String::new();
                        json_quote(s, &mut out);
                        Ok(Some(out))
                    }
                    _ => Ok(Some("null".into())),
                };
            }
            if let Some(bytes) = marker(v, "$bytes").or_else(|| marker(v, "$buffer")) {
                // Typed arrays/Buffer serialize as index-keyed objects.
                let items = bytes.as_array().cloned().unwrap_or_default();
                let mut out = String::from("{");
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&i.to_string());
                    out.push(':');
                    out.push_str(&js_json_stringify(x)?.unwrap_or_else(|| "null".into()));
                }
                out.push('}');
                return Ok(Some(out));
            }
            if let Some(inner) = marker(v, "$object") {
                return js_json_stringify(inner);
            }
            if let Value::Array(items) = v {
                let mut out = String::from("[");
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&js_json_stringify(x)?.unwrap_or_else(|| "null".into()));
                }
                out.push(']');
                return Ok(Some(out));
            }
            // Plain object: own enumerable string keys, undefined dropped.
            let mut out = String::from("{");
            let mut first = true;
            if let Value::Object(o) = v {
                for (k, x) in o {
                    if let Ok(Some(s)) = js_json_stringify(x) {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        json_quote(k, &mut out);
                        out.push(':');
                        out.push_str(&s);
                    }
                }
            }
            out.push('}');
            Ok(Some(out))
        }
        _ => Ok(None),
    }
}

// ---- maybeTerminalResult / terminalResult ---------------------------------------

/// `maybeTerminalResult(snapshot, conversationId, turnExchangeId)` ->
/// `Ok(Some(result))`, `Ok(None)` for non-terminal.
fn maybe_terminal_result(
    snapshot: &Value,
    conversation_id: &Value,
    turn_exchange_id: &Value,
) -> Result<Option<Value>, String> {
    if !(is_record(snapshot) && is_record(&snapshot["message"])) {
        // snapshot["message"] indexing is safe only after the is_record
        // checks above; indexing a non-object returns Null in serde_json.
        return Ok(None);
    }
    let snapshot_obj = snapshot.as_object().unwrap();
    let message = snapshot_obj.get("message").unwrap();
    let message_obj = message.as_object().unwrap();

    // author/content: `isRecord(x) ? x : null` — keep as Option<&Value>.
    let author = message_obj.get("author").filter(|a| is_record(a));
    let content = message_obj.get("content").filter(|c| is_record(c));
    let parts: Vec<Value> = content
        .and_then(|c| c.as_object())
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array().cloned())
        .unwrap_or_default();

    let role_ok = author
        .and_then(|a| a.as_object())
        .and_then(|a| a.get("role"))
        .is_some_and(|r| string_eq(Some(r), "assistant"));
    let content_type_ok = content
        .and_then(|c| c.as_object())
        .and_then(|c| c.get("content_type"))
        .is_some_and(|t| string_eq(Some(t), "text"));
    let parts_ok = parts.iter().all(|p| js_typeof(p) == "string");
    let status_ok = message_obj
        .get("status")
        .is_some_and(|s| string_eq(Some(s), "finished_successfully"));
    let end_turn_ok = matches!(message_obj.get("end_turn"), Some(Value::Bool(true)));

    if !(role_ok && content_type_ok && parts_ok && status_ok && end_turn_ok) {
        return Ok(None);
    }

    let mut out = Map::new();
    out.insert("conversationId".into(), conversation_id.clone());
    out.insert("turnExchangeId".into(), turn_exchange_id.clone());
    out.insert("text".into(), join_strings(&parts));
    out.insert(
        "status".into(),
        message_obj.get("status").cloned().unwrap_or(Value::Null),
    );
    out.insert("endTurn".into(), Value::Bool(true));
    Ok(Some(Value::Object(out)))
}

/// `terminalResult(snapshot, ...)` — always throws in the original.
fn terminal_result(
    snapshot: &Value,
    _conversation_id: &Value,
    _turn_exchange_id: &Value,
) -> Result<Value, String> {
    let snapshot_is_record = is_record(snapshot);
    let message = if snapshot_is_record {
        snapshot
            .as_object()
            .and_then(|o| o.get("message"))
            .filter(|m| is_record(m))
    } else {
        None
    };
    let Some(message) = message else {
        let root_keys = if snapshot_is_record {
            // Object.keys(snapshot).sort().join(",") — UTF-16 code-unit order.
            let mut keys: Vec<Vec<u16>> = snapshot
                .as_object()
                .map(|o| o.keys().map(|k| k.encode_utf16().collect()).collect())
                .unwrap_or_default();
            keys.sort();
            keys.iter()
                .map(|u| String::from_utf16_lossy(u))
                .collect::<Vec<_>>()
                .join(",")
        } else {
            "non-object".to_string()
        };
        return Err(format!(
            "ChatGPT Web assistant document is incomplete (root={root_keys})"
        ));
    };

    let message_obj = message.as_object().unwrap();
    let author = message_obj.get("author").filter(|a| is_record(a));
    let content = message_obj.get("content").filter(|c| is_record(c));
    let parts: Vec<Value> = content
        .and_then(|c| c.as_object())
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array().cloned())
        .unwrap_or_default();

    // `?? null` — undefined AND null collapse to null.
    let nullish_to_null = |v: Option<&Value>| -> Value {
        match v {
            Some(x) if !(x.is_null() || js_values::js::is_undefined(x)) => x.clone(),
            _ => Value::Null,
        }
    };
    let role = nullish_to_null(author.and_then(|a| prop(a, "role").ok().flatten()));
    let content_type =
        nullish_to_null(content.and_then(|c| prop(c, "content_type").ok().flatten()));
    let status = nullish_to_null(prop(message, "status").ok().flatten());
    let end_turn = nullish_to_null(prop(message, "end_turn").ok().flatten());

    let mut message_keys: Vec<Vec<u16>> = message_obj
        .keys()
        .map(|k| k.encode_utf16().collect())
        .collect();
    message_keys.sort();
    let message_keys_json = js_json_stringify(&Value::Array(
        message_keys
            .iter()
            .map(|u| js_values::js::utf16_string(u))
            .collect(),
    ))?
    .unwrap_or_else(|| "[]".into());
    let part_types_json = js_json_stringify(&Value::Array(
        parts
            .iter()
            .map(|p| Value::String(js_typeof(p).into()))
            .collect(),
    ))?
    .unwrap_or_else(|| "[]".into());

    let summary = format!(
        "{{\"messageKeys\":{},\"role\":{},\"contentType\":{},\"partCount\":{},\"partTypes\":{},\"status\":{},\"endTurn\":{}}}",
        message_keys_json,
        js_json_stringify(&role)?.unwrap_or_else(|| "null".into()),
        js_json_stringify(&content_type)?.unwrap_or_else(|| "null".into()),
        parts.len(),
        part_types_json,
        js_json_stringify(&status)?.unwrap_or_else(|| "null".into()),
        js_json_stringify(&end_turn)?.unwrap_or_else(|| "null".into()),
    );
    Err(format!(
        "ChatGPT Web assistant document is incomplete ({summary})"
    ))
}

/// Re-encode one parsed SSE event into the text `decoder.ingest`
/// parses — the typed counterpart of the JS `encodeParsedEvent`
/// (`event:` line only for non-`message` events, then `data:`).
fn encode_sse_event(event: &SseEvent) -> String {
    let mut out = String::new();
    if event.event != "message" {
        out.push_str("event: ");
        out.push_str(&event.event);
        out.push('\n');
    }
    out.push_str("data: ");
    out.push_str(&event.data);
    out.push_str("\n\n");
    out
}

// ---- port -----------------------------------------------------------------------

/// Port of `parseChatGptWebDirectConversation`
/// (`open-sse/executors/chatgpt-web/browserSession.js:91`).
pub fn parse_chat_gpt_web_direct_conversation(sse_text: Value) -> Result<Value, String> {
    // `typeof sseText !== "string" || !sseText.trim()`
    let sse_units = units_of(&sse_text);
    let is_nonempty_string = js_typeof(&sse_text) == "string" && !trim_js_ws(&sse_units).is_empty();
    if !is_nonempty_string {
        return Err("ChatGPT Web direct conversation returned an empty stream".to_string());
    }

    // UTF-16 → &str for the typed delta parser (lone surrogates → U+FFFD).
    let sse_str = String::from_utf16_lossy(&sse_units);
    let events = parse_chatgpt_web_encoded_item(&sse_str);

    let mut decoder = ChatGptWebDeltaDecoder::new();
    let mut conversation_id = Value::String(String::new());
    let mut turn_exchange_id = Value::String(String::new());
    let mut latest_terminal: Option<Value> = None;

    for event in &events {
        // `isRecord(event.json)` + id capture (`json` is `Some` only for
        // valid-JSON `data:` payloads — same as the JS `event.json`).
        if let Some(json) = &event.json
            && is_record(json)
        {
            if let Ok(Some(cid)) = prop(json, "conversation_id")
                && js_typeof(cid) == "string"
            {
                conversation_id = cid.clone();
            }
            if let Ok(Some(tid)) = prop(json, "turn_exchange_id")
                && js_typeof(tid) == "string"
            {
                turn_exchange_id = tid.clone();
            }
        }

        if event.event == "delta_encoding" {
            let snapshot = decoder.snapshot();
            if let Some(t) = maybe_terminal_result(&snapshot, &conversation_id, &turn_exchange_id)?
            {
                latest_terminal = Some(t);
            }
            decoder = ChatGptWebDeltaDecoder::new();
        }

        let encoded = encode_sse_event(event);
        // `decoder.ingest` throws in JS; the typed API returns Err.
        decoder.ingest(&encoded)?;
        let snapshot = decoder.snapshot();
        if let Some(t) = maybe_terminal_result(&snapshot, &conversation_id, &turn_exchange_id)? {
            latest_terminal = Some(t);
        }
    }

    let snapshot = decoder.snapshot();
    let result =
        maybe_terminal_result(&snapshot, &conversation_id, &turn_exchange_id)?.or(latest_terminal);
    match result {
        Some(mut r) => {
            // `{...result, conversationId, turnExchangeId}` — the spread
            // overrides with the FINAL ids (same key positions).
            if let Value::Object(o) = &mut r {
                o.insert("conversationId".into(), conversation_id);
                o.insert("turnExchangeId".into(), turn_exchange_id);
            }
            Ok(r)
        }
        None => terminal_result(&snapshot, &conversation_id, &turn_exchange_id),
    }
}

/// JS `String.prototype.trim` whitespace set on UTF-16 units.
fn trim_js_ws(units: &[u16]) -> Vec<u16> {
    fn is_ws(u: u16) -> bool {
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
    let mut lo = 0;
    let mut hi = units.len();
    while lo < hi && is_ws(units[lo]) {
        lo += 1;
    }
    while hi > lo && is_ws(units[hi - 1]) {
        hi -= 1;
    }
    units[lo..hi].to_vec()
}
