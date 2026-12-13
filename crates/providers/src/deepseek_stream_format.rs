#![forbid(unsafe_code)]

use js_values::js::{as_number, is_undefined, number_to_string};
use serde_json::Value;

/// `model.toLowerCase()` — JS `String.prototype.toLowerCase` (Unicode
/// default case mapping) then substring checks.
fn lowered(s: &str) -> String {
    s.to_lowercase()
}

/// `isThinkingModel(model)` — `m.includes("think" || "r1" || "reason")`.
pub fn is_thinking_model(model: &str) -> bool {
    let m = lowered(model);
    m.contains("think") || m.contains("r1") || m.contains("reason")
}

/// `isSearchModel(model)` — `m.includes("search" || "fold")`.
pub fn is_search_model(model: &str) -> bool {
    let m = lowered(model);
    m.contains("search") || m.contains("fold")
}

/// JS `\s` whitespace set (White_Space + FEFF minus NEL etc.).
fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `text.replace(/FINISHED/g, "")` — case-sensitive literal, all
/// occurrences. Byte scan is UTF-8 safe: `FINISHED` is pure ASCII and
/// cannot match inside a multi-byte sequence.
fn strip_finished(text: &str) -> String {
    const F: &[u8] = b"FINISHED";
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(F) {
            i += F.len();
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    // Removing ASCII-only bytes preserves UTF-8 validity.
    String::from_utf8(out).expect("ASCII-only removal preserves UTF-8")
}

/// `/^(SEARCH|WEB_SEARCH|SEARCHING)\s*/i` — ordered alternation, first
/// match wins (`SEARCH` before `WEB_SEARCH` before `SEARCHING`, so
/// `"searching x"` strips only `"search"` leaving `"ing x"`), then JS
/// `\s*`.
fn strip_prefix(text: &str) -> &str {
    const ALTS: [&str; 3] = ["search", "web_search", "searching"];
    let b = text.as_bytes();
    for alt in ALTS {
        let ab = alt.as_bytes();
        if b.len() >= ab.len() && b[..ab.len()].eq_ignore_ascii_case(ab) {
            // The matched prefix is pure ASCII → `alt.len()` is a char
            // boundary.
            return text[alt.len()..].trim_start_matches(is_js_ws);
        }
    }
    text
}

/// `cleanDeepSeekToken(text)`.
pub fn clean_deep_seek_token(text: &str) -> String {
    strip_prefix(&strip_finished(text)).to_string()
}

/// `/\[citation:(\d+)\]/g` — `silent` drops the whole match, else emits
/// `[digits]`. ASCII literals only; byte scan preserves UTF-8.
fn map_citations(text: &str, silent: bool) -> String {
    const PREFIX: &[u8] = b"[citation:";
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' && b[i..].starts_with(PREFIX) {
            let mut j = i + PREFIX.len();
            let d0 = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > d0 && j < b.len() && b[j] == b']' {
                if !silent {
                    out.push('[');
                    out.push_str(&text[d0..j]);
                    out.push(']');
                }
                i = j + 1;
                continue;
            }
        }
        // Copy one full UTF-8 char.
        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// `formatStreamContent(raw, model)` — clean first (its `replace`
/// errors precede any model access in JS), then citation remap when
/// the model is a search model; `search-silent` drops citations.
pub fn format_stream_content(raw: &str, model: &str) -> String {
    let text = clean_deep_seek_token(raw);
    let m = lowered(model);
    if !(m.contains("search") || m.contains("fold")) {
        return text;
    }
    map_citations(&text, m.contains("search-silent"))
}

/// Member lookup on a plain JSON object; anything else yields JS
/// `undefined` (`None`).
fn member<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.get(key)
}

/// JS truthiness for plain JSON + `$undefined`/`$num`/`$bigint`
/// markers. Arrays and non-null objects are always truthy.
fn js_truthy(v: &Value) -> bool {
    if is_undefined(v) {
        return false;
    }
    if let Some(n) = as_number(v) {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(b) = marker(v, "$bigint").and_then(Value::as_str) {
        return b != "0";
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// JS `Number(string)` on the trimmed string: `""`→0, `Infinity`
/// spellings, `0x`/`0o`/`0b` integer literals, else decimal parse.
fn js_str_to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_ws);
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    let (neg, body) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else {
        (false, t.strip_prefix('+').unwrap_or(t))
    };
    // A second sign is not part of a JS numeric literal.
    if body.starts_with(['+', '-']) {
        return f64::NAN;
    }
    let bb = body.as_bytes();
    let radix = if bb.len() > 2 && bb[..2].eq_ignore_ascii_case(b"0x") {
        Some(16)
    } else if bb.len() > 2 && bb[..2].eq_ignore_ascii_case(b"0o") {
        Some(8)
    } else if bb.len() > 2 && bb[..2].eq_ignore_ascii_case(b"0b") {
        Some(2)
    } else {
        None
    };
    if let Some(base) = radix {
        let digits = &body[2..];
        let valid = !digits.is_empty() && digits.chars().all(|c| c.is_digit(base));
        if !valid {
            return f64::NAN;
        }
        // Fold into f64 — matches JS's exact-then-round for huge literals.
        let mut acc = 0.0f64;
        for c in digits.chars() {
            acc = acc * base as f64 + c.to_digit(base).unwrap() as f64;
        }
        return if neg { -acc } else { acc };
    }
    // Decimal: restrict to JS numeric characters so Rust's `inf`/
    // `NaN` spellings cannot leak through.
    let ok = !body.is_empty()
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
        && body.chars().any(|c| c.is_ascii_digit());
    if !ok {
        return f64::NAN;
    }
    match body.parse::<f64>() {
        Ok(n) => {
            if neg {
                -n
            } else {
                n
            }
        }
        Err(_) => f64::NAN,
    }
}

/// JS `ToNumber` for plain JSON + markers. `$bigint` throws the same
/// TypeError V8 raises inside the sort comparator.
fn js_to_number(v: &Value) -> Result<f64, String> {
    if is_undefined(v) {
        return Ok(f64::NAN);
    }
    if let Some(n) = as_number(v) {
        return Ok(n);
    }
    if is_bigint_marker(v) {
        return Err("Cannot convert a BigInt value to a number".into());
    }
    match v {
        Value::Null => Ok(0.0),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => Ok(js_str_to_number(s)),
        Value::Array(items) => {
            // Number([...]) → ToPrimitive → join(',') → Number.
            let mut parts = Vec::with_capacity(items.len());
            for x in items {
                parts.push(if x.is_null() || is_undefined(x) {
                    String::new()
                } else {
                    template_string(x)?
                });
            }
            Ok(js_str_to_number(&parts.join(",")))
        }
        _ => Ok(f64::NAN),
    }
}

fn is_bigint_marker(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key("$bigint"))
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// Template-literal `${x}` ToString coercion (JS `` `${x}` ``), for
/// citation fields: strings verbatim, V8-exact number printing, bools,
/// `null`/`undefined`, array `join(",")` (nullish → `""`), plain objects
/// → `[object Object]`, `$buffer` → UTF-8 decode, `$bytes` → `","`-join
/// of coerced byte values.
fn template_string(v: &Value) -> Result<String, String> {
    if let Some(s) = v.as_str() {
        return Ok(s.to_string());
    }
    if let Some(n) = as_number(v) {
        return Ok(number_to_string(n));
    }
    if is_undefined(v) {
        return Ok("undefined".into());
    }
    if is_bigint_marker(v) {
        return Ok(marker(v, "$bigint")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string());
    }
    match v {
        Value::Null => Ok("null".into()),
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.into()),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for x in items {
                parts.push(if x.is_null() || is_undefined(x) {
                    String::new()
                } else {
                    template_string(x)?
                });
            }
            Ok(parts.join(","))
        }
        Value::Object(_) => {
            if let Some(buf) = marker(v, "$buffer").and_then(Value::as_array) {
                let data: Vec<u8> = buf
                    .iter()
                    .map(|x| {
                        let n = js_to_number(x).unwrap_or(f64::NAN);
                        if n.is_finite() {
                            n.trunc().rem_euclid(256.0) as u8
                        } else {
                            0
                        }
                    })
                    .collect();
                return Ok(String::from_utf8_lossy(&data).into_owned());
            }
            if let Some(bytes) = marker(v, "$bytes").and_then(Value::as_array) {
                let joined = bytes
                    .iter()
                    .map(|x| {
                        let n = js_to_number(x).unwrap_or(f64::NAN);
                        let b = if n.is_finite() {
                            n.trunc().rem_euclid(256.0) as u8
                        } else {
                            0
                        };
                        b.to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                return Ok(joined);
            }
            Ok("[object Object]".into())
        }
        _ => Ok(String::new()),
    }
}

/// Sort key `(r.cite_index || 0)` coerced via `Number()`; falsy → 0.
fn cite_index_num(r: &Value) -> Result<f64, String> {
    let ci = member(r, "cite_index");
    match ci {
        Some(c) if js_truthy(c) => js_to_number(c),
        _ => Ok(0.0),
    }
}

/// `appendSearchCitations(searchResults, model)` — `searchResults` is
/// the JS array (typed `&[Value]`); `length === 0` or a `search-silent`
/// model short-circuit to `""`. Errors are the JS `TypeError` messages
/// for nullish elements / non-coercible `cite_index`.
pub fn append_search_citations(search_results: &[Value], model: &str) -> Result<String, String> {
    if search_results.is_empty() {
        return Ok(String::new());
    }
    if lowered(model).contains("search-silent") {
        return Ok(String::new());
    }

    // `.filter(r => r.cite_index)` — member access throws on nullish r;
    // primitives yield undefined → falsy → dropped.
    let mut kept: Vec<&Value> = Vec::new();
    for r in search_results {
        if r.is_null() {
            return Err("Cannot read properties of null (reading 'cite_index')".into());
        }
        if is_undefined(r) {
            return Err("Cannot read properties of undefined (reading 'cite_index')".into());
        }
        // `r.cite_index` — primitives, $num/$bigint markers and arrays
        // all yield JS `undefined` here → falsy → dropped.
        let ci = member(r, "cite_index");
        if ci.is_some_and(js_truthy) {
            kept.push(r);
        }
    }

    // `.sort((a,b) => (a.cite_index||0) - (b.cite_index||0))` — V8
    // treats a NaN comparator result as Equal; Rust's stable sort then
    // preserves input order for NaN-keyed elements (verified against
    // the recorded corpus, which contains NaN `cite_index` cases).
    let mut keyed: Vec<(f64, &Value)> = Vec::with_capacity(kept.len());
    for r in kept {
        keyed.push((cite_index_num(r)?, r));
    }
    keyed.sort_by(|a, b| {
        let d = a.0 - b.0;
        if d.is_nan() {
            std::cmp::Ordering::Equal
        } else {
            d.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
        }
    });

    // `.map(r => `[${r.cite_index}]: [${r.title}](${r.url})`)` —
    // missing members are JS `undefined` → literal "undefined".
    let mut lines = Vec::with_capacity(keyed.len());
    for (_, r) in keyed {
        let field = |key: &str| -> Value {
            member(r, key)
                .cloned()
                .unwrap_or_else(|| serde_json::json!({ "$undefined": true }))
        };
        lines.push(format!(
            "[{}]: [{}]({})",
            template_string(&field("cite_index"))?,
            template_string(&field("title"))?,
            template_string(&field("url"))?,
        ));
    }
    Ok(lines.join("\n"))
}

// ---- ported engine section ----

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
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
            } else if marker_value(v, "$bigint").is_some() {
                "bigint"
            } else if marker_value(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn js_truthy_value(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v)
            .map(|n| n != 0.0 && !n.is_nan())
            .unwrap_or(false),
        "bigint" => marker_value(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s != "0")
            .unwrap_or(false),
        "string" => !js_values::js::string_units(v)
            .unwrap_or_default()
            .is_empty(),
        "object" => !v.is_null(),
        _ => true,
    }
}

fn member_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(entries) = marker_value(v, "$utf16obj").and_then(|e| e.as_array()) {
        let ku: Vec<u16> = key.encode_utf16().collect();
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = js_values::js::string_units(&arr[0])
                && u == ku
            {
                return Some(&arr[1]);
            }
        }
        return None;
    }
    v.as_object()?.get(key)
}

fn js_to_number_value(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "number" => Ok(js_values::js::as_number(v).unwrap_or(f64::NAN)),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "string" => Ok(js_str_to_number_value(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "undefined" => Ok(f64::NAN),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "object" => {
            if v.is_null() {
                Ok(0.0)
            } else if let Some(u) = js_values::js::string_units(v) {
                Ok(js_str_to_number_value(&u))
            } else if marker_value(v, "$bigint").is_some() {
                Err("TypeError: Cannot convert a BigInt value to a number".into())
            } else {
                Ok(f64::NAN)
            }
        }
        _ => Ok(f64::NAN),
    }
}

fn js_str_to_number_value(units: &[u16]) -> f64 {
    let t: Vec<u16> = {
        let mut a = 0;
        let mut b = units.len();
        while a < b && is_js_ws_value(units[a]) {
            a += 1;
        }
        while b > a && is_js_ws_value(units[b - 1]) {
            b -= 1;
        }
        units[a..b].to_vec()
    };
    if t.is_empty() {
        return 0.0;
    }
    let s = String::from_utf16_lossy(&t);
    if s == "Infinity" || s == "+Infinity" {
        return f64::INFINITY;
    }
    if s == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

fn is_js_ws_value(u: u16) -> bool {
    matches!(u,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A
        | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF)
}

/// JS `String.prototype.toLowerCase` on a string-typed value; errors mirror
/// `recv.toLowerCase()` call semantics (`model` is the source-level receiver).
fn to_lower_units(v: &Value, recv: &str) -> Result<Vec<u16>, String> {
    match js_typeof(v) {
        "string" => {
            let s = String::from_utf16_lossy(&js_values::js::string_units(v).unwrap_or_default());
            Ok(s.to_lowercase().encode_utf16().collect())
        }
        "object" if v.is_null() => {
            Err("TypeError: Cannot read properties of null (reading 'toLowerCase')".to_string())
        }
        "undefined" => Err(
            "TypeError: Cannot read properties of undefined (reading 'toLowerCase')".to_string(),
        ),
        _ => Err(format!("TypeError: {}.toLowerCase is not a function", recv)),
    }
}

fn units_contains(units: &[u16], needle: &str) -> bool {
    let n: Vec<u16> = needle.encode_utf16().collect();
    if n.is_empty() || units.len() < n.len() {
        return n.is_empty();
    }
    units.windows(n.len()).any(|w| w == n.as_slice())
}

fn out_string(units: Vec<u16>) -> Value {
    js_values::js::utf16_string(&units)
}

/// `isThinkingModel(model)`.
pub fn is_thinking_model_value(model: &Value) -> Result<Value, String> {
    let m = to_lower_units(model, "model")?;
    Ok(Value::Bool(
        units_contains(&m, "think") || units_contains(&m, "r1") || units_contains(&m, "reason"),
    ))
}

/// `isSearchModel(model)`.
pub fn is_search_model_value(model: &Value) -> Result<Value, String> {
    let m = to_lower_units(model, "model")?;
    Ok(Value::Bool(
        units_contains(&m, "search") || units_contains(&m, "fold"),
    ))
}

/// Remove all literal `FINISHED` occurrences (case-sensitive).
fn strip_finished_value(units: &[u16]) -> Vec<u16> {
    let needle: Vec<u16> = "FINISHED".encode_utf16().collect();
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        if i + needle.len() <= units.len() && &units[i..i + needle.len()] == needle.as_slice() {
            i += needle.len();
        } else {
            out.push(units[i]);
            i += 1;
        }
    }
    out
}

fn ascii_lower(u: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&u) {
        u + 32
    } else {
        u
    }
}

/// `/^(SEARCH|WEB_SEARCH|SEARCHING)\s*/i` — ordered alternation, first match
/// wins (SEARCH before WEB_SEARCH before SEARCHING), then `\s*`.
fn strip_prefix_value(units: &[u16]) -> Vec<u16> {
    // Lowercase alternates; input units are folded via ascii_lower.
    const ALTS_ENGINE: [&[u16]; 3] = [
        &[115, 101, 97, 114, 99, 104],                   // search
        &[119, 101, 98, 95, 115, 101, 97, 114, 99, 104], // web_search
        &[115, 101, 97, 114, 99, 104, 105, 110, 103],    // searching
    ];
    for alt in ALTS_ENGINE {
        if units.len() >= alt.len()
            && units[..alt.len()]
                .iter()
                .zip(alt.iter())
                .all(|(&a, &b)| ascii_lower(a) == b)
        {
            let mut i = alt.len();
            while i < units.len() && is_js_ws_value(units[i]) {
                i += 1;
            }
            return units[i..].to_vec();
        }
    }
    units.to_vec()
}

/// `cleanDeepSeekToken(text)`.
pub fn clean_deep_seek_token_value(text: &Value) -> Result<Value, String> {
    let units = js_values::js::string_units(text).ok_or_else(|| {
        if text.is_null() {
            "TypeError: Cannot read properties of null (reading 'replace')".to_string()
        } else if is_undef(text) {
            "TypeError: Cannot read properties of undefined (reading 'replace')".to_string()
        } else {
            "TypeError: text.replace is not a function".to_string()
        }
    })?;
    let units = strip_prefix_value(&strip_finished_value(&units));
    Ok(out_string(units))
}

/// `/\[citation:(\d+)\]/g` — ASCII digits only, case-sensitive literal.
fn map_citations_value(units: &[u16], silent: bool) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        // try match "[citation:"
        const PREFIX_ENGINE: &[u16] = &[
            91, 99, 105, 116, 97, 116, 105, 111, 110, 58, // [citation:
        ];
        if i + PREFIX_ENGINE.len() < units.len()
            && &units[i..i + PREFIX_ENGINE.len()] == PREFIX_ENGINE
        {
            let mut j = i + PREFIX_ENGINE.len();
            let d0 = j;
            while j < units.len() && (b'0' as u16..=b'9' as u16).contains(&units[j]) {
                j += 1;
            }
            if j > d0 && j < units.len() && units[j] == 93 {
                // `]` — match. silent → drop; else emit `[digits]`.
                if !silent {
                    out.push(91);
                    out.extend_from_slice(&units[d0..j]);
                    out.push(93);
                }
                i = j + 1;
                continue;
            }
        }
        out.push(units[i]);
        i += 1;
    }
    out
}

/// `formatStreamContent(raw, model)`.
pub fn format_stream_content_value(raw: &Value, model: &Value) -> Result<Value, String> {
    // cleanDeepSeekToken(raw) runs first — its TypeError precedes model's.
    let raw_units = js_values::js::string_units(raw).ok_or_else(|| {
        if raw.is_null() {
            "TypeError: Cannot read properties of null (reading 'replace')".to_string()
        } else if is_undef(raw) {
            "TypeError: Cannot read properties of undefined (reading 'replace')".to_string()
        } else {
            "TypeError: text.replace is not a function".to_string()
        }
    })?;
    let cleaned = strip_prefix_value(&strip_finished_value(&raw_units));

    // isSearchModel(model) — toLowerCase + includes.
    let lowered = to_lower_units(model, "model")?;
    let is_search = units_contains(&lowered, "search") || units_contains(&lowered, "fold");
    if !is_search {
        return Ok(out_string(cleaned));
    }
    let silent = units_contains(&lowered, "search-silent");
    Ok(out_string(map_citations_value(&cleaned, silent)))
}

/// JS template-literal ToString for `[${a}]: [${b}](${c})` parts.
fn template_string_value(v: &Value) -> Result<String, String> {
    match js_typeof(v) {
        "string" => Ok(String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "number" => Ok(js_values::js::as_number(v)
            .map(js_values::js::number_to_string)
            .unwrap_or_default()),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            "true".into()
        } else {
            "false".into()
        }),
        "undefined" => Ok("undefined".into()),
        "bigint" => Ok(marker_value(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string()),
        "object" => {
            if v.is_null() {
                Ok("null".into())
            } else if marker_value(v, "$buffer").is_some() {
                // Buffer.prototype.toString() → UTF-8 decode.
                let data = marker_value(v, "$buffer")
                    .and_then(|m| m.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number_value(x).unwrap_or(f64::NAN);
                                if n.is_finite() {
                                    n.trunc().rem_euclid(256.0) as u8
                                } else {
                                    0
                                }
                            })
                            .collect::<Vec<u8>>()
                    })
                    .unwrap_or_default();
                Ok(String::from_utf8_lossy(&data).into_owned())
            } else if marker_value(v, "$bytes").is_some() {
                // Uint8Array.prototype.toString → join(",") of coerced bytes.
                let data = marker_value(v, "$bytes")
                    .and_then(|m| m.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number_value(x).unwrap_or(f64::NAN);
                                if n.is_finite() {
                                    (n.trunc().rem_euclid(256.0)) as u8
                                } else {
                                    0
                                }
                            })
                            .map(|b| b.to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                Ok(data)
            } else if let Value::Array(items) = v {
                let mut parts = Vec::new();
                for x in items {
                    parts.push(if x.is_null() || is_undef(x) {
                        String::new()
                    } else {
                        template_string_value(x)?
                    });
                }
                Ok(parts.join(","))
            } else {
                Ok("[object Object]".into())
            }
        }
        _ => Ok(String::new()),
    }
}

/// `searchResults.length` — generic JS length.
fn coll_len(v: &Value) -> Result<f64, String> {
    if v.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".into());
    }
    if is_undef(v) {
        return Err("TypeError: Cannot read properties of undefined (reading 'length')".into());
    }
    match js_typeof(v) {
        "string" => Ok(js_values::js::string_units(v).unwrap_or_default().len() as f64),
        "object" => {
            if let Value::Array(a) = v {
                return Ok(a.len() as f64);
            }
            if marker_value(v, "$bytes").is_some() || marker_value(v, "$buffer").is_some() {
                return Ok(marker_value(v, "$bytes")
                    .or_else(|| marker_value(v, "$buffer"))
                    .and_then(|m| m.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0) as f64);
            }
            Ok(member_get(v, "length")
                .map(|x| js_to_number_value(x).unwrap_or(f64::NAN))
                .unwrap_or(f64::NAN))
        }
        _ => Ok(f64::NAN),
    }
}

/// `appendSearchCitations(searchResults, model)`.
pub fn append_search_citations_value(
    search_results: &Value,
    model: &Value,
) -> Result<Value, String> {
    if coll_len(search_results)? == 0.0 {
        return Ok(out_string(Vec::new()));
    }
    // `|| model.toLowerCase().includes("search-silent")`
    let lowered = to_lower_units(model, "model")?;
    if units_contains(&lowered, "search-silent") {
        return Ok(out_string(Vec::new()));
    }
    // `searchResults.filter(...)` — only arrays (+ typed markers → all drop).
    let items: &[Value] = match js_typeof(search_results) {
        "object" => {
            if let Value::Array(a) = search_results {
                a
            } else if marker_value(search_results, "$bytes").is_some()
                || marker_value(search_results, "$buffer").is_some()
            {
                // TypedArray/Buffer.filter exists; numeric elements have no
                // cite_index → everything is filtered out → join → "".
                return Ok(out_string(Vec::new()));
            } else {
                return Err("TypeError: searchResults.filter is not a function".into());
            }
        }
        "string" => {
            return Err("TypeError: searchResults.filter is not a function".into());
        }
        _ => {
            // number/bool/undefined/null already threw or are non-callable.
            return Err("TypeError: searchResults.filter is not a function".into());
        }
    };

    // .filter(r => r.cite_index) — member access throws on null/undefined r.
    let mut kept: Vec<&Value> = Vec::new();
    for r in items {
        let ci = match js_typeof(r) {
            "object" if r.is_null() => {
                return Err(
                    "TypeError: Cannot read properties of null (reading 'cite_index')".into(),
                );
            }
            "undefined" => {
                return Err(
                    "TypeError: Cannot read properties of undefined (reading 'cite_index')".into(),
                );
            }
            "object" => member_get(r, "cite_index").cloned(),
            _ => None, // primitives: member access yields undefined
        };
        if ci.as_ref().map(js_truthy).unwrap_or(false) {
            kept.push(r);
        }
    }

    // .sort((a,b) => (a.cite_index||0) - (b.cite_index||0)) — stable; NaN → +0.
    let ci_num = |r: &Value| -> Result<f64, String> {
        let ci = match js_typeof(r) {
            "object" if !r.is_null() => member_get(r, "cite_index").cloned(),
            _ => None,
        };
        let v = match ci {
            Some(c) if js_truthy_value(&c) => c,
            _ => Value::from(0),
        };
        js_to_number_value(&v)
    };
    let mut keyed: Vec<(f64, &Value)> = Vec::with_capacity(kept.len());
    for r in kept {
        keyed.push((ci_num(r)?, r));
    }
    keyed.sort_by(|a, b| {
        let d = a.0 - b.0;
        if d.is_nan() {
            std::cmp::Ordering::Equal
        } else if d < 0.0 {
            std::cmp::Ordering::Less
        } else if d > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });

    // .map(r => `[${r.cite_index}]: [${r.title}](${r.url})`).join("\n")
    let mut lines: Vec<String> = Vec::with_capacity(keyed.len());
    for (_, r) in keyed {
        // member missing → undefined → "undefined" in template
        let ci_v = match js_typeof(r) {
            "object" if !r.is_null() => member_get(r, "cite_index")
                .cloned()
                .unwrap_or_else(is_undef_value),
            _ => is_undef_value(),
        };
        let title_v = match js_typeof(r) {
            "object" if !r.is_null() => member_get(r, "title")
                .cloned()
                .unwrap_or_else(is_undef_value),
            _ => is_undef_value(),
        };
        let url_v = match js_typeof(r) {
            "object" if !r.is_null() => {
                member_get(r, "url").cloned().unwrap_or_else(is_undef_value)
            }
            _ => is_undef_value(),
        };
        lines.push(format!(
            "[{}]: [{}]({})",
            template_string_value(&ci_v)?,
            template_string_value(&title_v)?,
            template_string_value(&url_v)?
        ));
    }
    Ok(out_string(lines.join("\n").encode_utf16().collect()))
}

fn is_undef_value() -> Value {
    js_values::js::undefined()
}
