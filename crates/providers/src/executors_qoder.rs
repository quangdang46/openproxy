#![forbid(unsafe_code)]

use js_values::js::{
    is_undef, js_is_string, js_iterate, js_stringify, js_to_string, js_truthy, number_to_string,
    prop, string_text, string_units, to_number, utf16_string,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

// ─── JS coercion helpers ────────────────────────────────────────────────────

/// JS `typeof v` for the wire representation (`$`-markers revive to their
/// JS primitive/collection types).
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(o) if o.len() == 1 => {
            if o.contains_key("$utf16") {
                "string"
            } else if o.contains_key("$num") {
                "number"
            } else if o.contains_key("$bigint") {
                "bigint"
            } else if o.contains_key("$undefined") {
                "undefined"
            } else {
                "object"
            }
        }
        Value::Object(_) => "object",
    }
}

/// `typeof v === "object"` gate used by the message/content loops —
/// `!item || typeof item !== "object"` skips primitives AND null.
fn is_js_object(v: &Value) -> bool {
    js_typeof(v) == "object" && !matches!(v, Value::Null)
}

/// Strict `v === "lit"` for JS strings.
fn eq_lit(v: Option<&Value>, lit: &str) -> bool {
    match v {
        Some(x) => js_is_string(x) && string_text(x).as_deref() == Some(lit),
        None => false,
    }
}

/// Non-empty JS string check (`typeof v === "string" && v`).
fn nonempty_string(v: Option<&Value>) -> bool {
    match v {
        Some(x) => js_is_string(x) && string_text(x).is_some_and(|t| !t.is_empty()),
        None => false,
    }
}

/// Build a JS string `Value` from UTF-16 units (lone surrogates → `$utf16`).
fn units_value(units: Vec<u16>) -> Value {
    utf16_string(&units)
}

/// `a.join("\n")` for arrays of JS strings — concat UTF-16 units.
fn join_strings(items: &[Value], sep: &str) -> Value {
    let sep_units: Vec<u16> = sep.encode_utf16().collect();
    let mut out: Vec<u16> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.extend(&sep_units);
        }
        if let Some(units) = string_units(item) {
            out.extend(units);
        } else if let Value::String(s) = item {
            out.extend(s.encode_utf16());
        }
    }
    units_value(out)
}

/// Collect UTF-16 units of a JS string value.
fn units_of(v: &Value) -> Vec<u16> {
    string_units(v).unwrap_or_default()
}

// ─── sha256 helpers (node:crypto createHash("sha256")) ─────────────────────

/// V8 `Hash.update` data-argument TypeError text.
fn update_arg_error(v: &Value) -> String {
    let received = match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => format!("type boolean ({b})"),
        Value::Number(n) => format!(
            "type number ({})",
            number_to_string(n.as_f64().unwrap_or(f64::NAN))
        ),
        Value::String(_) => "an instance of Object".to_string(),
        Value::Array(_) => "an instance of Array".to_string(),
        Value::Object(o) if o.len() == 1 => {
            if o.contains_key("$utf16") {
                unreachable!("$utf16 is a string")
            } else if o.contains_key("$num") {
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(f64::NAN);
                format!("type number ({})", number_to_string(n))
            } else if o.contains_key("$bigint") {
                "an instance of BigInt".to_string()
            } else if o.contains_key("$undefined") {
                "undefined".to_string()
            } else if o.contains_key("$date") {
                "an instance of Date".to_string()
            } else if o.contains_key("$map") {
                "an instance of Map".to_string()
            } else if o.contains_key("$set") {
                "an instance of Set".to_string()
            } else if o.contains_key("$bytes") {
                "an instance of Object".to_string()
            } else if o.contains_key("$buffer") {
                "an instance of ArrayBuffer".to_string()
            } else {
                "an instance of Object".to_string()
            }
        }
        Value::Object(_) => "an instance of Object".to_string(),
    };
    format!(
        "The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received {received}"
    )
}

/// What `Hash.update(v)` accepts: UTF-8 bytes of a JS string, or raw bytes of
/// a Uint8Array (`$bytes`). Everything else is the V8 TypeError above.
fn update_bytes(v: &Value) -> Result<Vec<u8>, String> {
    if let Some(units) = string_units(v) {
        return Ok(String::from_utf16_lossy(&units).into_bytes());
    }
    if let Value::String(s) = v {
        return Ok(s.clone().into_bytes());
    }
    if let Value::Object(o) = v
        && o.len() == 1
        && let Some(bytes) = o.get("$bytes").and_then(|x| x.as_array())
    {
        return Ok(bytes
            .iter()
            .filter_map(|b| b.as_u64().and_then(|n| u8::try_from(n).ok()))
            .collect());
    }
    Err(update_arg_error(v))
}

struct Sha256Ctx(Sha256);

impl Sha256Ctx {
    fn new() -> Self {
        Self(Sha256::new())
    }
    fn update(&mut self, v: &Value) -> Result<(), String> {
        self.0.update(update_bytes(v)?);
        Ok(())
    }
    fn update_str(&mut self, s: &str) {
        self.0.update(s.as_bytes());
    }
    fn hex16(&self) -> String {
        let digest = self.0.clone().finalize();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        hex[..16].to_string()
    }
}

/// `String(p ?? "")` for stableHash parts.
fn string_or_empty(v: &Value) -> String {
    if matches!(v, Value::Null) || is_undef(v) {
        String::new()
    } else {
        js_to_string(v)
    }
}

/// Whether `v` (deep) contains a `$bigint` marker — `JSON.stringify` throws on
/// BigInt anywhere in the structure.
fn contains_bigint(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            o.len() == 1 && o.contains_key("$bigint") || o.values().any(contains_bigint)
        }
        Value::Array(items) => items.iter().any(contains_bigint),
        _ => false,
    }
}

// ─── Ports ──────────────────────────────────────────────────────────────────

/// Port of `normalizeMessages` (`qoder.js:59`).
pub fn normalize_messages(messages: serde_json::Value) -> Result<serde_json::Value, String> {
    let Value::Array(items) = &messages else {
        return Ok(json!({ "messages": [], "systemText": "" }));
    };
    if items.is_empty() {
        return Ok(json!({ "messages": [], "systemText": "" }));
    }
    let mut system_parts: Vec<Value> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    for msg in items {
        if !is_js_object(msg) {
            continue;
        }
        if eq_lit(prop(msg, "role"), "system") {
            let text = extract_text(prop(msg, "content").cloned().unwrap_or(Value::Null))?;
            if js_truthy(&text) {
                system_parts.push(text);
            }
            continue;
        }
        // const cloned = { ...msg }; cloned.content = normalizeContent(...)
        let mut cloned = spread_clone(msg);
        let normalized = normalize_content(prop(msg, "content").cloned().unwrap_or(Value::Null))?;
        if let Value::Object(o) = &mut cloned {
            o.insert("content".to_string(), normalized);
        }
        out.push(cloned);
    }
    // systemParts.join("\n\n")
    let system_text = join_strings(&system_parts, "\n\n");
    Ok(json!({ "messages": out, "systemText": system_text }))
}

/// `{ ...msg }` — own enumerable props; arrays → index-keyed object;
/// collection markers (Map/Set/Date/ArrayBuffer) → `{}`; Uint8Array → indices.
fn spread_clone(msg: &Value) -> Value {
    match msg {
        Value::Object(o) if o.len() == 1 => {
            if o.contains_key("$map")
                || o.contains_key("$set")
                || o.contains_key("$date")
                || o.contains_key("$buffer")
            {
                return json!({});
            }
            if let Some(bytes) = o.get("$bytes").and_then(|x| x.as_array()) {
                let mut m = Map::new();
                for (i, b) in bytes.iter().enumerate() {
                    m.insert(i.to_string(), b.clone());
                }
                return Value::Object(m);
            }
            msg.clone()
        }
        Value::Array(items) => {
            let mut m = Map::new();
            for (i, item) in items.iter().enumerate() {
                m.insert(i.to_string(), item.clone());
            }
            Value::Object(m)
        }
        _ => msg.clone(),
    }
}

/// Port of `normalizeContent` (`qoder.js:95`).
pub fn normalize_content(content: serde_json::Value) -> Result<serde_json::Value, String> {
    if js_is_string(&content) {
        return Ok(content);
    }
    if matches!(content, Value::Null) || is_undef(&content) {
        return Ok(Value::String(String::new()));
    }
    let Value::Array(items) = &content else {
        return Ok(Value::String(js_to_string(&content)));
    };

    let mut blocks: Vec<Value> = Vec::new();
    let mut text_parts: Vec<Value> = Vec::new();
    let mut has_image = false;

    // pushText closure: texts go to textParts until the first image lands.
    macro_rules! push_text {
        ($text:expr) => {{
            let t = $text;
            if js_truthy(&t) {
                if has_image || !blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": t }));
                } else {
                    text_parts.push(t);
                }
            }
        }};
    }

    for item in items {
        if !is_js_object(item) {
            continue;
        }
        // imageUrlOf(item) when item.type === "image_url"
        let image_url = if eq_lit(prop(item, "type"), "image_url") {
            let iu = prop(item, "image_url");
            if nonempty_string(iu) {
                iu.and_then(string_text).unwrap_or_default()
            } else {
                match iu.and_then(|x| prop(x, "url")) {
                    Some(u) if nonempty_string(Some(u)) => string_text(u).unwrap_or_default(),
                    _ => String::new(),
                }
            }
        } else {
            String::new()
        };
        if !image_url.is_empty() {
            blocks.push(json!({
                "type": "image_url",
                "image_url": { "url": image_url }
            }));
            has_image = true;
            continue;
        }
        if eq_lit(prop(item, "type"), "image")
            && let Some(src) = prop(item, "source").filter(|s| js_truthy(s))
        {
            // Claude image block → image_url.
            let src_type_base64 = eq_lit(prop(src, "type"), "base64");
            let src_data = prop(src, "data").cloned().unwrap_or(Value::Null);
            let url = if src_type_base64 && js_truthy(&src_data) {
                let mime = match prop(src, "media_type") {
                    Some(m) if js_truthy(m) => js_to_string(m),
                    _ => "image/png".to_string(),
                };
                format!("data:{};base64,{}", mime, js_to_string(&src_data))
            } else {
                match prop(src, "url") {
                    Some(u) if nonempty_string(Some(u)) => string_text(u).unwrap_or_default(),
                    _ => String::new(),
                }
            };
            if !url.is_empty() {
                blocks.push(json!({
                    "type": "image_url",
                    "image_url": { "url": url }
                }));
                has_image = true;
            }
            continue;
        }
        if eq_lit(prop(item, "type"), "file") {
            // item.file?.filename || item.file?.name || "file"
            let file = prop(item, "file");
            let name = [
                file.and_then(|f| prop(f, "filename")),
                file.and_then(|f| prop(f, "name")),
            ]
            .into_iter()
            .flatten()
            .find(|v| js_truthy(v))
            .map(js_to_string)
            .unwrap_or_else(|| "file".to_string());
            push_text!(Value::String(format!(
                "[file omitted: {name} — Qoder reads documents via its file API, not inlined bytes]"
            )));
            continue;
        }
        if eq_lit(prop(item, "type"), "document") {
            let name = match prop(item, "title") {
                Some(t) if js_truthy(t) => js_to_string(t),
                _ => "document".to_string(),
            };
            push_text!(Value::String(format!(
                "[file omitted: {name} — Qoder reads documents via its file API, not inlined bytes]"
            )));
            continue;
        }
        if let Some(t) = prop(item, "text")
            && nonempty_string(Some(t))
        {
            push_text!(t.clone());
        }
    }

    if !has_image {
        return Ok(join_strings(&text_parts, "\n"));
    }
    if !text_parts.is_empty() {
        let joined = join_strings(&text_parts, "\n");
        blocks.insert(0, json!({ "type": "text", "text": joined }));
    }
    Ok(Value::Array(blocks))
}

/// Port of `extractText` (`qoder.js:149`).
pub fn extract_text(content: serde_json::Value) -> Result<serde_json::Value, String> {
    if js_is_string(&content) {
        return Ok(content);
    }
    if matches!(content, Value::Null) || is_undef(&content) {
        return Ok(Value::String(String::new()));
    }
    if let Value::Array(items) = &content {
        // Both JS branches reduce to: push item.text when it is a string
        // (the `type === "text"` check is subsumed by the else-if).
        let mut parts: Vec<Value> = Vec::new();
        for item in items {
            if !is_js_object(item) {
                continue;
            }
            if let Some(t) = prop(item, "text")
                && js_is_string(t)
            {
                parts.push(t.clone());
            }
        }
        return Ok(join_strings(
            &parts, "
",
        ));
    }
    Ok(Value::String(js_to_string(&content)))
}

/// Port of `lastUserText` (`qoder.js:168`).
pub fn last_user_text(messages: serde_json::Value) -> Result<serde_json::Value, String> {
    // `messages.length` — null/undefined throw on property read; other
    // non-indexable shapes give undefined → NaN → loop never runs → "".
    if matches!(messages, Value::Null) {
        return Err("Cannot read properties of null (reading 'length')".into());
    }
    if is_undef(&messages) {
        return Err("Cannot read properties of undefined (reading 'length')".into());
    }
    let length = js_length_of(&messages);
    if length.is_nan() {
        return Ok(Value::String(String::new()));
    }
    // for (let i = messages.length - 1; i >= 0; i--)
    // Fractional lengths hit non-index keys (undefined → skip). The guard
    // only bounds pathological .length values JS would iterate just as long.
    let mut i = length - 1.0;
    let mut guard = 0usize;
    while i >= 0.0 {
        guard += 1;
        if guard > 1_000_000 {
            break;
        }
        if let Some(m) = index_get(&messages, i)
            && eq_lit(prop(m, "role"), "user")
            && let Some(c) = prop(m, "content")
        {
            if js_is_string(c) {
                return Ok(c.clone());
            }
            if matches!(c, Value::Array(_)) {
                return extract_text(c.clone());
            }
        }
        i -= 1.0;
    }
    Ok(Value::String(String::new()))
}

/// `messages.length` coerced the way `messages.length - 1` sees it.
fn js_length_of(v: &Value) -> f64 {
    match v {
        Value::Array(items) => items.len() as f64,
        Value::String(s) => s.encode_utf16().count() as f64,
        Value::Object(o) if o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$')) => {
            if let Some(units) = string_units(v) {
                units.len() as f64
            } else if let Some(bytes) = o.get("$bytes").and_then(|x| x.as_array()) {
                // Uint8Array.length === byte length for u8 elements.
                bytes.len() as f64
            } else {
                f64::NAN
            }
        }
        Value::Object(_) => match prop(v, "length") {
            Some(l) => to_number(l),
            None => f64::NAN,
        },
        _ => f64::NAN,
    }
}

/// `messages[i]` element access for the lastUserText loop. Strings index by
/// UTF-16 unit but can never carry `role: "user"`, so they yield None.
fn index_get(v: &Value, i: f64) -> Option<&Value> {
    if i.fract() != 0.0 || i < 0.0 || i > usize::MAX as f64 {
        return None;
    }
    let idx = i as usize;
    match v {
        Value::Array(items) => items.get(idx),
        Value::Object(o) => {
            if o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$')) {
                return None;
            }
            prop(v, &idx.to_string())
        }
        _ => None,
    }
}

/// Port of `stableHash` (`qoder.js:178`).
pub fn stable_hash(
    prefix: serde_json::Value,
    parts: Option<Vec<serde_json::Value>>,
) -> Result<serde_json::Value, String> {
    let mut h = Sha256Ctx::new();
    h.update(&prefix)?;
    for p in parts.unwrap_or_default() {
        h.update_str("\0");
        let s = Value::String(string_or_empty(&p));
        h.update(&s)?;
    }
    Ok(Value::String(h.hex16()))
}

/// Port of `stableChatRecordId` (`qoder.js:188`).
pub fn stable_chat_record_id(
    model: serde_json::Value,
    messages: serde_json::Value,
    tools: serde_json::Value,
    max_tokens: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut h = Sha256Ctx::new();
    h.update_str("qoder-record\0");
    h.update(&Value::String(js_to_string(&model)))?;
    let items = js_iterate(&messages)?;
    for m in &items {
        if !is_js_object(m) {
            continue;
        }
        if let Some(role) = prop(m, "role")
            && js_truthy(role)
        {
            h.update_str("\0");
            h.update(role)?;
        }
        let content = prop(m, "content");
        match content {
            Some(c) if nonempty_string(Some(c)) => {
                h.update_str("\0");
                h.update(c)?;
            }
            Some(c @ Value::Array(_)) => {
                h.update_str("\0");
                // try { h.update(JSON.stringify(m.content)) } catch {}
                if !contains_bigint(c)
                    && let Ok(Some(s)) = js_stringify(c)
                {
                    h.update_str(&s);
                }
            }
            _ => {}
        }
    }
    if js_truthy(&tools) {
        h.update_str("\0");
        // try { h.update(JSON.stringify(tools)) } catch {}
        if !contains_bigint(&tools)
            && let Ok(Some(s)) = js_stringify(&tools)
        {
            h.update_str(&s);
        }
    }
    h.update_str(&format!("\0mt={}", js_to_string(&max_tokens)));
    Ok(Value::String(h.hex16()))
}

/// Port of `truncate` (`qoder.js:235`).
pub fn truncate(s: serde_json::Value, n: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&s) {
        return Ok(Value::String(String::new()));
    }
    // s.length — JS strings count UTF-16 units; arrays/objects use .length.
    let length = js_length(&s);
    let n_num = to_number(&n);
    // JS `s.length > n` is false for NaN on either side.
    if length.partial_cmp(&n_num) != Some(std::cmp::Ordering::Greater) {
        // s || "" — s is truthy here, so s itself.
        return Ok(s);
    }
    // `${s.slice(0, n)}...`
    let sliced = js_slice(&s, 0.0, n_num)?;
    let text = format!("{}...", js_to_string(&sliced));
    Ok(Value::String(text))
}

/// `v.length` as a JS number (undefined → NaN).
fn js_length(v: &Value) -> f64 {
    if let Some(units) = string_units(v) {
        return units.len() as f64;
    }
    match v {
        Value::String(s) => s.encode_utf16().count() as f64,
        Value::Array(items) => items.len() as f64,
        Value::Object(o) => {
            if o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$')) {
                return f64::NAN;
            }
            match prop(v, "length") {
                Some(l) => to_number(l),
                None => f64::NAN,
            }
        }
        _ => f64::NAN,
    }
}

/// `v.slice(start, end)` for the shapes truncate reaches: strings (UTF-16)
/// and arrays. Other objects → `s.slice is not a function` TypeError.
fn js_slice(v: &Value, start: f64, end: f64) -> Result<Value, String> {
    // ToIntegerOrInfinity for both bounds.
    let to_int = |x: f64| -> f64 {
        if x.is_nan() || x.is_infinite() {
            if x.is_nan() {
                0.0
            } else if x > 0.0 {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            }
        } else {
            x.trunc()
        }
    };
    let (len, is_string) = if let Some(units) = string_units(v) {
        (units.len() as f64, true)
    } else {
        match v {
            Value::String(s) => (s.encode_utf16().count() as f64, true),
            Value::Array(items) => (items.len() as f64, false),
            _ => return Err("s.slice is not a function".into()),
        }
    };
    let from = to_int(start);
    let mut to = to_int(end);
    // slice clamps: negative end counts from len; >len → len; < -len → 0.
    if to < 0.0 {
        to = (len + to).max(0.0);
    } else {
        to = to.min(len);
    }
    let from = if from < 0.0 {
        (len + from).max(0.0)
    } else {
        from.min(len)
    };
    if to <= from {
        return Ok(if is_string {
            utf16_string(&[])
        } else {
            json!([])
        });
    }
    if is_string {
        let units = units_of(v);
        let sub = units[from as usize..to as usize].to_vec();
        Ok(utf16_string(&sub))
    } else {
        match v.as_array() {
            Some(items) => Ok(Value::Array(items[from as usize..to as usize].to_vec())),
            None => Ok(json!([])),
        }
    }
}

/// Port of `isBillingBlock` (`qoder.js:391`).
static BILLING_CODE_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#""code"\s*:\s*"112""#).expect("valid regex"));

pub fn is_billing_block(inner: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(text) = (if js_is_string(&inner) {
        string_text(&inner)
    } else {
        None
    }) else {
        return Ok(Value::Bool(false));
    };
    // `!inner || typeof inner !== "string"` — empty string is falsy too.
    if text.is_empty() {
        return Ok(Value::Bool(false));
    }
    if text.to_lowercase().contains("pricingurl") {
        return Ok(Value::Bool(true));
    }
    // try { JSON.parse(inner) } — parse errors fall through.
    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
        let code = match prop(&parsed, "code") {
            Some(c) => js_to_string(c),
            None => String::new(),
        };
        // String(parsed?.code ?? "")
        let code = if matches!(prop(&parsed, "code"), Some(c) if !matches!(c, Value::Null) && !is_undef(c))
        {
            code
        } else {
            String::new()
        };
        if code == "110" || code == "112" {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(BILLING_CODE_RE.is_match(&text)))
}
