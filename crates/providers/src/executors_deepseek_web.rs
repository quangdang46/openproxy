#![forbid(unsafe_code)]

use serde_json::Value;

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$num") {
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .map(|s| match s {
                        "NaN" => f64::NAN,
                        "Infinity" => f64::INFINITY,
                        "-Infinity" => f64::NEG_INFINITY,
                        "-0" => -0.0,
                        _ => s.parse::<f64>().unwrap_or(f64::NAN),
                    })
                    .unwrap_or(f64::NAN);
                n != 0.0 && !n.is_nan()
            } else {
                true
            }
        }
    }
}

/// JS `typeof v === "string"` — plain strings and `$utf16` markers both count.
fn js_is_string(v: &Value) -> bool {
    matches!(v, Value::String(_)) || string_units(v).is_some()
}

/// String content of a JS string value (plain or `$utf16` marker), lossy.
fn string_text(v: &Value) -> Option<String> {
    if let Some(units) = string_units(v) {
        return Some(String::from_utf16_lossy(&units));
    }
    if let Value::String(s) = v {
        return Some(s.clone());
    }
    None
}

/// JS `ToString(v)` for the `String(x)` / template / join coercions used here.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(_) => string_text(v).unwrap_or_default(),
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
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$num") {
                    let n = o
                        .get("$num")
                        .and_then(|x| x.as_str())
                        .map(|s| match s {
                            "NaN" => f64::NAN,
                            "Infinity" => f64::INFINITY,
                            "-Infinity" => f64::NEG_INFINITY,
                            "-0" => -0.0,
                            _ => s.parse::<f64>().unwrap_or(f64::NAN),
                        })
                        .unwrap_or(f64::NAN);
                    return number_to_string(n);
                }
                if let Some(units) = string_units(v) {
                    return String::from_utf16_lossy(&units);
                }
                for (k, tag) in [
                    ("$map", "[object Map]"),
                    ("$set", "[object Set]"),
                    ("$date", "[object Date]"),
                    ("$bytes", "[object Uint8Array]"),
                    ("$buffer", "[object Uint8Array]"),
                ] {
                    if o.contains_key(k) {
                        return tag.to_string();
                    }
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `obj[key]` on a plain JSON object; `undefined` for non-objects/missing.
fn prop<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(o) if !is_undef(obj) => o.get(key),
        _ => None,
    }
}

/// `extractUserToken` (`open-sse/executors/deepseek-web.js:68`).
pub fn extract_user_token(credentials: &Value) -> Option<String> {
    // credentials?.apiKey || credentials?.accessToken
    let api_key = prop(credentials, "apiKey");
    let access_token = prop(credentials, "accessToken");
    let raw = match api_key {
        Some(v) if js_truthy(v) => v,
        _ => match access_token {
            Some(v) if js_truthy(v) => v,
            _ => return None,
        },
    };
    if !js_is_string(raw) {
        return None;
    }
    let raw_text = string_text(raw).unwrap_or_default();
    // raw.length === 0 → null (UTF-16 length)
    let units_len = string_units(raw).map(|u| u.len()).unwrap_or(0);
    if units_len == 0 {
        return None;
    }
    // Handle JSON-wrapped tokens: {"value":"..."}
    if let Ok(parsed) = serde_json::from_str::<Value>(&raw_text)
        && let Some(v) = prop(&parsed, "value")
        && js_is_string(v)
    {
        return string_text(v);
    }
    // Return the string content (lossy for lone surrogates).
    string_text(raw)
}

/// `extractMessageText` (`deepseek-web.js:485`, private helper).
fn extract_message_text(content: &Value) -> Result<String, String> {
    if let Value::Array(items) = content {
        let mut parts: Vec<String> = Vec::new();
        for item in items {
            // item.type === "text" — null/undefined items throw in JS.
            if is_undef(item) || matches!(item, Value::Null) {
                let kind = if is_undef(item) { "undefined" } else { "null" };
                return Err(format!("Cannot read properties of {kind} (reading 'type')"));
            }
            if prop(item, "type").and_then(string_text).as_deref() == Some("text") {
                // .map(item => item.text).join("\n") — join applies ToString,
                // with null/undefined → "".
                let t = prop(item, "text");
                parts.push(match t {
                    Some(v) if !is_undef(v) && !matches!(v, Value::Null) => js_to_string(v),
                    _ => String::new(),
                });
            }
        }
        return Ok(parts.join("\n"));
    }
    // String(content || "")
    if !js_truthy(content) {
        return Ok(String::new());
    }
    Ok(js_to_string(content))
}

/// JS `String.prototype.trim` — Unicode White_Space plus U+FEFF (ZWNBSP is in
/// the ECMAScript WhiteSpace production but not Unicode White_Space).
fn js_trim(s: &str) -> String {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
        .to_string()
}

/// SameValueZero for Map keys (numbers compare by f64 value).
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| same_value_zero(p, q))
        }
        (Value::Object(_), Value::Object(_)) => false, // identity lost over JSON
        _ => false,
    }
}

/// `messagesToPrompt` (`open-sse/executors/deepseek-web.js:513`).
pub fn messages_to_prompt(messages: &Value, history_window: Option<f64>) -> Result<String, String> {
    // `messages.length` is read before iterating: `null`/`undefined`
    // throw a property-access TypeError; other non-iterables throw
    // `messages is not iterable`. Strings iterate code points.
    let items: Vec<Value> = match messages {
        Value::Null => return Err("Cannot read properties of null (reading 'length')".to_string()),
        m if is_undefined(m) => {
            return Err("Cannot read properties of undefined (reading 'length')".to_string());
        }
        Value::Array(a) => {
            if a.is_empty() {
                return Ok(String::new());
            }
            a.clone()
        }
        m if string_units(m).is_some() => {
            // for..of over a string yields one-char strings (code points).
            string_text(m)
                .unwrap_or_default()
                .chars()
                .map(|c| Value::String(c.to_string()))
                .collect()
        }
        _ => return Err("messages is not iterable".to_string()),
    };
    if items.is_empty() {
        return Ok(String::new());
    }

    let mut system_parts: Vec<String> = Vec::new();
    // conversation entries: (role, text)
    let mut conversation: Vec<(String, String)> = Vec::new();
    let mut call_name_by_id: Vec<(Value, String)> = Vec::new();
    let mut last_user_content = String::new();

    for m in &items {
        // extractMessageText(m.content) — m.content throws on null/undefined.
        if is_undef(m) || matches!(m, Value::Null) {
            let kind = if is_undef(m) { "undefined" } else { "null" };
            return Err(format!(
                "Cannot read properties of {kind} (reading 'content')"
            ));
        }
        let content = prop(m, "content").cloned().unwrap_or(Value::Null);
        let text = js_trim(&extract_message_text(&content)?);
        let role = prop(m, "role").and_then(string_text);

        match role.as_deref() {
            Some("system") => {
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            Some("user") | Some("assistant") => {
                if !text.is_empty() {
                    conversation.push((role.clone().unwrap_or_default(), text.clone()));
                }
                if role.as_deref() == Some("user") {
                    last_user_content = text.clone();
                }
                let tool_calls = prop(m, "tool_calls");
                if let Some(Value::Array(calls)) = tool_calls {
                    for c in calls {
                        let cid = prop(c, "id");
                        let fname = prop(c, "function").and_then(|f| prop(f, "name"));
                        if let (Some(id), Some(name)) = (cid, fname)
                            && js_truthy(id)
                            && js_is_string(name)
                        {
                            let name_text = string_text(name).unwrap_or_default();
                            // Map.set — overwrite existing key.
                            if let Some(entry) = call_name_by_id
                                .iter_mut()
                                .find(|(k, _)| same_value_zero(k, id))
                            {
                                entry.1 = name_text;
                            } else {
                                call_name_by_id.push((id.clone(), name_text));
                            }
                        }
                    }
                }
            }
            Some("tool") if !text.is_empty() => {
                // (m.tool_call_id && callNameById.get(m.tool_call_id)) || m.name || "tool"
                let tcid = prop(m, "tool_call_id");
                let mut name: Option<String> = None;
                if let Some(id) = tcid
                    && js_truthy(id)
                {
                    name = call_name_by_id
                        .iter()
                        .find(|(k, _)| same_value_zero(k, id))
                        .map(|(_, v)| v.clone());
                }
                if name.is_none() {
                    name = prop(m, "name").filter(|v| js_truthy(v)).map(js_to_string);
                }
                let name = name.unwrap_or_else(|| "tool".to_string());
                conversation.push(("tool".to_string(), format!("({name}) {text}")));
            }
            _ => {}
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if !system_parts.is_empty() {
        parts.push(system_parts.join("\n\n"));
    }

    let hw = history_window.unwrap_or(0.0);
    let effective_window = if hw > 0.0 {
        hw
    } else if conversation.len() > 1 {
        20.0
    } else {
        0.0
    };

    if effective_window > 0.0 && conversation.len() > 1 {
        // conversation.slice(-effectiveWindow): ToIntegerOrInfinity truncates
        // toward zero; a fractional window in (0,1) truncates to -0 which JS
        // treats as +0 → the whole array.
        let k = -(effective_window.trunc());
        let len = conversation.len() as i64;
        let start = if k < 0.0 {
            (len + k as i64).max(0)
        } else {
            (k as i64).min(len)
        };
        let recent = &conversation[start.max(0) as usize..];
        let transcript = recent
            .iter()
            .map(|(role, text)| {
                if role == "assistant" {
                    format!("Assistant: {text}")
                } else if role == "tool" {
                    format!("Tool result {text}")
                } else {
                    format!("User: {text}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        parts.push(transcript);
    } else if !last_user_content.is_empty() {
        parts.push(last_user_content);
    }

    let joined = parts.join("\n\n");
    // .replace(/!\[.*?\]\(.*?\)/g, "") — `.` excludes \n \r \u2028 \u2029.
    let re = regex::Regex::new(r"!\[[^\n\r\u{2028}\u{2029}]*?\]\([^\n\r\u{2028}\u{2029}]*?\)")
        .map_err(|e| e.to_string())?;
    Ok(re.replace_all(&joined, "").to_string())
}

// ---- wire-marker JS-semantics helpers (plain-JSON + recorded markers) -------

/// `{"$undefined":true}` — the JS `undefined` marker.
fn is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// The UTF-16 code units of a string value, plain or `{"$utf16":[…]}`.
fn string_units(value: &Value) -> Option<Vec<u16>> {
    match value {
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

/// JS `Number.prototype.toString()` — copied from the scaffold's
/// `src/js.rs` (same implementation used across crates).
fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 9007199254740992.0 {
        return (x as i64).to_string();
    }
    let json = serde_json::to_string(&x).unwrap_or_default();
    let (sign, json) = match json.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json.as_str()),
    };
    let (mantissa, exponent) = match json.find(['e', 'E']) {
        Some(i) => (&json[..i], json[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all[lead..].trim_end_matches('0');
    let k = digits.len() as i64;
    let n = int.len() as i64 - lead as i64 + exponent;
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}

// ---- ported engine section ----

fn is_undef_value(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy_value(v: &Value) -> bool {
    if is_undef_value(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$num") {
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .map(|s| match s {
                        "NaN" => f64::NAN,
                        "Infinity" => f64::INFINITY,
                        "-Infinity" => f64::NEG_INFINITY,
                        "-0" => -0.0,
                        _ => s.parse::<f64>().unwrap_or(f64::NAN),
                    })
                    .unwrap_or(f64::NAN);
                n != 0.0 && !n.is_nan()
            } else {
                true
            }
        }
    }
}

/// JS `typeof v === "string"` — plain strings and `$utf16` markers both count.
fn js_is_string_value(v: &Value) -> bool {
    matches!(v, Value::String(_)) || js_values::js::string_units(v).is_some()
}

/// String content of a JS string value (plain or `$utf16` marker), lossy.
fn string_text_value(v: &Value) -> Option<String> {
    if let Some(units) = js_values::js::string_units(v) {
        return Some(String::from_utf16_lossy(&units));
    }
    if let Value::String(s) = v {
        return Some(s.clone());
    }
    None
}

/// JS `ToString(v)` for the `String(x)` / template / join coercions used here.
fn js_to_string_value(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(_) => string_text_value(v).unwrap_or_default(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef_value(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string_value(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$num") {
                    let n = o
                        .get("$num")
                        .and_then(|x| x.as_str())
                        .map(|s| match s {
                            "NaN" => f64::NAN,
                            "Infinity" => f64::INFINITY,
                            "-Infinity" => f64::NEG_INFINITY,
                            "-0" => -0.0,
                            _ => s.parse::<f64>().unwrap_or(f64::NAN),
                        })
                        .unwrap_or(f64::NAN);
                    return js_values::js::number_to_string(n);
                }
                if let Some(units) = js_values::js::string_units(v) {
                    return String::from_utf16_lossy(&units);
                }
                for (k, tag) in [
                    ("$map", "[object Map]"),
                    ("$set", "[object Set]"),
                    ("$date", "[object Date]"),
                    ("$bytes", "[object Uint8Array]"),
                    ("$buffer", "[object Uint8Array]"),
                ] {
                    if o.contains_key(k) {
                        return tag.to_string();
                    }
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `obj[key]` on a plain JSON object; `undefined` for non-objects/missing.
fn prop_value<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(o) if !is_undef_value(obj) => o.get(key),
        _ => None,
    }
}

/// `extractUserToken` (`open-sse/executors/deepseek-web.js:68`).
pub fn extract_user_token_value(
    credentials: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // credentials?.apiKey || credentials?.accessToken
    let api_key = prop_value(&credentials, "apiKey");
    let access_token = prop_value(&credentials, "accessToken");
    let raw = match api_key {
        Some(v) if js_truthy_value(v) => v,
        _ => match access_token {
            Some(v) if js_truthy_value(v) => v,
            _ => return Ok(Value::Null),
        },
    };
    if !js_is_string_value(raw) {
        return Ok(Value::Null);
    }
    let raw_text = string_text_value(raw).unwrap_or_default();
    // raw.length === 0 → null (UTF-16 length)
    let units_len = js_values::js::string_units(raw)
        .map(|u| u.len())
        .unwrap_or(0);
    if units_len == 0 {
        return Ok(Value::Null);
    }
    // Handle JSON-wrapped tokens: {"value":"..."}
    if let Ok(parsed) = serde_json::from_str::<Value>(&raw_text)
        && let Some(v) = prop_value(&parsed, "value")
        && js_is_string_value(v)
    {
        return Ok(v.clone());
    }
    // Return the original string value (preserves $utf16 markers).
    Ok(raw.clone())
}

/// `extractMessageText` (`deepseek-web.js:485`, private helper).
fn extract_message_text_value(content: &Value) -> Result<String, String> {
    if let Value::Array(items) = content {
        let mut parts: Vec<String> = Vec::new();
        for item in items {
            // item.type === "text" — null/undefined items throw in JS.
            if is_undef_value(item) || matches!(item, Value::Null) {
                let kind = if is_undef_value(item) {
                    "undefined"
                } else {
                    "null"
                };
                return Err(format!(
                    "TypeError: Cannot read properties of {kind} (reading 'type')"
                ));
            }
            if prop_value(item, "type").and_then(string_text).as_deref() == Some("text") {
                // .map(item => item.text).join("\n") — join applies ToString,
                // with null/undefined → "".
                let t = prop_value(item, "text");
                parts.push(match t {
                    Some(v) if !is_undef_value(v) && !matches!(v, Value::Null) => {
                        js_to_string_value(v)
                    }
                    _ => String::new(),
                });
            }
        }
        return Ok(parts.join("\n"));
    }
    // String(content || "")
    if !js_truthy_value(content) {
        return Ok(String::new());
    }
    Ok(js_to_string_value(content))
}

/// JS `String.prototype.trim` — Unicode White_Space plus U+FEFF (ZWNBSP is in
/// the ECMAScript WhiteSpace production but not Unicode White_Space).
fn js_trim_value(s: &str) -> String {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
        .to_string()
}

/// SameValueZero for Map keys (numbers compare by f64 value).
fn same_value_zero_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(p, q)| same_value_zero_value(p, q))
        }
        (Value::Object(_), Value::Object(_)) => false, // identity lost over JSON
        _ => false,
    }
}

/// `messagesToPrompt` (`open-sse/executors/deepseek-web.js:513`).
pub fn messages_to_prompt_value(
    messages: serde_json::Value,
    history_window: Option<f64>,
) -> Result<serde_json::Value, String> {
    // messages.length === 0 → "". For non-array iterables (strings) JS still
    // iterates; non-iterables throw `messages is not iterable`.
    let items: Vec<Value> = match &messages {
        Value::Array(a) => {
            if a.is_empty() {
                return Ok(Value::String(String::new()));
            }
            a.clone()
        }
        Value::String(_) => {
            // for..of over a string yields one-char strings.
            string_text_value(&messages)
                .unwrap_or_default()
                .chars()
                .map(|c| Value::String(c.to_string()))
                .collect()
        }
        _ => return Err("TypeError: messages is not iterable".to_string()),
    };
    if items.is_empty() {
        return Ok(Value::String(String::new()));
    }

    let mut system_parts: Vec<String> = Vec::new();
    // conversation entries: (role, text)
    let mut conversation: Vec<(String, String)> = Vec::new();
    let mut call_name_by_id: Vec<(Value, String)> = Vec::new();
    let mut last_user_content = String::new();

    for m in &items {
        // extractMessageText(m.content) — m.content throws on null/undefined.
        if is_undef_value(m) || matches!(m, Value::Null) {
            let kind = if is_undef_value(m) {
                "undefined"
            } else {
                "null"
            };
            return Err(format!(
                "TypeError: Cannot read properties of {kind} (reading 'content')"
            ));
        }
        let content = prop_value(m, "content").cloned().unwrap_or(Value::Null);
        let text = js_trim_value(&extract_message_text_value(&content)?);
        let role = prop_value(m, "role").and_then(string_text);

        match role.as_deref() {
            Some("system") => {
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            Some("user") | Some("assistant") => {
                if !text.is_empty() {
                    conversation.push((role.clone().unwrap_or_default(), text.clone()));
                }
                if role.as_deref() == Some("user") {
                    last_user_content = text.clone();
                }
                let tool_calls = prop_value(m, "tool_calls");
                if let Some(Value::Array(calls)) = tool_calls {
                    for c in calls {
                        let cid = prop_value(c, "id");
                        let fname = prop_value(c, "function").and_then(|f| prop_value(f, "name"));
                        if let (Some(id), Some(name)) = (cid, fname)
                            && js_truthy_value(id)
                            && js_is_string_value(name)
                        {
                            let name_text = string_text_value(name).unwrap_or_default();
                            // Map.set — overwrite existing key.
                            if let Some(entry) = call_name_by_id
                                .iter_mut()
                                .find(|(k, _)| same_value_zero_value(k, id))
                            {
                                entry.1 = name_text;
                            } else {
                                call_name_by_id.push((id.clone(), name_text));
                            }
                        }
                    }
                }
            }
            Some("tool") if !text.is_empty() => {
                // (m.tool_call_id && callNameById.get(m.tool_call_id)) || m.name || "tool"
                let tcid = prop_value(m, "tool_call_id");
                let mut name: Option<String> = None;
                if let Some(id) = tcid
                    && js_truthy_value(id)
                {
                    name = call_name_by_id
                        .iter()
                        .find(|(k, _)| same_value_zero_value(k, id))
                        .map(|(_, v)| v.clone());
                }
                if name.is_none() {
                    name = prop_value(m, "name")
                        .filter(|v| js_truthy_value(v))
                        .map(js_to_string);
                }
                let name = name.unwrap_or_else(|| "tool".to_string());
                conversation.push(("tool".to_string(), format!("({name}) {text}")));
            }
            _ => {}
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if !system_parts.is_empty() {
        parts.push(system_parts.join("\n\n"));
    }

    let hw = history_window.unwrap_or(0.0);
    let effective_window = if hw > 0.0 {
        hw
    } else if conversation.len() > 1 {
        20.0
    } else {
        0.0
    };

    if effective_window > 0.0 && conversation.len() > 1 {
        // conversation.slice(-effectiveWindow): ToIntegerOrInfinity truncates
        // toward zero; a fractional window in (0,1) truncates to -0 which JS
        // treats as +0 → the whole array.
        let k = -(effective_window.trunc());
        let len = conversation.len() as i64;
        let start = if k < 0.0 {
            (len + k as i64).max(0)
        } else {
            (k as i64).min(len)
        };
        let recent = &conversation[start.max(0) as usize..];
        let transcript = recent
            .iter()
            .map(|(role, text)| {
                if role == "assistant" {
                    format!("Assistant: {text}")
                } else if role == "tool" {
                    format!("Tool result {text}")
                } else {
                    format!("User: {text}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        parts.push(transcript);
    } else if !last_user_content.is_empty() {
        parts.push(last_user_content);
    }

    let joined = parts.join("\n\n");
    // .replace(/!\[.*?\]\(.*?\)/g, "") — `.` excludes \n \r \u2028 \u2029.
    let re = regex::Regex::new(r"!\[[^\n\r\u{2028}\u{2029}]*?\]\([^\n\r\u{2028}\u{2029}]*?\)")
        .map_err(|e| e.to_string())?;
    Ok(Value::String(re.replace_all(&joined, "").to_string()))
}

/// `FAKE_HEADERS` (`deepseek-web.js:43-56`, minus Accept-Encoding
/// which the transport negotiates).
pub fn deepseek_fake_headers() -> Value {
    serde_json::json!({
        "Accept": "*/*",
        "Accept-Language": "en-US,en;q=0.9",
        "Origin": "https://chat.deepseek.com",
        "Referer": "https://chat.deepseek.com/",
        "User-Agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36",
        "X-Client-Bundle-Id": "com.deepseek.chat",
        "X-Client-Locale": "en-US",
        "X-Client-Platform": "web",
        "X-Client-Version": "2.0.0",
    })
}

struct CachedToken {
    access_token: String,
    expires_at_s: u64,
}

fn token_cache() -> &'static std::sync::Mutex<Vec<(String, CachedToken)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Vec<(String, CachedToken)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// `acquireAccessToken` core with injected transport
/// (`deepseek-web.js:498-545`): 1h in-memory cache (max 100,
/// oldest evicted), `/v0/users/current` exchange.
pub fn acquire_access_token_with(
    transport: crate::handler_seam::Transport,
    user_token: &str,
) -> Result<Value, String> {
    let now_s = crate::entropy::now_ms() / 1000;
    {
        let cache = token_cache()
            .lock()
            .map_err(|e| format!("token cache poisoned: {e}"))?;
        if let Some((_, hit)) = cache.iter().find(|(k, _)| k == user_token)
            && hit.expires_at_s > now_s
        {
            return Ok(Value::String(hit.access_token.clone()));
        }
    }
    let mut headers = deepseek_fake_headers();
    headers["Authorization"] = Value::String(format!("Bearer {user_token}"));
    let descriptor = crate::handler_seam::http_request(
        "GET",
        "https://chat.deepseek.com/api/v0/users/current",
        headers,
        None,
    );
    let resp = transport(&descriptor)?;
    let status = crate::handler_seam::status_of(&resp);
    if status == 401 || status == 403 {
        return Err(
            "Token invalid or expired — get a new userToken from DeepSeek localStorage".to_string(),
        );
    }
    if status >= 400 {
        return Err(format!("users/current HTTP {status}"));
    }
    let body = crate::handler_seam::json_of(&resp);
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        if let Ok(mut cache) = token_cache().lock() {
            cache.retain(|(k, _)| k != user_token);
        }
        let msg = body
            .get("msg")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                body.get("data")
                    .and_then(|d| d.get("biz_msg"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string)
            .unwrap_or_else(|| format!("error code {code}"));
        return Err(format!("DeepSeek rejected token: {msg}"));
    }
    let biz = body
        .get("data")
        .and_then(|d| d.get("biz_data"))
        .or_else(|| body.get("biz_data"))
        .cloned()
        .unwrap_or(Value::Null);
    let Some(access) = biz
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        let msg = body
            .get("msg")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                body.get("data")
                    .and_then(|d| d.get("biz_msg"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("Unknown error");
        return Err(format!("Failed to acquire token: {msg}"));
    };
    let access = access.to_string();
    if let Ok(mut cache) = token_cache().lock() {
        cache.retain(|(k, _)| k != user_token);
        while cache.len() >= 100 {
            cache.remove(0);
        }
        cache.push((
            user_token.to_string(),
            CachedToken {
                access_token: access.clone(),
                expires_at_s: now_s + 3600,
            },
        ));
    }
    Ok(Value::String(access))
}

/// Port of `acquireAccessToken` (`deepseek-web.js:498`) — real
/// reqwest exchange with the in-memory token cache.
pub async fn acquire_access_token(
    user_token: serde_json::Value,
    signal: serde_json::Value,
    log: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = (&signal, &log);
    let token = user_token.as_str().unwrap_or_default().to_string();
    let now_s = crate::entropy::now_ms() / 1000;
    if let Ok(cache) = token_cache().lock()
        && let Some((_, hit)) = cache.iter().find(|(k, _)| k == &token)
        && hit.expires_at_s > now_s
    {
        return Ok(Value::String(hit.access_token.clone()));
    }
    let mut headers = deepseek_fake_headers();
    headers["Authorization"] = Value::String(format!("Bearer {token}"));
    let descriptor = crate::handler_seam::http_request(
        "GET",
        "https://chat.deepseek.com/api/v0/users/current",
        headers,
        None,
    );
    let resp = crate::handler_seam::execute_http(&descriptor).await?;
    acquire_access_token_with(&|_| Ok(resp.clone()), &token)
}
