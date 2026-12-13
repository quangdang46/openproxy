#![forbid(unsafe_code)]

//! Responses API format helpers — real Rust port of 9router
//! `open-sse/translator/formats/.responsesApi.orig.js` (the JS wrapper at
//! `open-sse/translator/formats/responsesApi.js` delegates the five sync
//! exports here).
//!
//! Exports:
//! - [`normalize_responses_input`] — string|array → normalized item array
//!   (empty array gets a `"..."` placeholder message; anything else →
//!   `None`, JS `null`).
//! - [`clamp_responses_call_id`] — non-string/empty ids get
//!   `call_{now}_{seq}`; strings over 64 UTF-16 units are truncated.
//! - [`coerce_responses_arguments`] — single-stringify: objects → JSON
//!   once; valid JSON strings pass through; anything else → `"{}"`.
//! - [`coerce_responses_output`] — `function_call_output.output` must be
//!   a string — never null/object.
//! - [`convert_responses_api_format`] — Responses API body
//!   (`{input, instructions, …}`) → chat-completions `{messages, …}`.
//!
//! `serde_json::Value` is kept in the signatures deliberately: request
//! bodies, input items and content parts are genuinely heterogeneous
//! wire JSON (plan §2.3 passthrough exception). The JS-semantics engine
//! (marker objects, `js_typeof`, UTF-16 wire strings) is gone from the
//! default build — semantics below are plain-JSON.
//!
//! `tests/unit.rs` covers the domain semantics the corpus under-covers
//! (message grouping, tool-call coalescing, content mapping).
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md):
//! - **Plain-JSON truthiness/typeof.** `null`/`false`/`0`/`""` are
//!   falsy; arrays and objects are truthy. Wire-marker objects
//!   (`{"$undefined":true}`, `{"$utf16":[…]}`, `{"$num":"…"}`, …) are a
//!   ordinary objects (truthy, `"[object Object]"` when stringified).
//! - **Strings are UTF-8 `&str`/`String`.** JS iterates by UTF-16 code
//!   unit; lengths/truncation/`trim` that the original measured in code
//!   units use `encode_utf16()` where observable (call-id length cap,
//!   `input.trim()`), so lone-surrogate edge cases cannot occur.
//! - **`undefined` is unrepresentable.** JS `undefined` results
//!   (`normalizeResponsesInput` on non-string/non-array, missing
//!   `content`/`role`/`arguments` props) surface as `None`/absent keys;
//!   JSON `null` stays `null`.
//! - **Errors are `String`s** carrying the JS `TypeError` message
//!   (e.g. `Cannot read properties of null (reading 'input')`).
//! - **`clamp_responses_call_id` takes `now_ms` explicitly.** The JS
//!   wrapper resolves `Date.now()`; the per-process sequence counter
//!   mirrors `responsesCallIdSeq` (module-level, shared across calls).
//!
//! ## Transition artifacts
//!
//! `js/9router/open-sse/translator/formats/responsesApi.js` keep working
//! during the JS→Rust transition. They are slated for deletion — see
//! the feature comment in `Cargo.toml`.

use serde_json::{Map, Value};
use std::sync::atomic::{AtomicU64, Ordering};

/// `MAX_RESPONSES_CALL_ID_LEN` — strict Responses upstreams reject
/// overlong call_ids with InputValidationError (#393).
pub const MAX_RESPONSES_CALL_ID_LEN: usize = 64;

/// `call_{now}_{seq}` fallback ids share one `now` when a batch is
/// sanitized in a tight loop — a per-process sequence keeps
/// same-millisecond ids unique (mirrors `responsesCallIdSeq`).
static RESPONSES_CALL_ID_SEQ: AtomicU64 = AtomicU64::new(0);

// ---------- plain-JSON JS-semantics helpers ----------

/// JS truthiness over plain JSON (`undefined` unrepresentable).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `v[key]` with JS semantics for plain JSON: `null` throws the V8
/// TypeError; primitives/arrays yield `undefined` (`None`).
fn prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match v {
        Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
        Value::Object(m) => Ok(m.get(key)),
        _ => Ok(None),
    }
}

/// `String(v)` / template ToString for plain JSON.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Whether `k` is a canonical JS array-index key (`"0"`..`"4294967294"`,
/// no leading zeros except `"0"` itself).
fn is_array_index_key(k: &str) -> Option<u32> {
    if k.is_empty() || k.len() > 10 || !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if k.len() > 1 && k.starts_with('0') {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    (n < u32::MAX as u64).then_some(n as u32)
}

/// JS object key order: canonical integer indices ascending first,
/// then remaining string keys in insertion order.
fn js_key_order(m: &Map<String, Value>) -> Vec<&str> {
    let mut indexed: Vec<(u32, &str)> = Vec::new();
    let mut rest: Vec<&str> = Vec::new();
    for k in m.keys() {
        match is_array_index_key(k) {
            Some(n) => indexed.push((n, k.as_str())),
            None => rest.push(k.as_str()),
        }
    }
    indexed.sort_by_key(|(n, _)| *n);
    indexed.into_iter().map(|(_, k)| k).chain(rest).collect()
}

/// `JSON.stringify(value)` for plain JSON — JS key ordering and number
/// formatting; strings via serde_json (same escaping for the JSON
/// domain). Never fails on plain JSON.
fn js_json_stringify(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                out.push_str(&js_values::js::number_to_string(f));
            } else {
                out.push_str("null");
            }
        }
        Value::String(s) => {
            // serde_json string escaping matches JSON.stringify for the
            // representable domain (control chars, quote, backslash).
            out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
        }
        Value::Array(items) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                js_json_stringify(it, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, k) in js_key_order(m).into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into()));
                out.push(':');
                js_json_stringify(&m[k], out);
            }
            out.push('}');
        }
    }
}

fn stringify(v: &Value) -> String {
    let mut s = String::new();
    js_json_stringify(v, &mut s);
    s
}

/// `JSON.parse(s)` validity — spec-level syntax check. serde_json
/// rejects out-of-range numbers (`1e999`) while JS parses them as
/// ±Infinity, so this mirrors `JSON.parse` acceptance, not serde.
fn json_parse_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0usize;
    fn ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | 0x09 | 0x0A | 0x0D) {
            *i += 1;
        }
    }
    fn value(b: &[u8], i: &mut usize) -> bool {
        ws(b, i);
        if *i >= b.len() {
            return false;
        }
        match b[*i] {
            b'{' => {
                *i += 1;
                ws(b, i);
                if *i < b.len() && b[*i] == b'}' {
                    *i += 1;
                    return true;
                }
                loop {
                    ws(b, i);
                    if !jstring(b, i) {
                        return false;
                    }
                    ws(b, i);
                    if *i >= b.len() || b[*i] != b':' {
                        return false;
                    }
                    *i += 1;
                    if !value(b, i) {
                        return false;
                    }
                    ws(b, i);
                    if *i >= b.len() {
                        return false;
                    }
                    match b[*i] {
                        b',' => {
                            *i += 1;
                        }
                        b'}' => {
                            *i += 1;
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
            b'[' => {
                *i += 1;
                ws(b, i);
                if *i < b.len() && b[*i] == b']' {
                    *i += 1;
                    return true;
                }
                loop {
                    if !value(b, i) {
                        return false;
                    }
                    ws(b, i);
                    if *i >= b.len() {
                        return false;
                    }
                    match b[*i] {
                        b',' => {
                            *i += 1;
                        }
                        b']' => {
                            *i += 1;
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
            b'"' => jstring(b, i),
            b't' => lit(b, i, b"true"),
            b'f' => lit(b, i, b"false"),
            b'n' => lit(b, i, b"null"),
            _ => jnumber(b, i),
        }
    }
    fn lit(b: &[u8], i: &mut usize, w: &[u8]) -> bool {
        if b.len() - *i >= w.len() && &b[*i..*i + w.len()] == w {
            *i += w.len();
            true
        } else {
            false
        }
    }
    fn jnumber(b: &[u8], i: &mut usize) -> bool {
        let st = *i;
        if *i < b.len() && b[*i] == b'-' {
            *i += 1;
        }
        if *i >= b.len() {
            return false;
        }
        if b[*i] == b'0' {
            *i += 1;
        } else if b[*i].is_ascii_digit() {
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
        } else {
            return false;
        }
        if *i < b.len() && b[*i] == b'.' {
            *i += 1;
            let ds = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i == ds {
                return false;
            }
        }
        if *i < b.len() && matches!(b[*i], b'e' | b'E') {
            *i += 1;
            if *i < b.len() && matches!(b[*i], b'+' | b'-') {
                *i += 1;
            }
            let es = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i == es {
                return false;
            }
        }
        *i > st
    }
    fn jstring(b: &[u8], i: &mut usize) -> bool {
        if *i >= b.len() || b[*i] != b'"' {
            return false;
        }
        *i += 1;
        while *i < b.len() {
            match b[*i] {
                b'"' => {
                    *i += 1;
                    return true;
                }
                0x5C => {
                    *i += 1;
                    if *i >= b.len() {
                        return false;
                    }
                    match b[*i] {
                        b'"' | 0x5C | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => *i += 1,
                        b'u' => {
                            *i += 1;
                            if *i + 4 > b.len()
                                || !b[*i..*i + 4].iter().all(|c| c.is_ascii_hexdigit())
                            {
                                return false;
                            }
                            *i += 4;
                        }
                        _ => return false,
                    }
                }
                c if c < 0x20 => return false,
                _ => *i += 1,
            }
        }
        false
    }
    if !value(b, &mut i) {
        return false;
    }
    ws(b, &mut i);
    i == b.len()
}

fn set(m: &mut Map<String, Value>, k: &str, v: Value) {
    m.insert(k.to_string(), v);
}

// ---------- exports ----------

/// `normalizeResponsesInput(input)` — `Some(array)` or `None` (JS
/// `null`). Accepts a string or an array; an empty array is treated
/// like an empty string (providers require ≥1 user message, #389).
pub fn normalize_responses_input(input: &Value) -> Option<Value> {
    fn placeholder_item() -> Value {
        let mut item = Map::new();
        set(&mut item, "type", Value::String("input_text".into()));
        set(&mut item, "text", Value::String("...".into()));
        Value::Object(item)
    }
    fn message(content: Vec<Value>) -> Value {
        let mut msg = Map::new();
        set(&mut msg, "type", Value::String("message".into()));
        set(&mut msg, "role", Value::String("user".into()));
        set(&mut msg, "content", Value::Array(content));
        Value::Object(msg)
    }
    match input {
        Value::String(s) => {
            let text = if s.trim().is_empty() {
                "...".to_string()
            } else {
                s.clone()
            };
            let mut item = Map::new();
            set(&mut item, "type", Value::String("input_text".into()));
            set(&mut item, "text", Value::String(text));
            Some(Value::Array(vec![message(vec![Value::Object(item)])]))
        }
        Value::Array(a) => {
            if a.is_empty() {
                Some(Value::Array(vec![message(vec![placeholder_item()])]))
            } else {
                Some(input.clone())
            }
        }
        _ => None,
    }
}

/// `clampResponsesCallId(id, now)`.
///
/// `now` is the caller-resolved timestamp in milliseconds (the JS
/// wrapper passes `Date.now()`; recorded cases used the pinned clock).
/// Non-string or empty `id` → `call_{now}_{seq}` with a per-process
/// sequence; strings longer than [`MAX_RESPONSES_CALL_ID_LEN`] UTF-16
/// units are truncated to it.
pub fn clamp_responses_call_id(id: &Value, now_ms: f64) -> String {
    if let Value::String(s) = id
        && !s.is_empty()
    {
        let units: Vec<u16> = s.encode_utf16().collect();
        if units.len() <= MAX_RESPONSES_CALL_ID_LEN {
            return s.clone();
        }
        return String::from_utf16_lossy(&units[..MAX_RESPONSES_CALL_ID_LEN]);
    }
    let seq = RESPONSES_CALL_ID_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    format!("call_{}_{}", js_values::js::number_to_string(now_ms), seq)
}

/// `coerceResponsesArguments(value)` — objects → JSON once; valid JSON
/// strings pass through untouched; anything else → `"{}"`.
pub fn coerce_responses_arguments(value: &Value) -> Value {
    if matches!(value, Value::Null) {
        return Value::String("{}".into());
    }
    if let Value::String(s) = value {
        if s.is_empty() {
            return Value::String("{}".into());
        }
        return if json_parse_ok(s) {
            value.clone()
        } else {
            Value::String("{}".into())
        };
    }
    Value::String(stringify(value))
}

/// `coerceResponsesOutput(value)` — `function_call_output.output` must
/// be a string. Arrays map each element through `c?.text ??
/// JSON.stringify(c)` then join; other non-strings go through
/// `JSON.stringify` (plain JSON never throws → no `String(c)` path).
pub fn coerce_responses_output(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(s.clone()),
        Value::Null => Value::String(String::new()),
        Value::Array(items) => {
            let mut out = String::new();
            for c in items {
                // c?.text — primitives yield undefined → JSON.stringify(c)
                let text = match c {
                    Value::Object(m) => m.get("text").filter(|t| !matches!(t, Value::Null)),
                    _ => None,
                };
                match text {
                    Some(t) => out.push_str(&js_to_string(t)),
                    None => out.push_str(&stringify(c)),
                }
            }
            Value::String(out)
        }
        other => Value::String(stringify(other)),
    }
}

/// `convertResponsesApiFormat(body)` — Responses API body →
/// chat-completions `{messages, …}`. `body.input` falsy → `body`
/// unchanged; `body` `null` reproduces the JS TypeError.
pub fn convert_responses_api_format(body: &Value) -> Result<Value, String> {
    let input_v = prop(body, "input")?;
    if !input_v.is_some_and(truthy) {
        return Ok(body.clone());
    }
    let input_v = input_v.expect("checked truthy");

    let Some(items_v) = normalize_responses_input(input_v) else {
        return Ok(body.clone());
    };
    let Value::Array(items) = items_v else {
        return Ok(body.clone());
    };

    // result = {...body}; result.messages = []
    // Only objects carry a truthy `.input`; spread clones own props.
    let mut result_map: Map<String, Value> = match body {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    set(&mut result_map, "messages", Value::Array(Vec::new()));

    // if (body.instructions) push system message
    if let Some(ins) = prop(body, "instructions")?
        && truthy(ins)
    {
        let mut sys = Map::new();
        set(&mut sys, "role", Value::String("system".into()));
        set(&mut sys, "content", ins.clone());
        if let Some(Value::Array(msgs)) = result_map.get_mut("messages") {
            msgs.push(Value::Object(sys));
        }
    }

    let mut current_assistant: Option<Value> = None;
    let mut pending_tool_results: Vec<Value> = Vec::new();

    for item in &items {
        // const itemType = item.type || (item.role ? "message" : null)
        // property reads throw on null items
        let t = prop(item, "type")?;
        let item_type: Value = match t {
            Some(tv) if truthy(tv) => tv.clone(),
            _ => {
                let r = prop(item, "role")?;
                if r.is_some_and(truthy) {
                    Value::String("message".into())
                } else {
                    Value::Null
                }
            }
        };
        let is = |s: &str| item_type == Value::String(s.into());

        if is("message") {
            if let Some(a) = current_assistant.take() {
                push_msg(&mut result_map, a);
            }
            for tr in pending_tool_results.drain(..) {
                push_msg(&mut result_map, tr);
            }
            // content mapping
            let content_v = prop(item, "content")?.cloned();
            let content_out: Value = match content_v {
                Some(Value::Array(parts)) => {
                    let mut out = Vec::new();
                    for c in &parts {
                        let ct = prop(c, "type")?;
                        let ct_s = ct.and_then(Value::as_str);
                        match ct_s {
                            Some("input_text") | Some("output_text") => {
                                let mut m = Map::new();
                                set(&mut m, "type", Value::String("text".into()));
                                set(
                                    &mut m,
                                    "text",
                                    prop(c, "text")?.cloned().unwrap_or(Value::Null),
                                );
                                out.push(Value::Object(m));
                            }
                            Some("input_image") => {
                                // url = c.image_url || c.file_id || ""
                                let iu = match prop(c, "image_url")? {
                                    Some(v) if truthy(v) => v.clone(),
                                    _ => match prop(c, "file_id")? {
                                        Some(v) if truthy(v) => v.clone(),
                                        _ => Value::String(String::new()),
                                    },
                                };
                                let det = match prop(c, "detail")? {
                                    Some(v) if truthy(v) => v.clone(),
                                    _ => Value::String("auto".into()),
                                };
                                let mut iu_m = Map::new();
                                set(&mut iu_m, "url", iu);
                                set(&mut iu_m, "detail", det);
                                let mut m = Map::new();
                                set(&mut m, "type", Value::String("image_url".into()));
                                set(&mut m, "image_url", Value::Object(iu_m));
                                out.push(Value::Object(m));
                            }
                            _ => out.push(c.clone()),
                        }
                    }
                    Value::Array(out)
                }
                other => other.unwrap_or(Value::Null),
            };
            let mut msg = Map::new();
            set(
                &mut msg,
                "role",
                prop(item, "role")?.cloned().unwrap_or(Value::Null),
            );
            set(&mut msg, "content", content_out);
            push_msg(&mut result_map, Value::Object(msg));
        } else if is("function_call") {
            if current_assistant.is_none() {
                let mut am = Map::new();
                set(&mut am, "role", Value::String("assistant".into()));
                set(&mut am, "content", Value::Null);
                set(&mut am, "tool_calls", Value::Array(Vec::new()));
                current_assistant = Some(Value::Object(am));
            }
            // skip nameless: !item.name || typeof !== "string" || trim === ""
            let name_v = prop(item, "name")?;
            let name_ok = match name_v {
                Some(Value::String(n)) => !n.trim().is_empty(),
                _ => false,
            };
            if !name_ok {
                continue;
            }
            let mut f = Map::new();
            if let Some(n) = name_v {
                set(&mut f, "name", n.clone());
            }
            if let Some(a) = prop(item, "arguments")? {
                set(&mut f, "arguments", a.clone());
            }
            let mut tc = Map::new();
            if let Some(cid) = prop(item, "call_id")? {
                set(&mut tc, "id", cid.clone());
            }
            set(&mut tc, "type", Value::String("function".into()));
            set(&mut tc, "function", Value::Object(f));
            if let Some(Value::Object(am)) = current_assistant.as_mut()
                && let Some(Value::Array(calls)) = am.get_mut("tool_calls")
            {
                calls.push(Value::Object(tc));
            }
        } else if is("function_call_output") {
            if let Some(a) = current_assistant.take() {
                push_msg(&mut result_map, a);
            }
            let content = match prop(item, "output")?.cloned() {
                Some(o @ Value::String(_)) => o,
                Some(o) => Value::String(stringify(&o)),
                // JSON.stringify(undefined) → undefined → dropped on
                // serialization; unrepresentable → use null? JS emits
                // `content: undefined` which JSON drops the key for.
                // We omit the key entirely below.
                None => Value::Null,
            };
            let mut tr = Map::new();
            set(&mut tr, "role", Value::String("tool".into()));
            if let Some(cid) = prop(item, "call_id")? {
                set(&mut tr, "tool_call_id", cid.clone());
            }
            if !matches!(content, Value::Null) || prop(item, "output")?.is_some() {
                set(&mut tr, "content", content);
            }
            pending_tool_results.push(Value::Object(tr));
        } else if is("reasoning") {
            continue;
        }
        // other itemTypes fall through (skipped)
    }

    if let Some(a) = current_assistant.take() {
        push_msg(&mut result_map, a);
    }
    for tr in pending_tool_results {
        push_msg(&mut result_map, tr);
    }

    // delete result.input/instructions/include/prompt_cache_key/store/reasoning
    for k in [
        "input",
        "instructions",
        "include",
        "prompt_cache_key",
        "store",
        "reasoning",
    ] {
        result_map.shift_remove(k);
    }
    Ok(Value::Object(result_map))
}

fn push_msg(result_map: &mut Map<String, Value>, msg: Value) {
    if let Some(Value::Array(msgs)) = result_map.get_mut("messages") {
        msgs.push(msg);
    }
}

//
// (GOAL.md directive 4). Pure-Rust consumers depend on this crate
// the shared `rustAnythingWireInit` export collision when several crates
// are compiled into one cdylib.
