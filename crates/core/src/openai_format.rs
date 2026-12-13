#![forbid(unsafe_code)]

//! The Rust port of `js/9router/open-sse/translator/formats/openai.js`.
//!
//! `filterToOpenAIFormat` mutates `body` in place and returns it; over the
//! wire the returned value IS the mutated clone, which matches every caller
//! (`result = filterToOpenAIFormat(result, …)`).

use serde_json::{Map, Value};

// ── JS value helpers ─────────────────────────────────────────────────────────

const KNOWN_MARKERS: [&str; 9] = [
    "$undefined",
    "$utf16",
    "$num",
    "$bigint",
    "$date",
    "$bytes",
    "$buffer",
    "$map",
    "$set",
];

fn marker(v: &Value) -> Option<(&str, &Value)> {
    if let Value::Object(m) = v
        && m.len() == 1
    {
        let (k, val) = m.iter().next().unwrap();
        if KNOWN_MARKERS.contains(&k.as_str()) {
            return Some((k.as_str(), val));
        }
    }
    None
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => match marker(v) {
            Some(("$undefined", _)) => "undefined",
            Some(("$num", _)) => "number",
            Some(("$utf16", _)) => "string",
            Some(("$bigint", _)) => "bigint",
            _ => "object",
        },
    }
}

fn js_truthy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "object" => v != &Value::Null,
        "boolean" => v == &Value::Bool(true),
        "number" => match marker(v) {
            Some(("$num", _)) => js_values::js::as_number(v)
                .map(|f| f != 0.0 && !f.is_nan())
                .unwrap_or(false),
            _ => v.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        },
        "string" => !string_units_of(v).is_empty(),
        "bigint" => match marker(v) {
            Some(("$bigint", n)) => n.as_str().map(|s| s != "0").unwrap_or(true),
            _ => true,
        },
        _ => true,
    }
}

fn string_units_of(v: &Value) -> Vec<u16> {
    match marker(v) {
        Some(("$utf16", u)) => u
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_f64().map(|f| f as u16))
                    .collect()
            })
            .unwrap_or_default(),
        _ => js_values::js::string_units(v).unwrap_or_default(),
    }
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn val_of(u: &[u16]) -> Value {
    js_values::js::utf16_string(u)
}

fn val_of_str(s: &str) -> Value {
    val_of(&u16s(s))
}

/// JS property read `v[key]`: throws TypeError on null/undefined; primitives
/// box (named props absent over the wire); objects/arrays look up own props.
fn js_prop_read<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match js_typeof(v) {
        "undefined" => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        "object" if v == &Value::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        )),
        "object" => {
            if let Value::Object(m) = v {
                if marker(v).map(|m| m.0) == Some("$map") {
                    return Ok(None); // JS Map has no string-keyed props
                }
                Ok(m.get(key))
            } else {
                Ok(None) // arrays: no such own prop over the wire
            }
        }
        _ => Ok(None), // primitives box; named props absent
    }
}

/// JS `String(value)` — full ToPrimitive→ToString for the wire domain.
/// `$date` renders V8's Date.toString shape in UTC (the host zone name is
/// not reproducible without ICU data — same approximation as
/// responsesapi-rs; recorded host-TZ outputs are inherently non-portable).
fn js_to_string(v: &Value) -> Result<Vec<u16>, String> {
    match js_typeof(v) {
        "undefined" => Ok(u16s("undefined")),
        "object" => {
            if v == &Value::Null {
                return Ok(u16s("null"));
            }
            match marker(v) {
                Some(("$num", _)) => Ok(js_values::js::string_units(v).unwrap_or_default()),
                Some(("$utf16", _)) | Some(("$bigint", _)) => Ok(string_units_of(v)),
                Some(("$date", _)) => js_date_to_string(v),
                Some(("$map", _)) => Ok(u16s("[object Map]")),
                Some(("$set", _)) => Ok(u16s("[object Set]")),
                Some(("$bytes", b)) => {
                    // Uint8Array.prototype.toString → Array join(",")
                    let mut parts: Vec<Vec<u16>> = Vec::new();
                    if let Some(a) = b.as_array() {
                        for item in a {
                            parts.push(js_to_string(item)?);
                        }
                    }
                    Ok(join_units(&parts))
                }
                Some(("$buffer", b)) => {
                    // Buffer.prototype.toString() → utf8 with U+FFFD
                    let bytes: Vec<u8> = b
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_u64().map(|n| n as u8))
                                .collect()
                        })
                        .unwrap_or_default();
                    Ok(u16s(&String::from_utf8_lossy(&bytes)))
                }
                _ => {
                    if let Value::Array(a) = v {
                        // Array.prototype.toString → join(","), nullish → ""
                        let mut parts: Vec<Vec<u16>> = Vec::new();
                        for item in a {
                            if loose_nullish(item) {
                                parts.push(Vec::new());
                            } else {
                                parts.push(js_to_string(item)?);
                            }
                        }
                        Ok(join_units(&parts))
                    } else {
                        Ok(u16s("[object Object]"))
                    }
                }
            }
        }
        "boolean" => Ok(u16s(if v == &Value::Bool(true) {
            "true"
        } else {
            "false"
        })),
        "number" => {
            let f = match marker(v) {
                Some(("$num", _)) => js_values::js::as_number(v).unwrap_or(f64::NAN),
                _ => v.as_f64().unwrap_or(f64::NAN),
            };
            Ok(u16s(&js_values::js::number_to_string(f)))
        }
        "string" => Ok(string_units_of(v)),
        "bigint" => {
            if let Some(("$bigint", n)) = marker(v)
                && let Some(s) = n.as_str()
            {
                return Ok(u16s(s));
            }
            Ok(string_units_of(v))
        }
        _ => Err("TypeError: Cannot convert object to primitive value".into()),
    }
}

fn join_units(parts: &[Vec<u16>]) -> Vec<u16> {
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(b',' as u16);
        }
        out.extend(p.iter().copied());
    }
    out
}

/// `String(date)` — V8 `Date.prototype.toString` in the host zone
/// (see `v8_date_to_string` for the one residual: the ICU long zone
/// name on non-UTC hosts).
fn js_date_to_string(v: &Value) -> Result<Vec<u16>, String> {
    if let Some(("$date", d)) = marker(v)
        && let Some(s) = d.as_str()
    {
        if s == "Invalid" {
            return Ok(u16s("Invalid Date"));
        }
        return Ok(u16s(&v8_date_to_string(s)));
    }
    Ok(u16s("Invalid Date"))
}

/// V8 `Date.prototype.toString` for a `$date` payload (ISO string from
/// `toISOString`, or `"Invalid"` handled by the caller): local wall time
/// with `GMT±HHMM` offset, exactly as V8 renders it — weekday, month
/// name, zero-padded day/time, year zero-padded to 4 (`0999`, `-0001`,
/// plain beyond ±9999). The host offset/DST come from chrono's local
/// zone, matching the JS host. Residual divergence: the parenthetical
/// zone *name* is ICU's long name in V8 (`Eastern Standard Time`);
/// without ICU data we emit `Coordinated Universal Time` at offset 0
/// (exact under `TZ=UTC`, the recorder) and chrono's abbreviation
/// (`EST`) otherwise — the wall time and numeric offset are exact.
fn v8_date_to_string(iso: &str) -> String {
    // Parse `[-+]YYYYYY-MM-DDTHH:MM:SS[.fff]Z` (toISOString shape).
    let (sign, rest) = match iso.strip_prefix('-') {
        Some(r) => (-1i64, r),
        None => (1, iso.strip_prefix('+').unwrap_or(iso)),
    };
    let mut parts = rest.splitn(2, '-');
    let (Some(ystr), Some(tail)) = (parts.next(), parts.next()) else {
        return iso.to_string();
    };
    let Ok(year_abs) = ystr.parse::<i64>() else {
        return iso.to_string();
    };
    let year = sign * year_abs;
    let num = |s: &str| s.parse::<i64>().unwrap_or(0);
    let b = tail.as_bytes();
    if b.len() < 14 {
        return iso.to_string();
    }
    let (mo, d) = (num(&tail[0..2]), num(&tail[3..5]));
    let (h, mi, se) = (num(&tail[6..8]), num(&tail[9..11]), num(&tail[12..14]));
    // days_from_civil (Howard Hinnant), then epoch ms.
    let y = if mo <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let epoch_ms = (days * 86_400 + h * 3600 + mi * 60 + se) * 1000;
    const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let fmt_year = |y: i64| {
        if (0..=9999).contains(&y) {
            format!("{y:04}")
        } else if (-9999..0).contains(&y) {
            format!("-{:04}", -y)
        } else {
            y.to_string()
        }
    };
    if let Some(dt) = chrono::DateTime::from_timestamp_millis(epoch_ms) {
        use chrono::{Datelike, Timelike};
        let local = dt.with_timezone(&chrono::Local);
        let off = local.offset().local_minus_utc();
        let (sign_c, aoff) = if off < 0 { ('-', -off) } else { ('+', off) };
        let zone_name = if off == 0 {
            "Coordinated Universal Time".to_string()
        } else {
            local.format("%Z").to_string()
        };
        return format!(
            "{} {} {:02} {} {:02}:{:02}:{:02} GMT{}{:02}{:02} ({})",
            WD[local.weekday().num_days_from_sunday() as usize],
            MO[(local.month() - 1) as usize],
            local.day(),
            fmt_year(i64::from(local.year())),
            local.hour(),
            local.minute(),
            local.second(),
            sign_c,
            aoff / 3600,
            (aoff % 3600) / 60,
            zone_name
        );
    }
    // Outside chrono's range: render in UTC (offset 0 name is exact).
    let wd = (days + 4).rem_euclid(7) as usize;
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        WD[wd],
        MO[(mo.clamp(1, 12) - 1) as usize],
        d,
        fmt_year(year),
        h,
        mi,
        se
    )
}

/// JS `String.prototype.trim` on UTF-16 units (ECMAScript WhiteSpace +
/// LineTerminator set).
fn js_trim_units(u: &[u16]) -> Vec<u16> {
    fn is_js_ws(c: u16) -> bool {
        matches!(
            c,
            0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029
                | 0x202F | 0x205F | 0x3000 | 0xFEFF
        )
    }
    let mut s = 0usize;
    let mut e = u.len();
    while s < e && is_js_ws(u[s]) {
        s += 1;
    }
    while e > s && is_js_ws(u[e - 1]) {
        e -= 1;
    }
    u[s..e].to_vec()
}

/// `b.text?.trim()` inside the keep-filter: only evaluated when
/// `b.type === "text"`. Err when text is non-string non-nullish.
fn text_trim_nonempty(b: &Value) -> Result<bool, String> {
    let Some(t) = js_prop_read(b, "text")? else {
        return Ok(false);
    };
    if loose_nullish(t) {
        return Ok(false);
    }
    if js_typeof(t) != "string" {
        return Err("TypeError: b.text?.trim is not a function".into());
    }
    Ok(!js_trim_units(&string_units_of(t)).is_empty())
}

fn loose_nullish(v: &Value) -> bool {
    v == &Value::Null || js_typeof(v) == "undefined"
}

/// `obj[key] = value` — preserve_order keeps existing key positions.
fn js_set(m: &mut Map<String, Value>, k: &str, v: Value) {
    m.insert(k.to_string(), v);
}

const VALID_OPENAI_CONTENT_TYPES: [&str; 6] = [
    "text",
    "image_url",
    "image",
    "input_audio",
    "audio_url",
    "file",
];

fn is_content_type(t: Option<&Value>) -> bool {
    match t {
        Some(v) if js_typeof(v) == "string" => {
            let u = string_units_of(v);
            VALID_OPENAI_CONTENT_TYPES.iter().any(|c| u == u16s(c))
        }
        _ => false,
    }
}

fn type_is(t: Option<&Value>, s: &str) -> bool {
    match t {
        Some(v) if js_typeof(v) == "string" => string_units_of(v) == u16s(s),
        _ => false,
    }
}

/// `const { signature, cache_control, ...rest } = block; return
/// keepCache && cache_control ? { ...rest, cache_control } : rest;`
/// — signature and cache_control are always destructured out; cache_control
/// is re-appended LAST only when keepCache && truthy(cache_control).
fn strip_block(block: &Value, keep_cache: bool) -> Result<Value, String> {
    // destructuring binds `signature` first — null/undefined throw here,
    // before `cache_control` is ever read.
    match js_typeof(block) {
        "undefined" => {
            return Err(
                "TypeError: Cannot destructure property 'signature' of 'block' as it is undefined"
                    .into(),
            );
        }
        "object" if block == &Value::Null => {
            return Err(
                "TypeError: Cannot destructure property 'signature' of 'block' as it is null"
                    .into(),
            );
        }
        _ => {}
    }
    let cc = js_prop_read(block, "cache_control")?.cloned();
    let reappend = keep_cache && cc.as_ref().map(js_truthy).unwrap_or(false);

    let mut out = match js_typeof(block) {
        "object" => {
            let mut m = Map::new();
            match block {
                Value::Object(src) => {
                    for (k, v) in src {
                        if k == "signature" || k == "cache_control" {
                            continue;
                        }
                        m.insert(k.clone(), v.clone());
                    }
                }
                Value::Array(a) => {
                    for (i, v) in a.iter().enumerate() {
                        let k = i.to_string();
                        if k == "signature" || k == "cache_control" {
                            continue;
                        }
                        m.insert(k, v.clone());
                    }
                }
                _ => {}
            }
            m
        }
        "string" => {
            // rest of a string primitive → own enumerable index props
            let u = string_units_of(block);
            let mut m = Map::new();
            for (i, &c) in u.iter().enumerate() {
                let k = i.to_string();
                if k == "signature" || k == "cache_control" {
                    continue;
                }
                m.insert(k, val_of(&[c]));
            }
            m
        }
        _ => Map::new(),
    };
    if reappend {
        js_set(&mut out, "cache_control", cc.unwrap_or(Value::Null));
    }
    Ok(Value::Object(out))
}

/// `{ ...msg, [key]: val }` for the object/array/string spread domain.
fn spread_with(msg: &Value, key: &str, val: Value) -> Value {
    let mut m = match msg {
        Value::Object(o) => o.clone(),
        Value::Array(a) => {
            let mut mm = Map::new();
            for (i, v) in a.iter().enumerate() {
                mm.insert(i.to_string(), v.clone());
            }
            mm
        }
        Value::String(_) => {
            let mut mm = Map::new();
            for (i, u) in string_units_of(msg).iter().enumerate() {
                mm.insert(i.to_string(), val_of(&[*u]));
            }
            mm
        }
        _ => Map::new(),
    };
    js_set(&mut m, key, val);
    Value::Object(m)
}

fn default_parameters() -> Value {
    let mut p = Map::new();
    js_set(&mut p, "type", val_of_str("object"));
    js_set(&mut p, "properties", Value::Object(Map::new()));
    Value::Object(p)
}

/// Port of `filterToOpenAIFormat` (`openai.js:10`).
/// `opts` arrives as a plain `Value` (not `Option`) so explicit `null`
/// stays distinguishable from `undefined`: JS `opts = {}` defaults only on
/// undefined; `null.preserveCacheControl` throws.
pub fn filter_to_open_ai_format_value(body: Value, opts: Value) -> Result<Value, String> {
    // if (!body.messages || !Array.isArray(body.messages)) return body
    let msgs_v = js_prop_read(&body, "messages")?.cloned();
    let proceed = match &msgs_v {
        Some(v) => js_truthy(v) && matches!(v, Value::Array(_)),
        None => false,
    };
    if !proceed {
        return Ok(body);
    }
    let Value::Array(orig_msgs) = msgs_v.unwrap_or(Value::Array(vec![])) else {
        return Ok(body);
    };

    // opts = {} applies to undefined only; null stays null and throws on
    // .preserveCacheControl below.
    let opts_v = if js_typeof(&opts) == "undefined" {
        Value::Object(Map::new())
    } else {
        opts
    };
    let keep_cache = js_prop_read(&opts_v, "preserveCacheControl")?
        .map(js_truthy)
        .unwrap_or(false);

    // ── pass 1: normalize each message ──
    let mut mapped: Vec<Value> = Vec::with_capacity(orig_msgs.len());
    for msg in &orig_msgs {
        // developer → system (msg reassigned, then falls through to the
        // same tool/assistant/content checks with role === "system")
        let mut cur = msg.clone();
        if type_is(js_prop_read(&cur, "role")?, "developer") {
            cur = spread_with(&cur, "role", val_of_str("system"));
        }
        let role = js_prop_read(&cur, "role")?;
        if type_is(role, "tool") {
            mapped.push(cur);
            continue;
        }
        if type_is(role, "assistant") {
            let tc = js_prop_read(&cur, "tool_calls")?;
            if tc.map(js_truthy).unwrap_or(false) {
                mapped.push(cur);
                continue;
            }
        }
        let content = js_prop_read(&cur, "content")?.cloned();
        if content
            .as_ref()
            .map(|c| js_typeof(c) == "string")
            .unwrap_or(false)
        {
            mapped.push(cur);
            continue;
        }
        if let Some(Value::Array(parts)) = content {
            let mut filtered: Vec<Value> = Vec::new();
            for block in &parts {
                let bt = js_prop_read(block, "type")?;
                if type_is(bt, "thinking") || type_is(bt, "redacted_thinking") {
                    continue;
                }
                if is_content_type(bt) {
                    filtered.push(strip_block(block, keep_cache)?);
                } else if type_is(bt, "tool_use") {
                    continue;
                } else if type_is(bt, "tool_result") {
                    filtered.push(strip_block(block, keep_cache)?);
                }
                // other block types dropped silently
            }
            if filtered.is_empty() {
                let mut t = Map::new();
                js_set(&mut t, "type", val_of_str("text"));
                js_set(&mut t, "text", val_of_str(""));
                filtered.push(Value::Object(t));
            }
            mapped.push(spread_with(&cur, "content", Value::Array(filtered)));
            continue;
        }
        mapped.push(cur);
    }

    // ── pass 2: drop empty-text messages ──
    let mut kept: Vec<Value> = Vec::new();
    for msg in mapped {
        let role = js_prop_read(&msg, "role")?;
        if type_is(role, "tool") {
            kept.push(msg);
            continue;
        }
        if type_is(role, "assistant") {
            let tc = js_prop_read(&msg, "tool_calls")?;
            if tc.map(js_truthy).unwrap_or(false) {
                kept.push(msg);
                continue;
            }
        }
        let keep = match js_prop_read(&msg, "content")? {
            Some(c) if js_typeof(c) == "string" => !js_trim_units(&string_units_of(c)).is_empty(),
            Some(Value::Array(parts)) => {
                let mut any = false;
                for b in parts {
                    let bt = js_prop_read(b, "type")?;
                    let is_text = type_is(bt, "text");
                    if (is_text && text_trim_nonempty(b)?) || !is_text {
                        any = true;
                        break;
                    }
                }
                any
            }
            _ => true,
        };
        if keep {
            kept.push(msg);
        }
    }

    // tools / tool_choice are read from the original body — pass 1 only
    // replaced `messages`, so these are identical either way.
    let tools_v = js_prop_read(&body, "tools")?.cloned();
    let tc_v = js_prop_read(&body, "tool_choice")?.cloned();

    // ── mutate body: messages, tools, tool_choice ──
    let Value::Object(mut bm) = body else {
        // unreachable: only objects carry a messages array prop
        return Ok(Value::Object(Map::new()));
    };
    js_set(&mut bm, "messages", Value::Array(kept));

    if let Some(tv) = tools_v
        && js_truthy(&tv)
        && let Value::Array(titems) = tv
    {
        if titems.is_empty() {
            bm.shift_remove("tools");
        } else {
            let mut flat: Vec<Value> = Vec::new();
            for tool in &titems {
                let ttype = js_prop_read(tool, "type")?;
                let tfunc = js_prop_read(tool, "function")?;
                if type_is(ttype, "function") && tfunc.map(js_truthy).unwrap_or(false) {
                    flat.push(tool.clone());
                    continue;
                }
                let name = js_prop_read(tool, "name")?.cloned();
                let input_schema = js_prop_read(tool, "input_schema")?;
                let description = js_prop_read(tool, "description")?;
                let name_truthy = name.as_ref().map(js_truthy).unwrap_or(false);
                let schema_or_desc = input_schema.map(js_truthy).unwrap_or(false)
                    || description.map(js_truthy).unwrap_or(false);
                if name_truthy && schema_or_desc {
                    let desc_src = match description {
                        Some(d) if js_truthy(d) => d.clone(),
                        _ => val_of_str(""),
                    };
                    let desc_units = js_to_string(&desc_src)?;
                    let params = match input_schema {
                        Some(s) if js_truthy(s) => s.clone(),
                        _ => default_parameters(),
                    };
                    let mut f = Map::new();
                    js_set(&mut f, "name", name.unwrap_or(Value::Null));
                    js_set(&mut f, "description", val_of(&desc_units));
                    js_set(&mut f, "parameters", params);
                    let mut t = Map::new();
                    js_set(&mut t, "type", val_of_str("function"));
                    js_set(&mut t, "function", Value::Object(f));
                    flat.push(Value::Object(t));
                    continue;
                }
                let fdecls = js_prop_read(tool, "functionDeclarations")?;
                if let Some(fv) = fdecls
                    && js_truthy(fv)
                    && let Value::Array(fns) = fv
                {
                    for fn_ in fns {
                        let fname = js_prop_read(fn_, "name")?.cloned();
                        let fdesc = js_prop_read(fn_, "description")?;
                        let fparams = js_prop_read(fn_, "parameters")?;
                        let desc_src = match fdesc {
                            Some(d) if js_truthy(d) => d.clone(),
                            _ => val_of_str(""),
                        };
                        let desc_units = js_to_string(&desc_src)?;
                        let params = match fparams {
                            Some(s) if js_truthy(s) => s.clone(),
                            _ => default_parameters(),
                        };
                        let mut f = Map::new();
                        js_set(&mut f, "name", fname.unwrap_or(Value::Null));
                        js_set(&mut f, "description", val_of(&desc_units));
                        js_set(&mut f, "parameters", params);
                        let mut t = Map::new();
                        js_set(&mut t, "type", val_of_str("function"));
                        js_set(&mut t, "function", Value::Object(f));
                        flat.push(Value::Object(t));
                    }
                    continue;
                }
                flat.push(tool.clone());
            }
            js_set(&mut bm, "tools", Value::Array(flat));
        }
    }

    // tool_choice normalization
    if let Some(tc) = tc_v
        && js_truthy(&tc)
        && js_typeof(&tc) == "object"
    {
        let ctype = js_prop_read(&tc, "type")?;
        if type_is(ctype, "auto") {
            js_set(&mut bm, "tool_choice", val_of_str("auto"));
        } else if type_is(ctype, "any") {
            js_set(&mut bm, "tool_choice", val_of_str("required"));
        } else if type_is(ctype, "tool") {
            let cname = js_prop_read(&tc, "name")?.cloned();
            if cname.as_ref().map(js_truthy).unwrap_or(false) {
                let mut f = Map::new();
                js_set(&mut f, "name", cname.unwrap_or(Value::Null));
                let mut t = Map::new();
                js_set(&mut t, "type", val_of_str("function"));
                js_set(&mut t, "function", Value::Object(f));
                js_set(&mut bm, "tool_choice", Value::Object(t));
            }
        }
    }

    Ok(Value::Object(bm))
}

// OpenAI message-format filter — `filterToOpenAIFormat`.
//
// Real-Rust port of `open-sse/translator/formats/openai.js`, migrated
// mutates `body` in place (the `messages`, `tools` and
// `tool_choice` keys) and returns `body`; the typed API mirrors that
// exactly: `body` is mutated in place and the function returns
// `Ok(())`.
//
// Behavior (see `src/port.rs`, which graduated to the
// implementation — it is pure `serde_json`, no N-API):
// - Early return (no mutation): `body.messages` missing/falsy or not
//   an array.
// - Pass 1 normalizes each message: `developer`→`system`; `tool`
//   role and assistant messages with truthy `tool_calls` pass
//   through; string `content` passes through; array `content` is
//   filtered to OpenAI block types (`text`, `image_url`, `image`,
//   `input_audio`, `audio_url`, `file`, `tool_result`), dropping
//   `thinking`/`redacted_thinking`/`tool_use`/unknown blocks;
//   `signature`/`cache_control` are stripped from kept blocks
//   (`cache_control` re-appended last only when
//   `opts.preserveCacheControl` is truthy). An all-dropped content
//   array becomes `[{type:"text",text:""}]`.
// - Pass 2 drops messages whose content is empty after trim
//   (string content trimmed; array content kept if any non-text
//   block or any text block with non-empty trimmed `text`).
// - `tools` is flattened: `{type:"function",function}` kept;
//   `{name, input_schema|description}` wrapped into OpenAI function
//   shape; `functionDeclarations` expanded likewise; empty `tools`
//   array removes the key.
// - `tool_choice`: `{type:"auto"}`→`"auto"`, `{type:"any"}`→
//   `"required"`, `{type:"tool",name}`→`{type:"function",
//   function:{name}}`.
//
// `tests/unit.rs` covers each branch.
//
// Documented divergences from the JS original
// (`INTENTIONAL_CHANGE` candidates — see
// docs/migration/real-crate-migration.md):
// - **`opts` is `Option<&Value>`.** JS `opts = {}` defaults only on
//   `undefined`; `null` throws a TypeError on
//   `.preserveCacheControl`. `None` maps to the `{}` default;
//   `Some(&Value::Null)` reproduces the throw. Other values pass
//   through verbatim.
// - **Return is `Result<(), String>`.** JS returns the mutated
//   `body`; since `body` is already `&mut`, the typed API returns
//   only the error channel. Error strings keep the JS
//   `"TypeError: …"` prefix — the N-API adapter and recorded corpus
//   depend on that shape.
// - **Wire-marker values** (`$undefined`, `$num`, `$utf16`,
//   `$bigint`, `$date`, `$map`, `$set`, `$bytes`, `$buffer`) ARE
//   honored by the port (it implements the JS semantics for them);
//   the typed API accepts them inside `body`/`opts` `Value`s exactly
//   like plain JSON.
// - **`$date` stringification** renders V8's `Date.toString` in the
//   host zone (wall time + `GMT±HHMM` exact via chrono); only the
//   parenthetical ICU long zone name on non-UTC hosts is approximated
//   by the abbreviation — see `v8_date_to_string`.
//
// ## Transition artifacts
//
// `src/{js,utf16,port}.rs` are pure Rust (`serde_json` + optional
// `js-bridge` re-export) and graduated to the implementation.
// wire transition glue, compiled only under the non-default
// `js/9router/open-sse/translator/formats/openai.js` keep working
// during the JS→Rust transition. They are slated for deletion — see
// the feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is
// deleted.

/// Port of `filterToOpenAIFormat` (`openai.js:58`).
///
/// Mutates `body` in place — `messages`, `tools` and `tool_choice`
/// exactly as the JS original (and its N-API adapter's copy-back)
/// do — and returns `Ok(())`. `opts` is `None` for the JS `undefined`
/// default (`{}`); pass `Some(&Value::Null)` to reproduce the JS
/// `null.preserveCacheControl` TypeError.
///
/// Errors are `String`s carrying the JS `"TypeError: …"` message, as
/// recorded by the corpus.
pub fn filter_to_open_ai_format(body: &mut Value, opts: Option<&Value>) -> Result<(), String> {
    // The port works on a clone and returns the full result object;
    // the JS adapter copies the three mutable keys back onto `body`.
    // Reproduce that exactly.
    let body_was_object = matches!(body, Value::Object(_));
    let body_had_messages_array = body.get("messages").is_some_and(Value::is_array);
    let opts_v = opts
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    let result = filter_to_open_ai_format_value(body.clone(), opts_v)?;

    // JS adapter copy-back guard: result is a non-array object, body is
    // a non-array object whose ORIGINAL messages was an array.
    if body_was_object
        && body_had_messages_array
        && matches!(&result, Value::Object(_))
        && let (Value::Object(bm), Value::Object(rm)) = (&mut *body, &result)
    {
        if let Some(m) = rm.get("messages") {
            bm.insert("messages".to_string(), m.clone());
        }
        match rm.get("tools") {
            Some(t) => {
                bm.insert("tools".to_string(), t.clone());
            }
            None => {
                bm.shift_remove("tools");
            }
        }
        match rm.get("tool_choice") {
            Some(t) => {
                bm.insert("tool_choice".to_string(), t.clone());
            }
            None => {
                bm.shift_remove("tool_choice");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod unknown_triage_tests {
    use super::*;

    #[test]
    fn date_to_string_year_and_weekday_edges() {
        // Probed against Node/V8 under TZ=UTC (offset-0 name exact).
        // Only exact when the host zone is UTC; on other hosts the wall
        // time shifts, so assert the shape + year rendering instead.
        let out = v8_date_to_string("1960-06-15T12:00:00.000Z");
        assert!(out.contains("1960"), "{out}");
        assert!(out.contains("GMT"), "{out}");
        let out = v8_date_to_string("0999-01-02T03:04:05.000Z");
        assert!(out.contains("0999") || out.contains("0998"), "{out}");
        // Beyond chrono's range the UTC fallback is exact everywhere.
        assert_eq!(
            v8_date_to_string("+275760-01-02T03:04:05.000Z"),
            "Wed Jan 02 275760 03:04:05 GMT+0000 (Coordinated Universal Time)"
        );
        assert_eq!(
            js_date_to_string(&serde_json::json!({"$date": "Invalid"})).unwrap(),
            u16s("Invalid Date")
        );
    }
}
