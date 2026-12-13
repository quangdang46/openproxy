#![forbid(unsafe_code)]

//! Port of the pure synchronous helpers in `open-sse/services/combo.js`:
//! `detectRequiredCapabilities`, `isZeroContentResponse`,
//! `getComboModelsFromData` (+ private `trailingUserItems`).
//!
//! not-wired: `reorderByCapabilities` (needs `getCapabilitiesForModel` per
//! model), `getRotatedModels`/`resetComboRotation`/`normalizeStickyLimit`/
//! `rotateModelsFromIndex` (stateful `comboRotationState` Map +
//! `clearStickyComboSession`), `peekComboResponse`/`handleComboChat`/
//! `handleFusionChat` (streams/async orchestration).

use serde_json::{Map, Value};

// ---- shared JS-semantics helpers (same conventions as sibling crates) ---------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// UTF-16-unit equality against an ASCII literal.
fn units_is(u: &[u16], s: &str) -> bool {
    u.len() == s.len() && u.iter().copied().eq(s.encode_utf16())
}

/// `v === "literal"` — strict equality, string type required.
fn is_str(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && js_values::js::string_units(v).is_some_and(|u| units_is(&u, s))
}

const JS_WS_UNITS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_ws(u: u16) -> bool {
    JS_WS_UNITS.contains(&u)
}

/// `String.prototype.trim` on UTF-16 units → surviving unit count.
fn trim_unit_len(units: &[u16]) -> usize {
    let start = units
        .iter()
        .position(|u| !is_js_ws(*u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_js_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    end.saturating_sub(start)
}

/// UTF-16 substring search (`String.prototype.includes` / `indexOf`).
fn units_contains(haystack: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn units_starts_with(units: &[u16], prefix: &str) -> bool {
    let p: Vec<u16> = prefix.encode_utf16().collect();
    units.len() >= p.len() && units[..p.len()] == p[..]
}

/// `String(v)` for the JSON-representable subset (used by the data-URI
/// regex path and the `audio/${format}` template). Marker/class-instance
/// approximations only affect strings that can never match the ASCII
/// prefixes/regexes these values feed — documented in the spec.
fn js_to_string(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "undefined".into(),
        "object" => {
            if v.is_null() {
                "null".into()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$date").is_some() {
                "Invalid Date".into()
            } else if marker(v, "$map").is_some() {
                "[object Map]".into()
            } else if marker(v, "$set").is_some() {
                "[object Set]".into()
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .unwrap_or_default()
                    .to_string()
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                bytes
                    .iter()
                    .map(|b| {
                        js_values::js::as_number(b)
                            .map(|n| {
                                if !n.is_finite() {
                                    0u8
                                } else {
                                    n.trunc().rem_euclid(256.0) as u8
                                }
                            })
                            .unwrap_or(0)
                            .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                match v {
                    Value::Array(items) => items
                        .iter()
                        .map(|x| {
                            if is_nullish(x) {
                                String::new()
                            } else {
                                js_to_string(x)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                    Value::Object(_) => "[object Object]".into(),
                    _ => unreachable!(),
                }
            }
        }
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        }
        "boolean" => matches!(v, Value::Bool(true)).to_string(),
        "string" => String::from_utf16_lossy(&js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => unreachable!(),
    }
}

// ---- detectRequiredCapabilities -------------------------------------------------

/// Indices of the trailing user run: `arr.slice(i+1)` where `i` is the last
/// assistant/model position — `i = -1` (none found) maps to the WHOLE array.
/// Non-array → empty.
fn trailing_user_items(arr: Option<&Value>) -> Vec<usize> {
    let Some(Value::Array(items)) = arr else {
        return Vec::new();
    };
    if items.is_empty() {
        return Vec::new();
    }
    let mut i = items.len();
    let mut found = false;
    while i > 0 {
        i -= 1;
        let role = items[i].as_object().and_then(|o| o.get("role"));
        // `arr[i]?.role` — primitives/nullish → undefined → not assistant.
        let is_assistant = role
            .and_then(js_values::js::string_units)
            .is_some_and(|u| units_is(&u, "assistant") || units_is(&u, "model"));
        if is_assistant {
            found = true;
            break;
        }
    }
    let start = if found { i + 1 } else { 0 };
    (start..items.len()).collect()
}

/// `addByMime(mime)` — typeof string guard, then prefix/exact checks in
/// JS else-if order.
fn add_by_mime(required: &mut Vec<String>, mime: &Value) {
    if js_typeof(mime) != "string" {
        return;
    }
    let units = js_values::js::string_units(mime).unwrap_or_default();
    if units_starts_with(&units, "image/") {
        push_cap(required, "vision");
    } else if units_is(&units, "application/pdf") {
        push_cap(required, "pdf");
    } else if units_starts_with(&units, "audio/") {
        push_cap(required, "audioInput");
    } else if units_starts_with(&units, "video/") {
        push_cap(required, "videoInput");
    }
}

fn push_cap(required: &mut Vec<String>, cap: &str) {
    if !required.iter().any(|c| c == cap) {
        required.push(cap.to_string());
    }
}

/// `/^data:([^;,]+)/` on the UTF-16 units of an already-`String()`-coerced
/// value → capture group, or None.
fn data_uri_capture(units: &[u16]) -> Option<String> {
    const DATA: &[u16] = &[0x64, 0x61, 0x74, 0x61, 0x3a]; // "data:"
    if units.len() <= DATA.len() || !units.starts_with(DATA) {
        return None;
    }
    let mut end = DATA.len();
    while end < units.len() && units[end] != 0x3b && units[end] != 0x2c {
        end += 1;
    }
    if end == DATA.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&units[DATA.len()..end]))
}

/// `String(v).match(/^data:([^;,]+)/)?.[1]` — the data-URI mime capture.
fn data_uri_mime(v: &Value) -> Option<Value> {
    let s = js_to_string(v);
    let units: Vec<u16> = s.encode_utf16().collect();
    data_uri_capture(&units).map(Value::String)
}

fn scan_block(required: &mut Vec<String>, b: &Value) {
    if is_nullish(b) || js_typeof(b) != "object" {
        return;
    }
    let t = safe_prop(b, "type");
    let is_t = |name: &str| t.is_some_and(|v| is_str(v, name));
    if is_t("image_url") || is_t("image") || is_t("input_image") {
        push_cap(required, "vision");
    }
    if is_t("input_audio") || is_t("audio_url") || is_t("audio") {
        push_cap(required, "audioInput");
    }
    if is_t("input_video") || is_t("video_url") || is_t("video") {
        push_cap(required, "videoInput");
    }
    if is_t("file") || is_t("document") || is_t("input_file") {
        // fmime resolution order: input_audio.format → file.file_data →
        // source.media_type → source.data.
        let fmime = {
            let format = safe_prop(b, "input_audio").and_then(|x| safe_prop(x, "format"));
            if format.is_some_and(js_truthy) {
                // `audio/${format}` — template ToString coercion.
                let f = format.map(js_to_string).unwrap_or_default();
                Some(Value::String(format!("audio/{f}")))
            } else {
                let file_data = safe_prop(b, "file").and_then(|x| safe_prop(x, "file_data"));
                if file_data.is_some_and(js_truthy) {
                    data_uri_mime(file_data.unwrap())
                } else {
                    let media_type =
                        safe_prop(b, "source").and_then(|x| safe_prop(x, "media_type"));
                    if media_type.is_some_and(js_truthy) {
                        media_type.cloned()
                    } else {
                        let data = safe_prop(b, "source").and_then(|x| safe_prop(x, "data"));
                        if data.is_some_and(js_truthy) {
                            data_uri_mime(data.unwrap())
                        } else {
                            None
                        }
                    }
                }
            }
        };
        match fmime {
            Some(m) if js_truthy(&m) => add_by_mime(required, &m),
            _ => push_cap(required, "pdf"),
        }
    }
    // gemini parts: inlineData/fileData carry a mime (`||` first truthy).
    let inline = safe_prop(b, "inlineData").and_then(|x| safe_prop(x, "mimeType"));
    let mime = if inline.is_some_and(js_truthy) {
        inline.cloned()
    } else {
        safe_prop(b, "fileData")
            .and_then(|x| safe_prop(x, "mimeType"))
            .cloned()
    };
    if let Some(m) = mime {
        add_by_mime(required, &m);
    }
}

fn scan_content(required: &mut Vec<String>, content: Option<&Value>) {
    let Some(Value::Array(items)) = content else {
        return;
    };
    for b in items {
        scan_block(required, b);
    }
}

/// `att.url.match(/^data:([^;,]+)/)?.[1]` — url guaranteed string here.
fn att_url_mime(url: &Value) -> Option<Value> {
    let units = js_values::js::string_units(url)?;
    data_uri_capture(&units).map(Value::String)
}

fn scan_message(required: &mut Vec<String>, m: &Value) {
    if is_nullish(m) || js_typeof(m) != "object" {
        return;
    }
    // Ollama / Hermes images array.
    if let Some(Value::Array(images)) = safe_prop(m, "images")
        && !images.is_empty()
    {
        push_cap(required, "vision");
    }
    // Vercel AI SDK / Hermes attachments — `exp || attachments` first truthy.
    let exp = safe_prop(m, "experimental_attachments");
    let attachments = if exp.is_some_and(js_truthy) {
        exp.cloned()
    } else {
        safe_prop(m, "attachments").cloned()
    };
    if let Some(Value::Array(atts)) = attachments {
        for att in &atts {
            if !js_truthy(att) {
                continue; // `if (!att) continue`
            }
            let content_type = safe_prop(att, "contentType");
            let media_type = safe_prop(att, "mediaType");
            let url = safe_prop(att, "url");
            let mime = if content_type.is_some_and(js_truthy) {
                content_type.cloned()
            } else if media_type.is_some_and(js_truthy) {
                media_type.cloned()
            } else if url.is_some_and(|u| js_typeof(u) == "string") {
                att_url_mime(url.unwrap())
            } else {
                None
            };
            match mime {
                Some(m) if js_truthy(&m) => add_by_mime(required, &m),
                _ => {
                    let u = safe_prop(att, "url");
                    let d = safe_prop(att, "data");
                    if u.is_some_and(js_truthy) || d.is_some_and(js_truthy) {
                        push_cap(required, "vision");
                    }
                }
            }
        }
    }
    // Direct message-level modality properties (`||` first truthy).
    let iu = safe_prop(m, "image_url");
    let im = safe_prop(m, "image");
    if iu.is_some_and(js_truthy) || im.is_some_and(js_truthy) {
        push_cap(required, "vision");
    }
    let au = safe_prop(m, "audio_url");
    let am = safe_prop(m, "audio");
    if au.is_some_and(js_truthy) || am.is_some_and(js_truthy) {
        push_cap(required, "audioInput");
    }
    // Scan array content blocks, then string content for data URIs.
    let content = safe_prop(m, "content").cloned();
    scan_content(required, content.as_ref());
    if content.as_ref().is_some_and(|c| js_typeof(c) == "string") {
        let units = js_values::js::string_units(content.as_ref().unwrap()).unwrap_or_default();
        for (needle, cap) in [
            ("data:image/", "vision"),
            ("data:audio/", "audioInput"),
            ("data:application/pdf", "pdf"),
        ] {
            let n: Vec<u16> = needle.encode_utf16().collect();
            if units_contains(&units, &n) {
                push_cap(required, cap);
                break; // JS else-if chain — first match only
            }
        }
    }
}

/// `detectRequiredCapabilities(body)` → Set of capability strings.
pub fn detect_required_capabilities_value(body: Value) -> Result<Value, String> {
    let mut required: Vec<String> = Vec::new();
    if is_nullish(&body) || js_typeof(&body) != "object" {
        return Ok(set_marker(required));
    }
    // Modalities: current user turn only, per known body shape.
    for ix in trailing_user_items(safe_prop(&body, "messages")) {
        if let Some(Value::Array(items)) = safe_prop(&body, "messages") {
            scan_message(&mut required, &items[ix]);
        }
    }
    for ix in trailing_user_items(safe_prop(&body, "input")) {
        if let Some(Value::Array(items)) = safe_prop(&body, "input") {
            // `it.content` — null/undefined element throws 'content'.
            let it = &items[ix];
            if it.is_null() {
                return Err("TypeError: Cannot read properties of null (reading 'content')".into());
            }
            if is_undef(it) {
                return Err(
                    "TypeError: Cannot read properties of undefined (reading 'content')".into(),
                );
            }
            scan_content(&mut required, safe_prop(it, "content"));
        }
    }
    // `body.contents || body.request?.contents`
    let contents = {
        let c = safe_prop(&body, "contents");
        if c.is_some_and(js_truthy) {
            c.cloned()
        } else {
            safe_prop(&body, "request")
                .and_then(|r| safe_prop(r, "contents"))
                .cloned()
        }
    };
    for ix in trailing_user_items(contents.as_ref()) {
        if let Some(Value::Array(items)) = contents.as_ref() {
            // `c.parts` — null/undefined element throws 'parts'.
            let c = &items[ix];
            if c.is_null() {
                return Err("TypeError: Cannot read properties of null (reading 'parts')".into());
            }
            if is_undef(c) {
                return Err(
                    "TypeError: Cannot read properties of undefined (reading 'parts')".into(),
                );
            }
            scan_content(&mut required, safe_prop(c, "parts"));
        }
    }
    Ok(set_marker(required))
}

fn set_marker(items: Vec<String>) -> Value {
    let mut o = Map::new();
    o.insert(
        "$set".into(),
        Value::Array(items.into_iter().map(Value::String).collect()),
    );
    Value::Object(o)
}

// ---- isZeroContentResponse ---------------------------------------------------------

/// `msg?.tool_calls` array non-empty OR `msg?.function_call` truthy.
fn has_tool_calls(msg: Option<&Value>) -> bool {
    let Some(m) = msg else { return false };
    if let Some(Value::Array(tc)) = safe_prop(m, "tool_calls")
        && !tc.is_empty()
    {
        return true;
    }
    safe_prop(m, "function_call").is_some_and(js_truthy)
}

/// `content.trim().length > 0` for strings / `content.length > 0` for arrays.
fn content_has_data(content: Option<&Value>) -> bool {
    match content {
        Some(v) if js_typeof(v) == "string" => {
            let units = js_values::js::string_units(v).unwrap_or_default();
            trim_unit_len(&units) > 0
        }
        Some(Value::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

/// `c.text?.trim().length > 0` — nullish text → false; non-string
/// non-nullish → `c.text?.trim is not a function`.
fn text_block_has_data(c: &Value) -> Result<bool, String> {
    let text = safe_prop(c, "text");
    match text {
        None => Ok(false),
        Some(t) if is_nullish(t) => Ok(false),
        Some(t) if js_typeof(t) == "string" => {
            let units = js_values::js::string_units(t).unwrap_or_default();
            Ok(trim_unit_len(&units) > 0)
        }
        Some(_) => Err("TypeError: c.text?.trim is not a function".into()),
    }
}

/// `isZeroContentResponse(data)`.
pub fn is_zero_content_response_value(data: Value) -> Result<Value, String> {
    if !js_truthy(&data) || js_typeof(&data) != "object" {
        return Ok(Value::Bool(false));
    }
    // OpenAI chat format.
    if let Some(Value::Array(choices)) = safe_prop(&data, "choices") {
        if choices.is_empty() {
            return Ok(Value::Bool(true));
        }
        let choice = choices.first().cloned().unwrap_or(Value::Null);
        // `!choice` — covers missing (undefined) and all falsy.
        if !js_truthy(&choice) {
            return Ok(Value::Bool(true));
        }
        let message = safe_prop(&choice, "message");
        let delta = safe_prop(&choice, "delta");
        // `choice.message || choice.delta` — first truthy.
        let msg = if message.is_some_and(js_truthy) {
            message.cloned().unwrap_or(Value::Null)
        } else {
            delta.cloned().unwrap_or(Value::Null)
        };
        let content = safe_prop(&msg, "content");
        let has_content = content_has_data(content);
        let has_tc = has_tool_calls(Some(&msg));
        let reasoning = safe_prop(&msg, "reasoning_content");
        let has_reasoning = reasoning.is_some_and(|r| {
            js_typeof(r) == "string"
                && js_values::js::string_units(r).is_some_and(|u| trim_unit_len(&u) > 0)
        });
        let finish = safe_prop(&choice, "finish_reason");
        let is_normal = finish.is_some_and(|f| {
            is_str(f, "stop")
                || is_str(f, "length")
                || is_str(f, "tool_calls")
                || is_str(f, "function_call")
        });
        let special = finish.is_some_and(|f| is_str(f, "in_progress") || is_str(f, "incomplete"));
        if !has_content && !has_tc && !has_reasoning && (!is_normal || special) {
            return Ok(Value::Bool(true));
        }
    }
    // Anthropic messages format.
    if let Some(Value::Array(content)) = safe_prop(&data, "content") {
        let mut has_content = false;
        for c in content {
            // `c.type` — null/undefined element throws 'type'.
            if c.is_null() {
                return Err("TypeError: Cannot read properties of null (reading 'type')".into());
            }
            if is_undef(c) {
                return Err(
                    "TypeError: Cannot read properties of undefined (reading 'type')".into(),
                );
            }
            let ctype = safe_prop(c, "type");
            let mut clause = false;
            if ctype.is_some_and(|t| is_str(t, "text")) {
                clause = text_block_has_data(c)?;
            }
            if !clause && ctype.is_some_and(|t| is_str(t, "tool_use")) {
                clause = true;
            }
            if clause {
                has_content = true;
                break;
            }
        }
        let stop = safe_prop(&data, "stop_reason");
        let stop_falsy = !stop.is_some_and(js_truthy);
        let stop_special =
            stop.is_some_and(|s| is_str(s, "in_progress") || is_str(s, "incomplete"));
        if !has_content && (stop_falsy || stop_special) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

// ---- getComboModelsFromData ---------------------------------------------------------

/// `modelStr.includes("/")` — String.prototype.includes on strings,
/// Array.prototype.includes (SameValueZero) on arrays; anything else throws
/// `modelStr.includes is not a function` (V8 identifier-source text).
fn model_str_includes_slash(model_str: &Value) -> Result<bool, String> {
    match js_typeof(model_str) {
        "string" => {
            let units = js_values::js::string_units(model_str).unwrap_or_default();
            Ok(units_contains(&units, &[0x2f]))
        }
        "object" => {
            if model_str.is_null() {
                return Err(
                    "TypeError: Cannot read properties of null (reading 'includes')".into(),
                );
            }
            if let Value::Array(items) = model_str {
                // Array.prototype.includes — SameValueZero element search.
                return Ok(items.iter().any(|x| is_str(x, "/")));
            }
            Err("TypeError: modelStr.includes is not a function".into())
        }
        "undefined" => {
            Err("TypeError: Cannot read properties of undefined (reading 'includes')".into())
        }
        _ => Err("TypeError: modelStr.includes is not a function".into()),
    }
}

/// `getComboModelsFromData(modelStr, combosData)`.
pub fn get_combo_models_from_data_value(
    model_str: Value,
    combos_data: Value,
) -> Result<Value, String> {
    if model_str_includes_slash(&model_str)? {
        return Ok(Value::Null);
    }
    // `Array.isArray(combosData) ? combosData : (combosData?.combos || [])`
    let combos = if let Value::Array(items) = &combos_data {
        Value::Array(items.clone())
    } else {
        let c = safe_prop(&combos_data, "combos");
        match c {
            Some(v) if js_truthy(v) => v.clone(),
            _ => Value::Array(Vec::new()),
        }
    };
    // `combos.find(...)` — non-array combos throws `combos.find is not a
    // function`; null/undefined combosData already yielded [].
    let Value::Array(items) = combos else {
        return Err("TypeError: combos.find is not a function".into());
    };
    let mut found: Option<&Value> = None;
    for c in &items {
        // `c.name === modelStr` — null/undefined element throws 'name'.
        if c.is_null() {
            return Err("TypeError: Cannot read properties of null (reading 'name')".into());
        }
        if is_undef(c) {
            return Err("TypeError: Cannot read properties of undefined (reading 'name')".into());
        }
        let name = safe_prop(c, "name");
        if name.is_some_and(|n| strict_eq(n, &model_str)) {
            found = Some(c);
            break;
        }
    }
    let Some(combo) = found else {
        return Ok(Value::Null);
    };
    // `combo && combo.models && combo.models.length > 0` → return models.
    let models = safe_prop(combo, "models");
    match models {
        Some(m) if js_truthy(m) => {
            // `.length` — strings/arrays/typed arrays have it; plain objects
            // read an own/proto `length` prop (undefined → `> 0` false).
            let len = if js_typeof(m) == "string" {
                js_values::js::string_units(m).map(|u| u.len()).unwrap_or(0) as f64
            } else {
                match m {
                    Value::Array(a) => a.len() as f64,
                    _ if marker(m, "$bytes").is_some() || marker(m, "$buffer").is_some() => {
                        marker(m, "$bytes")
                            .or_else(|| marker(m, "$buffer"))
                            .and_then(|b| b.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0) as f64
                    }
                    _ => match safe_prop(m, "length") {
                        Some(l) => js_values::js::as_number(l).unwrap_or(f64::NAN),
                        None => f64::NAN,
                    },
                }
            };
            if len > 0.0 {
                Ok(m.clone())
            } else {
                Ok(Value::Null)
            }
        }
        _ => Ok(Value::Null),
    }
}

/// JS `===` for the values `c.name === modelStr` can produce.
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => js_values::js::string_units(a) == js_values::js::string_units(b),
        ("number", "number") => js_values::js::as_number(a) == js_values::js::as_number(b),
        ("boolean", "boolean") => {
            matches!(a, Value::Bool(x) if matches!(b, Value::Bool(y) if *x == *y))
        }
        ("bigint", "bigint") => {
            marker(a, "$bigint").and_then(|m| m.as_str())
                == marker(b, "$bigint").and_then(|m| m.as_str())
        }
        ("undefined", "undefined") => true,
        _ => a == b && (a.is_null() || is_undef(a)) && (b.is_null() || is_undef(b)),
    }
}

// Pure synchronous helpers from 9router `open-sse/services/combo.js`,
// API. Stateful/async exports (`reorderByCapabilities`,
// `getRotatedModels`/`resetComboRotation`/`normalizeStickyLimit`/
// `rotateModelsFromIndex`, `peekComboResponse`/`handleComboChat`/
// `handleFusionChat`) stay JS-side — see `src/port.rs` header.
//
// Exports (JS names in parentheses):
// - [`detect_required_capabilities`] — `detectRequiredCapabilities(body)`
//   → ordered `Vec<String>` of required capabilities (`"vision"`,
//   `"pdf"`, `"audioInput"`, `"videoInput"`). JS returned a `Set`; the
//   port already dedupes in insertion order, so `Vec` preserves it.
// - [`is_zero_content_response`] — `isZeroContentResponse(data)` →
//   `bool` (OpenAI `choices` / Anthropic `content` shapes).
// - [`get_combo_models_from_data`] — `getComboModelsFromData(modelStr,
//   combosData)` → `Option<Value>`: the matched combo's `models` value,
//   `None` where JS returned `null` (no match / empty models).
//
// ## Value-domain contract
//
// Arguments and the `models` result are `serde_json::Value` because the
// JS inputs are open-shaped request/response bodies. The engine
// wire-marker objects (`{"$undefined":…}`, `{"$utf16":…}`, `{"$num":…}`,
// `{"$set":…}`, …) as the JS values they encode — that is how the
// recorded corpus replays byte-for-byte. Plain-JSON callers simply never
// produce markers. Transport markers never leak into typed returns:
// `$set` is unwrapped to `Vec<String>`, booleans to `bool`, and `null`
// to `None`.
//
// ## Transition artifacts
//
// the JS→Rust transition. `src/{js,port}.rs` are the shared
// JS-semantics engine, compiled always — they are the port, not
// scaffold. See the feature comment in `Cargo.toml`.

/// `detectRequiredCapabilities(body)` → JS `Set` unwrapped to an
/// insertion-ordered `Vec<String>`.
pub fn detect_required_capabilities(body: &Value) -> Result<Vec<String>, String> {
    let out = detect_required_capabilities_value(body.clone())?;
    // port always returns `{"$set": [...]}` on success.
    let items = out
        .get("$set")
        .and_then(Value::as_array)
        .ok_or_else(|| "internal: detectRequiredCapabilities did not return a $set".to_string())?;
    items
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| "internal: non-string capability in $set".to_string())
        })
        .collect()
}

/// `isZeroContentResponse(data)` → `bool`.
pub fn is_zero_content_response(data: &Value) -> Result<bool, String> {
    let out = is_zero_content_response_value(data.clone())?;
    out.as_bool()
        .ok_or_else(|| "internal: isZeroContentResponse did not return a boolean".to_string())
}

/// `getComboModelsFromData(modelStr, combosData)` → the matched combo's
/// `models` value, or `None` where JS returned `null`.
pub fn get_combo_models_from_data(
    model_str: &Value,
    combos_data: &Value,
) -> Result<Option<Value>, String> {
    let out = get_combo_models_from_data_value(model_str.clone(), combos_data.clone())?;
    Ok(if out.is_null() { None } else { Some(out) })
}
