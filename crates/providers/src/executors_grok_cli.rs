#![forbid(unsafe_code)]

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value};

// ---------------------------------------------------------------------------
// JS module is retired. Sun_Set: delete this feature, src/{js,utf16,wire,
// grok-cli.js` is gone. See the feature comment in `Cargo.toml`.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Plain-JSON JS-semantics helpers
// ---------------------------------------------------------------------------

/// JS `typeof` over plain JSON (`typeof null === "object"`; there is no
/// `undefined` value — absence is `Option::None`).
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null | Value::Array(_) | Value::Object(_) => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
    }
}

/// JS truthiness: `null`, `false`, `0`, `-0`, `NaN`, `""` are falsy;
/// objects and arrays are always truthy.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn js_truthy_opt(v: Option<&Value>) -> bool {
    // Absent ≈ JS `undefined` → falsy.
    v.is_some_and(js_truthy)
}

/// JS property read `v[key]`; `Ok(None)` = absent (≈ `undefined`).
/// `Err` where JS throws a TypeError (`null` base; there is no `undefined`
/// base in the typed domain). Primitives yield `None`, matching boxed
/// property access (`(1).x === undefined`). Arrays accept canonical
/// numeric-string indices, as in JS.
fn js_get<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if matches!(v, Value::Null) {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        ));
    }
    Ok(match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// `v.prop` as an owned `Option` (`None` ≈ `undefined`).
fn prop(v: &Value, key: &str) -> Result<Option<Value>, String> {
    Ok(js_get(v, key)?.cloned())
}

/// `a || b` over optional property reads: `a` when truthy, else `b`
/// (which itself may be absent ≈ `undefined`).
fn or(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    match a {
        Some(v) if js_truthy(v) => Some(v.clone()),
        _ => b.cloned(),
    }
}

/// JS `String.prototype.trim`: WhiteSpace + LineTerminator. Every code
/// point in that set is BMP, so char-wise trimming equals the UTF-16-unit
/// trim `port.rs` performs.
fn js_trim(s: &str) -> String {
    fn is_ws(c: char) -> bool {
        matches!(
            c,
            '\u{0009}'
                | '\u{000a}'
                | '\u{000b}'
                | '\u{000c}'
                | '\u{000d}'
                | '\u{0020}'
                | '\u{00a0}'
                | '\u{feff}'
                | '\u{1680}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
        ) || ('\u{2000}'..='\u{200a}').contains(&c)
    }
    s.trim_matches(is_ws).to_string()
}

fn str_is(v: Option<&Value>, s: &str) -> bool {
    matches!(v, Some(Value::String(x)) if x == s)
}

// ---------------------------------------------------------------------------
// JSON.stringify over plain JSON (no markers, no undefined, no BigInt)
// ---------------------------------------------------------------------------

/// JS `JSON.stringify(value)` restricted to plain JSON values.
/// Infallible here: NaN/±Infinity cannot appear in `serde_json::Value`
/// and BigInt does not exist in the typed domain.
fn js_json_stringify(v: &Value) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            // JSON.stringify: non-finite → null (unreachable for serde_json
            // numbers); -0 → "0". `number_to_string` already prints "0"
            // for -0 and uses JS digit selection otherwise.
            let f = n.as_f64().unwrap_or(f64::NAN);
            if !f.is_finite() {
                out.push_str("null");
            } else {
                out.push_str(&js_values::js::number_to_string(f));
            }
        }
        Value::String(s) => {
            // serde_json's string escaping matches JSON.stringify:
            // `\"`, `\\`, the short escapes, `\u00XX` for other C0
            // controls, raw UTF-8 otherwise.
            out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, val)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into()));
                out.push(':');
                write_json(val, out);
            }
            out.push('}');
        }
    }
}

/// `stringifyGrokCliToolOutput`: string → itself; `undefined` (absent)
/// → `""`; else `JSON.stringify(output)`.
fn stringify_tool_output(output: Option<&Value>) -> String {
    match output {
        Some(Value::String(s)) => s.clone(),
        None => String::new(),
        Some(v) => js_json_stringify(v),
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// `countGrokCliUserTurns(input)` — count `role === "user"` items in the
/// Responses-style `input` array, clamped to a minimum of 1. Non-array
/// input returns 1 (the JS original's `!Array.isArray` early return).
pub fn count_grok_cli_user_turns(input: &Value) -> u64 {
    let Value::Array(items) = input else {
        return 1;
    };
    let mut n: u64 = 0;
    for item in items {
        // `!item || typeof item !== "object" || Array.isArray(item)` → skip
        if !js_truthy(item) || js_typeof(item) != "object" || matches!(item, Value::Array(_)) {
            continue;
        }
        // `const type = typeof item.type === "string" ? item.type : ""`;
        // skip unless type is "" or "message" (or not a string at all).
        let t = prop(item, "type").ok().flatten();
        let type_ok =
            !matches!(t.as_ref(), Some(Value::String(s)) if !s.is_empty() && s != "message");
        if !type_ok {
            continue;
        }
        let role = prop(item, "role").ok().flatten();
        if str_is(role.as_ref(), "user") {
            n += 1;
        }
    }
    n.max(1)
}

/// `normalizeGrokCliEffort(value)` — JS-trim + lowercase; `"max"` maps to
/// `"xhigh"`; `low|medium|high|xhigh` pass through; everything else
/// (including non-strings) becomes `"high"`.
pub fn normalize_grok_cli_effort(value: &Value) -> String {
    let effort = match value {
        Value::String(s) => js_trim(s).to_lowercase(),
        _ => String::new(),
    };
    match effort.as_str() {
        "max" => "xhigh".to_string(),
        "low" | "medium" | "high" | "xhigh" => effort,
        _ => "high".to_string(),
    }
}

// `normalizeGrokCliSessionId`/`resolveGrokCliTurnIdx`/`_getGrokCliTurnStoreSize`
// stay JS-side (module state). See the module docs.

/// `normalizeGrokCliInput(body)` — normalizes `body.input` (a Responses
/// API item list) for the Grok CLI upstream: drops opaque
/// `internal_chat_message_metadata_passthrough`, converts
/// `reasoning`/`custom_tool_call*`/`function_call*` items into the
/// `function_call`/`function_call_output` shapes the CLI expects, and
/// filters `function_call_output` items whose `call_id` has no matching
/// `function_call`.
///
/// Returns the updated body. Unlike the JS original this does NOT mutate
/// the input — see *Divergences* in the module docs. Non-object bodies
/// and bodies whose `input` is not an array are returned unchanged
/// (cloned), matching the JS early returns.
pub fn normalize_grok_cli_input(body: &Value) -> Result<Value, String> {
    // `if (!Array.isArray(body?.input)) return body` — `body?.` on
    // null/undefined yields undefined; primitives yield undefined too.
    if body.is_null() || js_typeof(body) != "object" {
        return Ok(body.clone());
    }
    let input = prop(body, "input")?;
    let Some(Value::Array(items)) = input else {
        return Ok(body.clone());
    };

    // `body.input.map(normalizeGrokCliInputItem).filter(Boolean)`
    let mut normalized: Vec<Value> = Vec::new();
    for item in &items {
        let mapped = normalize_input_item(item)?;
        if js_truthy(&mapped) {
            normalized.push(mapped);
        }
    }

    // `callIds = new Set(normalized.filter(fc && call_id).map(call_id))`
    // — SameValueZero over plain JSON: numbers compare by value, strings
    // by content, everything else by identity (distinct objects never
    // match, `null === null` does).
    let mut call_ids: Vec<Value> = Vec::new();
    for item in &normalized {
        let t = prop(item, "type")?;
        if !str_is(t.as_ref(), "function_call") {
            continue;
        }
        let cid = prop(item, "call_id")?;
        if js_truthy_opt(cid.as_ref())
            && !call_ids
                .iter()
                .any(|c| same_value_zero(c, cid.as_ref().unwrap()))
        {
            call_ids.push(cid.unwrap());
        }
    }

    // `body.input = normalized.filter(item => item?.type !== "function_call_output" || callIds.has(item.call_id))`
    let mut filtered: Vec<Value> = Vec::with_capacity(normalized.len());
    for item in normalized {
        let t = prop(&item, "type")?;
        if !str_is(t.as_ref(), "function_call_output") {
            filtered.push(item);
            continue;
        }
        let cid = prop(&item, "call_id")?;
        if cid
            .as_ref()
            .is_some_and(|c| call_ids.iter().any(|k| same_value_zero(k, c)))
        {
            filtered.push(item);
        }
    }

    // `body.input = filtered` — only reachable when body is a plain
    // object (`input` was an array, so body cannot be an array itself
    // unless it also has an "input" property, impossible for arrays via
    // js_get... actually arrays CAN have props in JS; port.rs guards
    // with `if let Value::Object` — keep that).
    let mut out = body.clone();
    if let Value::Object(o) = &mut out {
        o.insert("input".to_string(), Value::Array(filtered));
    }
    Ok(out)
}

/// JS `Set`/`Map` SameValueZero over plain JSON. Object identity cannot
/// be expressed — two distinct object values never match (matching
/// `port.rs`'s comment); `null` matches `null`.
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("number", "number") => {
            let (x, y) = (
                a.as_f64().unwrap_or(f64::NAN),
                b.as_f64().unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        ("string", "string") => a == b,
        ("boolean", "boolean") => a == b,
        ("object", "object") => a.is_null() && b.is_null(),
        _ => false,
    }
}

/// `/^(?:rs|msg|fc)_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i`
fn is_native_item_id(id: Option<&Value>) -> bool {
    let Some(Value::String(s)) = id else {
        return false;
    };
    let b = s.as_bytes();
    let prefix_len = if b.starts_with(b"rs_") {
        3
    } else if b.starts_with(b"msg_") {
        4
    } else if b.starts_with(b"fc_") {
        3
    } else {
        return false;
    };
    let is_hex = |c: u8| c.is_ascii_hexdigit();
    let groups = [8usize, 4, 4, 4, 12];
    let mut i = prefix_len;
    for (gi, &len) in groups.iter().enumerate() {
        if i + len > b.len() || !b[i..i + len].iter().all(|&c| is_hex(c)) {
            return false;
        }
        i += len;
        if gi < groups.len() - 1 {
            if i >= b.len() || b[i] != b'-' {
                return false;
            }
            i += 1;
        }
    }
    i == b.len()
}

/// `normalizeGrokCliInputItem` — see `normalize_grok_cli_input`.
fn normalize_input_item(item: &Value) -> Result<Value, String> {
    // `if (!item || typeof item !== "object" || Array.isArray(item)) return item`
    if !js_truthy(item) || js_typeof(item) != "object" || matches!(item, Value::Array(_)) {
        return Ok(item.clone());
    }
    // `{ internal_chat_message_metadata_passthrough: _m, ...clean } = item`
    // (item is a plain object here — markers are ordinary objects).
    let clean = match item {
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, v) in o {
                if k != "internal_chat_message_metadata_passthrough" {
                    m.insert(k.clone(), v.clone());
                }
            }
            let mut v = Value::Object(m);
            // Re-wrap a spread result that itself looks like a wire
            // marker so downstream revive keeps it a plain object —
            // pure JSON manipulation, kept for output parity.
            if let Value::Object(om) = &v
                && om.len() == 1
                && om.keys().next().is_some_and(|k| {
                    matches!(
                        k.as_str(),
                        "$utf16"
                            | "$num"
                            | "$bigint"
                            | "$date"
                            | "$bytes"
                            | "$buffer"
                            | "$map"
                            | "$set"
                            | "$undefined"
                    )
                })
            {
                v = serde_json::json!({ "$object": v });
            }
            v
        }
        other => other.clone(),
    };

    let item_type = prop(item, "type")?;
    let item_type_ref = item_type.as_ref();

    if str_is(item_type_ref, "reasoning") {
        let id = prop(item, "id")?;
        let enc = prop(item, "encrypted_content")?;
        // keep only native `rs_|msg_|fc_` ids with string encrypted_content
        if !(is_native_item_id(id.as_ref()) && matches!(enc, Some(Value::String(_)))) {
            return Ok(Value::Null);
        }
        return Ok(clean);
    }

    if str_is(item_type_ref, "custom_tool_call") {
        let call_id = or(prop(item, "call_id")?.as_ref(), prop(item, "id")?.as_ref());
        let name_v = prop(item, "name")?;
        // `typeof item.name === "string" ? item.name.trim() : undefined`
        let name = match name_v {
            Some(Value::String(s)) => Some(js_trim(&s)),
            _ => None,
        };
        if !js_truthy_opt(call_id.as_ref()) || !name.as_ref().is_some_and(|s| !s.is_empty()) {
            return Ok(Value::Null);
        }
        // `arguments: JSON.stringify({ input: stringifyGrokCliToolOutput(item.input ?? item.arguments) })`
        // `??`: input wins unless absent or null; then arguments (which
        // itself may be absent ≈ undefined → "").
        let input_v = prop(item, "input")?;
        let args_v = prop(item, "arguments")?;
        let chosen: Option<&Value> = match input_v.as_ref() {
            Some(v) if !v.is_null() => Some(v),
            _ => args_v.as_ref(),
        };
        let out_str = stringify_tool_output(chosen);
        let mut args_obj = Map::new();
        args_obj.insert("input".to_string(), Value::String(out_str));
        let arguments = js_json_stringify(&Value::Object(args_obj));
        let mut o = Map::new();
        o.insert("type".into(), Value::String("function_call".into()));
        o.insert("call_id".into(), call_id.unwrap());
        o.insert("name".into(), Value::String(name.unwrap()));
        o.insert("arguments".into(), Value::String(arguments));
        return Ok(Value::Object(o));
    }

    if str_is(item_type_ref, "custom_tool_call_output")
        || str_is(item_type_ref, "function_call_output")
    {
        let call_id = or(prop(item, "call_id")?.as_ref(), prop(item, "id")?.as_ref());
        if !js_truthy_opt(call_id.as_ref()) {
            return Ok(Value::Null);
        }
        let output = prop(item, "output")?;
        let out_str = stringify_tool_output(output.as_ref());
        let mut o = Map::new();
        o.insert("type".into(), Value::String("function_call_output".into()));
        o.insert("call_id".into(), call_id.unwrap());
        o.insert("output".into(), Value::String(out_str));
        return Ok(Value::Object(o));
    }

    if str_is(item_type_ref, "function_call") {
        let call_id = or(prop(item, "call_id")?.as_ref(), prop(item, "id")?.as_ref());
        let name_v = prop(item, "name")?;
        let name = match name_v {
            Some(Value::String(s)) => Some(js_trim(&s)),
            _ => None,
        };
        if !js_truthy_opt(call_id.as_ref()) || !name.as_ref().is_some_and(|s| !s.is_empty()) {
            return Ok(Value::Null);
        }
        let mut o = Map::new();
        o.insert("type".into(), Value::String("function_call".into()));
        let id_v = prop(item, "id")?;
        if is_native_item_id(id_v.as_ref()) {
            o.insert("id".into(), id_v.unwrap());
        }
        o.insert("call_id".into(), call_id.unwrap());
        o.insert("name".into(), Value::String(name.unwrap()));
        // `arguments`: string → verbatim; else `JSON.stringify(arguments ?? {})`
        let args_v = prop(item, "arguments")?;
        let arguments = match args_v {
            Some(Value::String(s)) => Value::String(s),
            other => {
                // `item.arguments ?? {}` — absent or null → {}
                let v = match other {
                    Some(v) if !v.is_null() => v,
                    _ => Value::Object(Map::new()),
                };
                Value::String(js_json_stringify(&v))
            }
        };
        o.insert("arguments".into(), arguments);
        let status_v = prop(item, "status")?;
        if let Some(Value::String(s)) = status_v {
            o.insert("status".into(), Value::String(s));
        }
        return Ok(Value::Object(o));
    }

    Ok(clean)
}

// ---- ported engine section ----

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------

fn is_marker(v: &Value, key: &str) -> bool {
    matches!(v, Value::Object(o) if o.len() == 1 && o.contains_key(key))
}

/// JS `typeof` (markers included; `typeof null === "object"`).
fn js_typeof_value(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$undefined") {
                    return "undefined";
                }
                if o.contains_key("$utf16") {
                    return "string";
                }
                if o.contains_key("$num") {
                    return "number";
                }
                if o.contains_key("$bigint") {
                    return "bigint";
                }
            }
            "object"
        }
    }
}

/// Whether `v` is JS `undefined` (the `$undefined` marker).
fn is_undef(v: &Value) -> bool {
    is_marker(v, "$undefined")
}

/// Whether `v` is JS `null` or `undefined`.
fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Null) || is_undef(v)
}

fn js_num_marker(v: &Value) -> f64 {
    match v.get("$num").and_then(|n| n.as_str()) {
        Some("NaN") => f64::NAN,
        Some("Infinity") => f64::INFINITY,
        Some("-Infinity") => f64::NEG_INFINITY,
        Some("-0") => -0.0,
        _ => f64::NAN,
    }
}

fn js_num_value(v: &Value) -> f64 {
    if is_marker(v, "$num") {
        js_num_marker(v)
    } else {
        js_values::js::as_number(v).unwrap_or(f64::NAN)
    }
}

/// JS truthiness.
fn js_truthy_value(v: &Value) -> bool {
    match js_typeof_value(v) {
        "undefined" => false,
        "object" => !matches!(v, Value::Null),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => {
            let n = js_num_value(v);
            n != 0.0 && !n.is_nan()
        }
        "bigint" => !matches!(v.get("$bigint"), Some(Value::String(s)) if s == "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => true,
    }
}

/// `a || b` (owned).
fn js_or(a: &Value, b: &Value) -> Value {
    if js_truthy_value(a) {
        a.clone()
    } else {
        b.clone()
    }
}

/// `a ?? b` (owned).
fn js_qq(a: &Value, b: &Value) -> Value {
    if is_nullish(a) { b.clone() } else { a.clone() }
}

/// JS property read `v[key]`; `Ok(None)` = absent. `Err` where JS throws
/// (null/undefined base — primitives yield `None`). `$object` markers are
/// transparent: they encode a plain object that happens to look like a
/// marker, and JS sees the inner object.
fn js_get_value<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if is_marker(v, "$object")
        && let Some(inner) = v.get("$object")
    {
        return js_get_value(inner, key);
    }
    if is_undef(v) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        ));
    }
    if matches!(v, Value::Null) {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        ));
    }
    Ok(match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// `v.prop ?? undefined` (owned).
fn js_prop(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_get_value(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// JS trim whitespace (WhiteSpace + LineTerminator) on UTF-16 units.
fn js_trim_units(units: &[u16]) -> Vec<u16> {
    let is_ws = |u: u16| {
        matches!(
            u,
            0x0009 | 0x000a | 0x000b | 0x000c | 0x000d | 0x0020 | 0x00a0 | 0xfeff
        ) || (0x2000..=0x200a).contains(&u)
            || matches!(u, 0x1680 | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
    };
    let mut s = 0;
    let mut e = units.len();
    while s < e && is_ws(units[s]) {
        s += 1;
    }
    while e > s && is_ws(units[e - 1]) {
        e -= 1;
    }
    units[s..e].to_vec()
}

fn units_eq_str(units: &[u16], s: &str) -> bool {
    units == s.encode_utf16().collect::<Vec<u16>>().as_slice()
}

fn str_is_value(v: &Value, s: &str) -> bool {
    js_typeof_value(v) == "string"
        && units_eq_str(&js_values::js::string_units(v).unwrap_or_default(), s)
}

/// JS `JSON.stringify(value)` for JSON+marker values → the JSON text.
fn js_json_stringify_value(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    js_json_write(v, &mut out)?;
    Ok(out)
}

fn js_json_write(v: &Value, out: &mut String) -> Result<(), String> {
    if is_undef(v) {
        out.push_str("null"); // inside structures undefined → null
        return Ok(());
    }
    match js_typeof_value(v) {
        "undefined" => {
            out.push_str("null");
            Ok(())
        }
        "object" => {
            if matches!(v, Value::Null) {
                out.push_str("null");
                return Ok(());
            }
            if is_marker(v, "$bigint") {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if is_marker(v, "$date") {
                match v.get("$date").and_then(|d| d.as_str()) {
                    Some("Invalid") | None => out.push_str("null"),
                    Some(iso) => js_json_quote_str(iso, out),
                }
                return Ok(());
            }
            if is_marker(v, "$num") {
                match v.get("$num").and_then(|n| n.as_str()) {
                    Some("NaN") | Some("Infinity") | Some("-Infinity") => out.push_str("null"),
                    Some("-0") => out.push('0'),
                    _ => out.push_str("null"),
                }
                return Ok(());
            }
            if is_marker(v, "$bytes") || is_marker(v, "$buffer") {
                let is_buffer = is_marker(v, "$buffer");
                let key = if is_buffer { "$buffer" } else { "$bytes" };
                let bytes = v.get(key).cloned().unwrap_or(Value::Null);
                if is_buffer {
                    // Buffer.prototype.toJSON → {"type":"Buffer","data":[...]}
                    out.push_str("{\"type\":\"Buffer\",\"data\":");
                    js_json_write(&bytes, out)?;
                    out.push('}');
                } else {
                    // Uint8Array → {"0":b,...}
                    out.push('{');
                    if let Value::Array(items) = &bytes {
                        for (i, b) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            out.push_str(&format!("\"{i}\":"));
                            js_json_write(b, out)?;
                        }
                    }
                    out.push('}');
                }
                return Ok(());
            }
            if is_marker(v, "$map") || is_marker(v, "$set") {
                out.push_str("{}");
                return Ok(());
            }
            if is_marker(v, "$object")
                && let Some(inner) = v.get("$object")
            {
                return js_json_write(inner, out);
            }
            if let Value::Array(items) = v {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    js_json_write(item, out)?;
                }
                out.push(']');
                return Ok(());
            }
            out.push('{');
            let mut first = true;
            if let Value::Object(o) = v {
                for (k, val) in o {
                    if is_undef(val) {
                        continue; // undefined object properties are omitted
                    }
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    js_json_quote_str(k, out);
                    out.push(':');
                    js_json_write(val, out)?;
                }
            }
            out.push('}');
            Ok(())
        }
        "boolean" => {
            out.push_str(if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            });
            Ok(())
        }
        "number" => {
            let n = js_num_value(v);
            if n.is_nan() || n.is_infinite() {
                out.push_str("null");
            } else if n == 0.0 {
                out.push('0'); // JSON.stringify(-0) === "0"
            } else {
                out.push_str(&js_values::js::number_to_string(n));
            }
            Ok(())
        }
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        "string" => {
            let units = js_values::js::string_units(v).unwrap_or_default();
            js_json_quote_units(&units, out);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn js_json_quote_str(s: &str, out: &mut String) {
    js_json_quote_units(&s.encode_utf16().collect::<Vec<u16>>(), out);
}

/// JSON string literal escaping per `JSON.stringify`: control chars and
/// lone surrogates as `\uXXXX`, valid surrogate pairs emitted as the char.
fn js_json_quote_units(units: &[u16], out: &mut String) {
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x00..=0x1f => out.push_str(&format!("\\u{:04x}", u)),
            0xd800..=0xdbff => {
                if i + 1 < units.len() && (0xdc00..=0xdfff).contains(&units[i + 1]) {
                    let cp =
                        0x10000 + (((u as u32) - 0xd800) << 10) + ((units[i + 1] as u32) - 0xdc00);
                    if let Some(c) = char::from_u32(cp) {
                        out.push(c);
                    }
                    i += 1;
                } else {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            0xdc00..=0xdfff => out.push_str(&format!("\\u{:04x}", u)),
            _ => {
                if let Some(c) = char::from_u32(u as u32) {
                    out.push(c);
                }
            }
        }
        i += 1;
    }
    out.push('"');
}

// ---------------------------------------------------------------------------
// Ports
// ---------------------------------------------------------------------------

/// Port of `countGrokCliUserTurns` (`open-sse/executors/grok-cli.js:72`).
pub fn count_grok_cli_user_turns_value(
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // if (!Array.isArray(input)) return 1
    let Value::Array(items) = &input else {
        return Ok(Value::from(1));
    };
    let mut n = 0i64;
    for item in items {
        // if (!item || typeof item !== "object" || Array.isArray(item)) continue
        if !js_truthy_value(item)
            || js_typeof_value(item) != "object"
            || matches!(item, Value::Array(_))
        {
            continue;
        }
        // const type_ENGINE = typeof item.type === "string" ? item.type : ""
        let item_type = js_prop(item, "type")?;
        let type_ok = js_typeof_value(&item_type) != "string"
            || js_values::js::string_units(&item_type)
                .is_some_and(|u| u.is_empty() || units_eq_str(&u, "message"));
        if !type_ok {
            continue;
        }
        let role = js_prop(item, "role")?;
        if str_is_value(&role, "user") {
            n += 1;
        }
    }
    Ok(Value::from(n.max(1)))
}

/// Port of `normalizeGrokCliEffort` (`open-sse/executors/grok-cli.js:124`).
pub fn normalize_grok_cli_effort_value(
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let effort = if js_typeof_value(&value) == "string" {
        let units = js_values::js::string_units(&value).unwrap_or_default();
        let trimmed = js_trim_units(&units);
        String::from_utf16_lossy(&trimmed).to_lowercase()
    } else {
        String::new()
    };
    let out = if effort == "max" {
        "xhigh"
    } else if matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh") {
        effort.as_str()
    } else {
        "high"
    };
    Ok(Value::String(out.to_string()))
}

/// `GROK_CLI_TURN_STORE_MAX` (`grok-cli.js:56`) and
/// `MEMORY_CONFIG.sessionTtlMs` (`config/runtimeConfig.js:30`, 2h).
pub const GROK_CLI_TURN_STORE_MAX: usize = 5000;
pub const GROK_CLI_SESSION_TTL_MS: u64 = 2 * 60 * 60 * 1000;

struct TurnEntry {
    turn: u64,
    last_used_ms: u64,
}

/// In-memory per-session turn store (`sessionTurnStore`, grok-cli.js:65).
/// Insertion-ordered (Vec) to mirror JS `Map` eviction of the oldest key.
/// `requestTurnStore` (WeakMap keyed by request object) becomes a
/// string-keyed map: callers pass a stable request key string; entries
/// are bounded by the same cap.
#[derive(Default)]
struct GrokTurnStore {
    sessions: Vec<(String, TurnEntry)>,
    requests: Vec<(String, u64)>,
}

fn grok_turn_store() -> &'static std::sync::Mutex<GrokTurnStore> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<GrokTurnStore>> = std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(GrokTurnStore::default()))
}

/// Test helper — clear in-memory turn counters (`_resetGrokCliTurnStore`).
pub fn _reset_grok_cli_turn_store() {
    if let Ok(mut store) = grok_turn_store().lock() {
        store.sessions.clear();
        store.requests.clear();
    }
}

fn value_key(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Port of `resolveGrokCliTurnIdx` (`open-sse/executors/grok-cli.js:89-113`):
/// monotonic per-session turn index; retries with the same `request_key`
/// reuse the recorded turn.
pub fn resolve_grok_cli_turn_idx(
    session_id: serde_json::Value,
    input: serde_json::Value,
    request_key: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let from_input = count_grok_cli_user_turns(&input);
    let Some(session) = value_key(&session_id) else {
        return Ok(serde_json::Value::from(from_input));
    };
    let req_key = request_key.as_ref().and_then(value_key);
    let now = crate::entropy::now_ms();
    let mut store = grok_turn_store()
        .lock()
        .map_err(|e| format!("grok turn store poisoned: {e}"))?;
    if let Some(rk) = &req_key
        && let Some((_, turn)) = store.requests.iter().find(|(k, _)| k == rk)
    {
        return Ok(serde_json::Value::from(*turn));
    }
    let existing = store
        .sessions
        .iter()
        .position(|(k, _)| k == &session)
        .map(|i| store.sessions.remove(i).1);
    let prev = match &existing {
        Some(e) if now.saturating_sub(e.last_used_ms) <= GROK_CLI_SESSION_TTL_MS => e.turn,
        _ => 0,
    };
    let turn = if prev > 0 {
        from_input.max(prev + u64::from(req_key.is_some()))
    } else {
        from_input
    };
    while store.sessions.len() >= GROK_CLI_TURN_STORE_MAX {
        store.sessions.remove(0);
    }
    store.sessions.push((
        session,
        TurnEntry {
            turn,
            last_used_ms: now,
        },
    ));
    if let Some(rk) = req_key {
        while store.requests.len() >= GROK_CLI_TURN_STORE_MAX {
            store.requests.remove(0);
        }
        store.requests.push((rk, turn));
    }
    Ok(serde_json::Value::from(turn))
}

/// Port of `_getGrokCliTurnStoreSize` (`open-sse/executors/grok-cli.js:120`).
pub fn _get_grok_cli_turn_store_size() -> Result<serde_json::Value, String> {
    let store = grok_turn_store()
        .lock()
        .map_err(|e| format!("grok turn store poisoned: {e}"))?;
    Ok(serde_json::Value::from(store.sessions.len()))
}

fn grok_session_store() -> &'static std::sync::Mutex<Vec<(String, String)>> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<Vec<(String, String)>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn normalized_id(v: Option<&serde_json::Value>) -> Option<String> {
    let s = v?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Port of `resolveGrokCliSessionId` (`open-sse/executors/grok-cli.js:133-146`)
/// over `resolveSessionId` (sessionManager): explicit body ids
/// (`prompt_cache_key`/`session_id`/`conversation_id`/`metadata.user_id`),
/// then session headers, then workspaceId, then a stable per-connection
/// generated id (`randomUUID + Date.now()`, binary style). The
/// assistant-text hash arm cannot fire here because the JS caller passes
/// only the explicit-fields body (no messages).
pub fn resolve_grok_cli_session_id(
    credentials: serde_json::Value,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let explicit = normalized_id(body.get("prompt_cache_key"))
        .or_else(|| normalized_id(body.get("session_id")))
        .or_else(|| normalized_id(body.get("conversation_id")))
        .or_else(|| normalized_id(body.get("metadata").and_then(|m| m.get("user_id"))));
    if let Some(id) = explicit {
        return Ok(serde_json::Value::String(id));
    }
    if let Some(headers) = credentials.get("rawHeaders") {
        for key in [
            "x-session-id",
            "x-conversation-id",
            "session-id",
            "x-client-request-id",
        ] {
            if let Some(id) = normalized_id(headers.get(key)) {
                return Ok(serde_json::Value::String(id));
            }
        }
    }
    if let Some(ws) = normalized_id(
        credentials
            .get("providerSpecificData")
            .and_then(|p| p.get("workspaceId")),
    ) {
        return Ok(serde_json::Value::String(ws));
    }
    let connection = normalized_id(credentials.get("connectionId"))
        .or_else(|| normalized_id(credentials.get("id")));
    let generated = || {
        format!(
            "{}{}",
            crate::entropy::random_uuid(),
            crate::entropy::now_ms()
        )
    };
    let Some(conn) = connection else {
        return Ok(serde_json::Value::String(generated()));
    };
    let mut store = grok_session_store()
        .lock()
        .map_err(|e| format!("grok session store poisoned: {e}"))?;
    if let Some((_, id)) = store.iter().find(|(k, _)| k == &conn) {
        return Ok(serde_json::Value::String(id.clone()));
    }
    let id = generated();
    while store.len() >= GROK_CLI_TURN_STORE_MAX {
        store.remove(0);
    }
    store.push((conn, id.clone()));
    Ok(serde_json::Value::String(id))
}

/// Port of `normalizeGrokCliInput` (`open-sse/executors/grok-cli.js:209`).
///
/// The original changes `body` in place: this port takes it by `&mut` and must leave it as the original does. `record` keeps the arguments after each call and the output; `diff` compares both.
pub fn normalize_grok_cli_input_value(
    body: &mut serde_json::Value,
) -> Result<serde_json::Value, String> {
    // if (!Array.isArray(body?.input)) return body — `body?.` on null/undefined
    // yields undefined; primitives yield undefined too.
    if is_nullish(body) || js_typeof_value(body) != "object" {
        return Ok(body.clone());
    }
    let input_v = js_get_value(body, "input")?.cloned();
    let Some(Value::Array(items)) = input_v else {
        return Ok(body.clone());
    };

    // body.input.map(normalizeGrokCliInputItem).filter(Boolean)
    let mut normalized: Vec<Value> = Vec::new();
    for item in &items {
        let mapped = normalize_grok_cli_input_item(item)?;
        if js_truthy_value(&mapped) {
            normalized.push(mapped);
        }
    }

    // callIds = new Set(normalized.filter(fc && call_id).map(call_id))
    let mut call_ids: Vec<Value> = Vec::new();
    for item in &normalized {
        if str_is_value(&js_prop(item, "type")?, "function_call") {
            let cid = js_prop(item, "call_id")?;
            if js_truthy_value(&cid) && !call_ids.iter().any(|c| js_same_value_zero(c, &cid)) {
                call_ids.push(cid);
            }
        }
    }

    // body.input = normalized.filter(item => item?.type !== "function_call_output" || callIds.has(item.call_id))
    let filtered: Vec<Value> = normalized
        .into_iter()
        .filter(|item| {
            let is_fco =
                js_prop(item, "type").is_ok_and(|t| str_is_value(&t, "function_call_output"));
            if !is_fco {
                return true;
            }
            js_prop(item, "call_id")
                .is_ok_and(|c| call_ids.iter().any(|k| js_same_value_zero(k, &c)))
        })
        .collect();

    if let Value::Object(o) = body {
        o.insert("input".to_string(), Value::Array(filtered));
    }
    Ok(body.clone())
}

/// JS `Set` membership (SameValueZero). Objects compare by reference — over
/// the JSON wire each object is distinct, so object pairs never match.
fn js_same_value_zero(a: &Value, b: &Value) -> bool {
    match (js_typeof_value(a), js_typeof_value(b)) {
        ("number", "number") => {
            let (x, y) = (js_num_value(a), js_num_value(b));
            x == y || (x.is_nan() && y.is_nan())
        }
        ("string", "string") => js_values::js::string_units(a) == js_values::js::string_units(b),
        ("bigint", "bigint") => a == b,
        ("undefined", "undefined") => true,
        ("object", "object") => matches!(a, Value::Null) && matches!(b, Value::Null),
        ("boolean", "boolean") => a == b,
        _ => false,
    }
}

fn normalize_grok_cli_input_item(item: &Value) -> Result<Value, String> {
    // if (!item || typeof item !== "object" || Array.isArray(item)) return item
    if !js_truthy_value(item)
        || js_typeof_value(item) != "object"
        || matches!(item, Value::Array(_))
    {
        return Ok(item.clone());
    }
    // const { internal_chat_message_metadata_passthrough: _m, ...clean } = item
    // ($object markers unwrap to the plain object JS actually sees.)
    let eff: &Value = if is_marker(item, "$object") {
        item.get("$object").map(|v| v as &Value).unwrap_or(item)
    } else {
        item
    };
    let clean = match eff {
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, v) in o {
                if k != "internal_chat_message_metadata_passthrough" {
                    m.insert(k.clone(), v.clone());
                }
            }
            let mut v = Value::Object(m);
            // Re-wrap if the spread result itself looks like a marker, so
            if is_marker(&v, "$utf16")
                || is_marker(&v, "$num")
                || is_marker(&v, "$bigint")
                || is_marker(&v, "$date")
                || is_marker(&v, "$bytes")
                || is_marker(&v, "$buffer")
                || is_marker(&v, "$map")
                || is_marker(&v, "$set")
                || is_marker(&v, "$undefined")
            {
                v = serde_json::json!({ "$object": v });
            }
            v
        }
        other => other.clone(),
    };

    let item_type = js_prop(item, "type")?;

    if str_is_value(&item_type, "reasoning") {
        let id = js_prop(item, "id")?;
        let enc = js_prop(item, "encrypted_content")?;
        if !(is_native_grok_cli_item_id(&id) && js_typeof_value(&enc) == "string") {
            return Ok(Value::Null);
        }
        return Ok(clean);
    }

    if str_is_value(&item_type, "custom_tool_call") {
        let call_id = js_or(&js_prop(item, "call_id")?, &js_prop(item, "id")?);
        let name_v = js_prop(item, "name")?;
        let name = if js_typeof_value(&name_v) == "string" {
            js_values::js::utf16_string(&js_trim_units(
                &js_values::js::string_units(&name_v).unwrap_or_default(),
            ))
        } else {
            js_values::js::undefined()
        };
        if !js_truthy_value(&call_id) || !js_truthy_value(&name) {
            return Ok(Value::Null);
        }
        // arguments: JSON.stringify({ input: stringifyGrokCliToolOutput(item.input ?? item.arguments) })
        let tool_out = stringify_grok_cli_tool_output(&js_qq(
            &js_prop(item, "input")?,
            &js_prop(item, "arguments")?,
        ))?;
        let mut args = String::from("{\"input\":");
        js_json_quote_units(&tool_out, &mut args);
        args.push('}');
        let mut o = Map::new();
        o.insert("type".into(), Value::String("function_call".into()));
        o.insert("call_id".into(), call_id);
        o.insert("name".into(), name);
        o.insert("arguments".into(), Value::String(args));
        return Ok(Value::Object(o));
    }

    if str_is_value(&item_type, "custom_tool_call_output")
        || str_is_value(&item_type, "function_call_output")
    {
        let call_id = js_or(&js_prop(item, "call_id")?, &js_prop(item, "id")?);
        if !js_truthy_value(&call_id) {
            return Ok(Value::Null);
        }
        let out_units = stringify_grok_cli_tool_output(&js_prop(item, "output")?)?;
        let mut o = Map::new();
        o.insert("type".into(), Value::String("function_call_output".into()));
        o.insert("call_id".into(), call_id);
        o.insert("output".into(), js_values::js::utf16_string(&out_units));
        return Ok(Value::Object(o));
    }

    if str_is_value(&item_type, "function_call") {
        let call_id = js_or(&js_prop(item, "call_id")?, &js_prop(item, "id")?);
        let name_v = js_prop(item, "name")?;
        let name = if js_typeof_value(&name_v) == "string" {
            js_values::js::utf16_string(&js_trim_units(
                &js_values::js::string_units(&name_v).unwrap_or_default(),
            ))
        } else {
            js_values::js::undefined()
        };
        if !js_truthy_value(&call_id) || !js_truthy_value(&name) {
            return Ok(Value::Null);
        }
        let mut o = Map::new();
        o.insert("type".into(), Value::String("function_call".into()));
        let id_v = js_prop(item, "id")?;
        if is_native_grok_cli_item_id(&id_v) {
            o.insert("id".into(), id_v);
        }
        o.insert("call_id".into(), call_id);
        o.insert("name".into(), name);
        let args_v = js_prop(item, "arguments")?;
        let arguments = if js_typeof_value(&args_v) == "string" {
            args_v
        } else {
            Value::String(js_json_stringify_value(&js_qq(
                &args_v,
                &Value::Object(Map::new()),
            ))?)
        };
        o.insert("arguments".into(), arguments);
        let status_v = js_prop(item, "status")?;
        if js_typeof_value(&status_v) == "string" {
            o.insert("status".into(), status_v);
        }
        return Ok(Value::Object(o));
    }

    Ok(clean)
}

/// `stringifyGrokCliToolOutput`: string → itself; undefined → "";
/// else `JSON.stringify(output)` (which throws on BigInt — propagated).
/// Returns UTF-16 units.
fn stringify_grok_cli_tool_output(output: &Value) -> Result<Vec<u16>, String> {
    if js_typeof_value(output) == "string" {
        return Ok(js_values::js::string_units(output).unwrap_or_default());
    }
    if is_undef(output) {
        return Ok(Vec::new());
    }
    js_json_stringify_value(output).map(|s| s.encode_utf16().collect())
}

/// `/^(?:rs|msg|fc)_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i`
fn is_native_grok_cli_item_id(id: &Value) -> bool {
    if js_typeof_value(id) != "string" {
        return false;
    }
    let units = js_values::js::string_units(id).unwrap_or_default();
    let s = String::from_utf16_lossy(&units);
    let b = s.as_bytes();
    let prefix_len = if b.starts_with(b"rs_") {
        3
    } else if b.starts_with(b"msg_") {
        4
    } else if b.starts_with(b"fc_") {
        3
    } else {
        return false;
    };
    let is_hex_i = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c.to_ascii_lowercase());
    let groups = [8usize, 4, 4, 4, 12];
    let mut i = prefix_len;
    for (gi, &len) in groups.iter().enumerate() {
        if i + len > b.len() || !b[i..i + len].iter().all(|&c| is_hex_i(c)) {
            return false;
        }
        i += len;
        if gi < groups.len() - 1 {
            if i >= b.len() || b[i] != b'-' {
                return false;
            }
            i += 1;
        }
    }
    i == b.len()
}
