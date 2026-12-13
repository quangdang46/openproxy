#![forbid(unsafe_code)]

//! Claude request-format helpers (cache anchoring, tool-use ordering, passthrough normalization, trailing user turn, tool-result image hoisting). `prepareClaudeRequest` orchestrates quirks/capabilities/cloaking/session over the helpers. No typed lib wrapper existed (former lib was the N-API scaffold), so the engine signatures are the API.

use serde_json::{Map, Value, json};

// ── JS value helpers ─────────────────────────────────────────────────────────

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker(v: &Value) -> Option<(&str, &Value)> {
    if let Value::Object(m) = v
        && m.len() == 1
    {
        let (k, val) = m.iter().next()?;
        return Some((k.as_str(), val));
    }
    None
}

/// `typeof v` over the wire domain (marker objects stand in for the JS types
/// JSON cannot carry).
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
        "number" => js_values::js::as_number(v)
            .map(|f| f != 0.0 && !f.is_nan())
            .unwrap_or(false),
        "string" => js_values::js::string_units(v)
            .map(|u| !u.is_empty())
            .unwrap_or(false),
        "bigint" => match marker(v) {
            Some(("$bigint", n)) => n.as_str().map(|s| s != "0").unwrap_or(true),
            _ => true,
        },
        _ => true,
    }
}

/// `===` strict equality over the wire domain. Strings compare by value
/// (plain or `$utf16`); objects/arrays are reference types in JS and can
/// never be `===` across the wire boundary (shared references cannot be
/// represented), so distinct objects are unequal; primitives compare by
/// value with NaN !== NaN.
fn js_strict_eq(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (js_str(a), js_str(b)) {
        return x == y;
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            match (x.as_f64(), y.as_f64()) {
                (Some(fx), Some(fy)) => fx == fy, // NaN != NaN in JS
                _ => x == y,
            }
        }
        _ => {
            if is_undef(a) && is_undef(b) {
                return true;
            }
            // $num markers: numeric compare
            if let (Some(fx), Some(fy)) = (js_values::js::as_number(a), js_values::js::as_number(b))
            {
                return fx == fy;
            }
            // $bigint markers compare by digits
            if let (Some(("$bigint", x)), Some(("$bigint", y))) = (marker(a), marker(b)) {
                return x == y;
            }
            false
        }
    }
}

/// Optional-chaining member read `v?.key`: nullish base → absent; primitives
/// box (named props absent over the wire); `$undefined` values read as absent.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// `v.key ?? …` member read: null AND undefined values are absent.
fn prop_nn<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !x.is_null() && !is_undef(x)),
        _ => None,
    }
}

/// Plain `v.key` member read: throws the V8 TypeError on null/undefined.
fn req_prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if v.is_null() {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        ));
    }
    if is_undef(v) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        ));
    }
    Ok(prop(v, key))
}

/// Plain `v.key` read used in loops over content blocks (`block.type`,
/// `tool.cache_control`): null/undefined bases throw like the JS original.
fn req_block_prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    req_prop(v, key)
}

/// The JS string a value carries (`typeof v === "string"`), plain or `$utf16`.
fn js_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
    }
}

/// `block.type === "…"` / ROLE comparisons: strict string equality.
fn type_is(v: &Value, s: &str) -> bool {
    prop(v, "type").and_then(js_str).is_some_and(|t| t == s)
}

fn role_is(v: &Value, role: &str) -> bool {
    prop(v, "role").and_then(js_str).is_some_and(|r| r == role)
}

/// JS `String(v)` / template-literal coercion (subset needed here).
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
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
                if let Some(("$bigint", n)) = marker(v) {
                    return n.as_str().unwrap_or_default().to_string();
                }
                if let Some(x) = js_values::js::as_number(v) {
                    return js_values::js::number_to_string(x);
                }
                if let Some(u) = js_values::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
                match o.keys().next().map(String::as_str) {
                    Some("$map") => return "[object Map]".to_string(),
                    Some("$set") => return "[object Set]".to_string(),
                    Some("$date") => {
                        // Date.toString is host-TZ dependent; recorded inputs do
                        // not exercise it (same caveat as other ports).
                        return "[object Date]".to_string();
                    }
                    _ => {}
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `String(v ?? "")` — nullish coalesces to "" before coercion.
fn js_to_string_nn_empty(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(x) if x.is_null() || is_undef(x) => String::new(),
        Some(x) => js_to_string(x),
    }
}

/// ECMAScript `String.prototype.trim` whitespace set (includes U+FEFF,
/// which Rust's `char::is_whitespace` does not).
fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(s: &str) -> String {
    s.trim_matches(is_js_ws).to_string()
}

/// `v.trim()` where v is a JS string value → trimmed string.
fn js_str_trim(v: &Value) -> String {
    js_trim(&js_str(v).unwrap_or_default())
}

/// `String(v ?? "").trim()` for content-block text/thinking fields.
fn block_text_trimmed(v: Option<&Value>) -> String {
    js_trim(&js_to_string_nn_empty(v))
}

/// Clone `obj` and set `key` — `{...obj, key: val}` spread semantics:
/// an existing key keeps its position, a new key appends.
fn spread_set(obj: &Value, key: &str, val: Value) -> Value {
    let mut m = match obj {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    m.insert(key.to_string(), val);
    Value::Object(m)
}

fn obj_get_mut<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match v {
        Value::Object(m) => m.get_mut(key),
        _ => None,
    }
}

fn obj_remove(v: &mut Value, key: &str) {
    if let Value::Object(m) = v {
        m.shift_remove(key);
    }
}

/// `delete v.key` — throws on null/undefined like the JS original; a no-op
/// on primitives and arrays (expando deletes are invisible either way).
fn js_delete_prop(v: &mut Value, key: &str) -> Result<(), String> {
    if v.is_null() {
        return Err("TypeError: Cannot convert undefined or null to object".to_string());
    }
    if is_undef(v) {
        return Err("TypeError: Cannot convert undefined or null to object".to_string());
    }
    obj_remove(v, key);
    Ok(())
}

/// `v.key = val` — throws on null/undefined; arrays/primitives silently
/// accept the write in sloppy contexts but this module is strict-mode ESM:
/// assigning a property on a primitive throws `TypeError: Cannot create
/// property …`. Array expandos succeed invisibly (see module doc).
fn js_set_prop(v: &mut Value, key: &str, val: Value) -> Result<(), String> {
    match v {
        Value::Null => Err(format!(
            "TypeError: Cannot set properties of null (setting '{key}')"
        )),
        _ if is_undef(v) => Err(format!(
            "TypeError: Cannot set properties of undefined (setting '{key}')"
        )),
        Value::Object(m) => {
            m.insert(key.to_string(), val);
            Ok(())
        }
        Value::Array(_) => Ok(()), // expando — invisible over the wire
        _ => Err(format!(
            "TypeError: Cannot create property '{key}' on {}",
            js_to_string(v)
        )),
    }
}

// ── schema constants (open-sse/translator/schema/*) ──────────────────────────

const ROLE_USER: &str = "user";
const ROLE_ASSISTANT: &str = "assistant";
const ROLE_SYSTEM: &str = "system";

const BLOCK_TEXT: &str = "text";
const BLOCK_IMAGE: &str = "image";
const BLOCK_DOCUMENT: &str = "document";
const BLOCK_TOOL_USE: &str = "tool_use";
const BLOCK_TOOL_RESULT: &str = "tool_result";
const BLOCK_CONTAINER_UPLOAD: &str = "container_upload";
const BLOCK_THINKING: &str = "thinking";
const BLOCK_REDACTED_THINKING: &str = "redacted_thinking";
const BLOCK_SERVER_TOOL_USE: &str = "server_tool_use";
const BLOCK_WEB_SEARCH_TOOL_RESULT: &str = "web_search_tool_result";

/// `open-sse/config/defaultThinkingSignature.js` — the fallback thinking
/// signature (E-form base64; byte-identical to the JS constant).
const DEFAULT_THINKING_CLAUDE_SIGNATURE: &str = "EpwGCkYIChgCKkCzVUuRrg7CcglSUWEef4rH6o35g9UYS8ZPe0/VomQTBsFx6sttYNj5l8GqgW6ejuHyYqpFToxIbZl0bw17l5dJEgzCnqDO0Z8fRlMrNgsaDLS1cnCjC53KBqE0CCIwAADQdo1eO+7qPAmo8J4WR3JPmr92S97kmvr5K1iPMiOpkZNj8mEXW8uzBoOJs/9ZKoMFiqHJ3UObwaJDqFOW70E9oCwDoc6jesaWVAEdN5vWfKMpIkjFJjECdjIdkxyJNJ8Ib8yXVal3qwE7uThoPRqSZDdHB5mmwPEjWE/90cSYCbtX2YsJki1265CabBb8/QEkODXg4kgRrL+c8e8rRXz/dr1RswvaPuzEdGKHRNi9UooNUeOK4/ebx1KkP9YZttyohN9GWqlts36kOoW0Cfie/ABDgF9g534BPth/sstxDM6d79QlRmh6NxizyTF74DXJI34u0M4tTRchqE5pAq85SgdJaa+dix1yJPMji8m6nZkwJbscJb9rdc2MKyKWjz8QL2+rTSSuZ2F1k1qSsW0xNcI7qLcI12Vncfn/VqY6YOIZy/saZBR0ezXvN6g+UYbuIdyVg7AyIFZt3nbrO7/kmOEb2VKzygwklHGEIJHfFgMpH3JSrAzbZIowVHOF7VaJ+KXRFDCFin7hHTOiOsdg+1ij1mML9Z/x/9CP4b7OUcaQm1llDZPSHc6rZMNL3DdB+fW5YfmNgKU35S+7AMtA10nVILzDAk1UV4T2K9Do09JlI6rjOs9UuULlIN2Z0eE8YTlANR6uQcw7lMcdfqYE8tke4rDKc2dDiaS5vVe45VewICNpdXGN11yw8QqH7p27CR1HtN30e0tHXOR3bIwWk/Yb6O5fTaKG6Ri8e5ZCPvdD9HqepVi188nM0iTjJqL58F3ni04ECIhcbyaQWnuTes1Kw4CMwiZDLQkk8Hgz7HkUOf1btQTF/0nhD7ry0n0hAEg2PaDM3V6TjOjf4hEldRmeqERcQF1PfgKb6ZM12rlIIfUqKACczWJSzTV158+47HX36o0cgux6nFlv/DE+sEiRVxgB";

const TRAILING_USER_PLACEHOLDER: &str = "Continue.";

// ── shared helpers (module-private in the JS) ────────────────────────────────

/// `isContentfulBlock` — the CONTENTFUL_BLOCKS set (claude.js:34-46).
fn is_contentful_block(block: &Value) -> Result<bool, String> {
    if !js_truthy(block) {
        return Ok(false);
    }
    if type_is(block, BLOCK_TEXT) {
        // `!!block.text?.trim()` — `?.` guards nullish only; a non-string
        // `text` reaches `.trim()` and throws.
        return match prop(block, "text") {
            None => Ok(false),
            Some(t) if t.is_null() || is_undef(t) => Ok(false),
            Some(t) => match js_str(t) {
                Some(s) => Ok(!js_trim(&s).is_empty()),
                None => Err("TypeError: block.text?.trim is not a function".to_string()),
            },
        };
    }
    const CONTENTFUL: [&str; 5] = [
        BLOCK_TOOL_USE,
        BLOCK_TOOL_RESULT,
        BLOCK_IMAGE,
        BLOCK_DOCUMENT,
        BLOCK_CONTAINER_UPLOAD,
    ];
    Ok(prop(block, "type")
        .and_then(js_str)
        .is_some_and(|t| CONTENTFUL.contains(&t.as_str())))
}

/// `normalizeMessageContent` (claude.js:62-69) — wraps a bare content-block
/// object into a one-element array and strips its `cache_control`.
fn normalize_message_content(msg: &mut Value) {
    let is_bare = match prop(msg, "content") {
        Some(c) => js_typeof(c) == "object" && !matches!(c, Value::Array(_)),
        None => false,
    };
    if is_bare && let Some(c) = obj_get_mut(msg, "content") {
        obj_remove(c, "cache_control");
        let inner = c.clone();
        *c = Value::Array(vec![inner]);
    }
}

/// `countCacheControlBlocks` (claude.js:73-85).
fn count_cache_control_blocks(body: &Value) -> usize {
    let mut n = 0usize;
    if let Some(sys) = prop(body, "system").and_then(|v| v.as_array()) {
        for b in sys {
            if prop(b, "cache_control").is_some_and(js_truthy) {
                n += 1;
            }
        }
    }
    if let Some(tools) = prop(body, "tools").and_then(|v| v.as_array()) {
        for t in tools {
            if prop(t, "cache_control").is_some_and(js_truthy) {
                n += 1;
            }
        }
    }
    if let Some(msgs) = prop(body, "messages").and_then(|v| v.as_array()) {
        for m in msgs {
            match prop(m, "content") {
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        if prop(b, "cache_control").is_some_and(js_truthy) {
                            n += 1;
                        }
                    }
                }
                Some(c)
                    if js_typeof(c) == "object"
                        && prop(c, "cache_control").is_some_and(js_truthy) =>
                {
                    n += 1;
                }
                _ => {}
            }
        }
    }
    n
}

/// `markLastCacheableBlock` (claude.js:363-373) — 5m breakpoint on the last
/// non-thinking block; returns whether a block was marked.
fn mark_last_cacheable_block(msg: &mut Value) -> Result<bool, String> {
    let Some(blocks) = obj_get_mut(msg, "content").and_then(|c| c.as_array_mut()) else {
        return Ok(false);
    };
    for block in blocks.iter_mut().rev() {
        // `typeof block !== "object" || block === null` → skip
        if js_typeof(block) != "object" || block.is_null() {
            continue;
        }
        if type_is(block, BLOCK_THINKING) || type_is(block, BLOCK_REDACTED_THINKING) {
            continue;
        }
        js_set_prop(block, "cache_control", json!({ "type": "ephemeral" }))?;
        return Ok(true);
    }
    Ok(false)
}

/// `markFinalToolResults` (claude.js:380-388).
fn mark_final_tool_results(body: &mut Value) -> Result<bool, String> {
    // Read-only phase: role/content guards on the last message.
    let proceed = {
        let Some(msgs) = prop(body, "messages").and_then(|m| m.as_array()) else {
            return Ok(false);
        };
        let Some(last) = msgs.last() else {
            return Ok(false);
        };
        // `last?.role !== ROLE.USER` — optional chaining, nullish-safe
        if !role_is(last, ROLE_USER) {
            return Ok(false);
        }
        // `!Array.isArray(last.content)` — plain read (last is non-null here
        // only if role matched; a null last fails role_is first)
        let Some(blocks) = prop(last, "content").and_then(|c| c.as_array()) else {
            return Ok(false);
        };
        if !blocks.iter().any(|b| type_is(b, BLOCK_TOOL_RESULT)) {
            return Ok(false);
        }
        if blocks
            .iter()
            .any(|b| prop(b, "cache_control").is_some_and(js_truthy))
        {
            return Ok(false);
        }
        true
    };
    if !proceed || count_cache_control_blocks(body) >= 4 {
        return Ok(false);
    }
    // Write phase: re-borrow and mark the last cacheable block.
    let Some(last) = obj_get_mut(body, "messages")
        .and_then(|m| m.as_array_mut())
        .and_then(|a| a.last_mut())
    else {
        return Ok(false); // INFALLIBLE in practice: proceed implies it exists
    };
    mark_last_cacheable_block(last)
}

/// `isAdaptiveThinkingUnsupported` (claude.js:175-179).
///
/// `/haiku/i.test(model)` then
/// `model.match(/haiku[-._]?(\d+)|(?<![\d.])(\d+)(?:[-._]\d+)?[-._]?haiku/i)`.
/// The lookbehind is emulated by a dedicated backtracking matcher over
/// UTF-16 code units (JS regex semantics).
fn is_adaptive_thinking_unsupported(model: &str) -> bool {
    let units: Vec<u16> = model.encode_utf16().collect();
    if !contains_ci(&units, "haiku") {
        return false;
    }
    match haiku_version_match(&units) {
        Some(n) => n < 5.0,
        None => true,
    }
}

fn ascii_lower_u16(u: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&u) {
        u + 32
    } else {
        u
    }
}

fn contains_ci(units: &[u16], needle: &str) -> bool {
    let n: Vec<u16> = needle.encode_utf16().map(ascii_lower_u16).collect();
    if n.is_empty() || units.len() < n.len() {
        return false;
    }
    'outer: for i in 0..=units.len() - n.len() {
        for (j, &c) in n.iter().enumerate() {
            if ascii_lower_u16(units[i + j]) != c {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

fn u16_is_digit(u: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&u)
}

fn u16_eq_ci(units: &[u16], pos: usize, s: &str) -> bool {
    let n: Vec<u16> = s.encode_utf16().collect();
    if pos + n.len() > units.len() {
        return false;
    }
    for (j, &c) in n.iter().enumerate() {
        if ascii_lower_u16(units[pos + j]) != ascii_lower_u16(c) {
            return false;
        }
    }
    true
}

fn u16_is_sep(u: u16) -> bool {
    u == b'-' as u16 || u == b'_' as u16 || u == b'.' as u16
}

/// Leftmost-first match of
/// `haiku[-._]?(\d+)` | `(?<![\d.])(\d+)(?:[-._]\d+)?[-._]?haiku` (case-insensitive).
/// Returns the captured version number, or None. Emulates JS backtracking:
/// positions scanned left→right, alternative A before B at each position,
/// quantifiers greedy.
fn haiku_version_match(units: &[u16]) -> Option<f64> {
    for start in 0..units.len() {
        // Alternative A: literal "haiku", optional [-._], then \d+
        if u16_eq_ci(units, start, "haiku") {
            let mut p = start + 5;
            let mut d0 = p;
            if p < units.len() && u16_is_sep(units[p]) {
                p += 1;
                d0 = p;
            }
            // \d+ must match at least one digit — with or without the sep.
            // Try sep-consumed first (greedy), then without.
            for q in [d0, start + 5] {
                let mut e = q;
                while e < units.len() && u16_is_digit(units[e]) {
                    e += 1;
                }
                if e > q {
                    return Some(digits_to_f64(&units[q..e]));
                }
            }
            continue;
        }
        // Alternative B: starts on an ASCII digit not preceded by [\d.]
        if !u16_is_digit(units[start]) {
            continue;
        }
        if start > 0 && (u16_is_digit(units[start - 1]) || units[start - 1] == b'.' as u16) {
            continue;
        }
        if let Some(g) = match_alt_b(units, start) {
            return Some(g);
        }
    }
    None
}

/// `\d+ (?:[-._]\d+)? [-._]? haiku` starting at `start` (a digit; the
/// lookbehind was already checked). Greedy backtracking over \d+ length,
/// the optional version group, and the optional separator.
fn match_alt_b(units: &[u16], start: usize) -> Option<f64> {
    let mut d_end = start;
    while d_end < units.len() && u16_is_digit(units[d_end]) {
        d_end += 1;
    }
    for e in (start + 1..=d_end).rev() {
        let group = digits_to_f64(&units[start..e]);
        let p = e;
        // (?:[-._]\d+)? — try present first (greedy), then absent
        if p < units.len() && u16_is_sep(units[p]) {
            let mut q = p + 1;
            let ds = q;
            while q < units.len() && u16_is_digit(units[q]) {
                q += 1;
            }
            if q > ds {
                for qe in (ds + 1..=q).rev() {
                    if alt_b_tail(units, qe).is_some() {
                        return Some(group);
                    }
                }
            }
        }
        // optional group absent
        if alt_b_tail(units, p).is_some() {
            return Some(group);
        }
    }
    None
}

/// After `\d+(?:[-._]\d+)?`: try `[-._]?` (present then absent) + "haiku".
fn alt_b_tail(units: &[u16], pos: usize) -> Option<()> {
    // sep present first
    if pos < units.len() && u16_is_sep(units[pos]) && u16_eq_ci(units, pos + 1, "haiku") {
        return Some(());
    }
    // sep absent
    if u16_eq_ci(units, pos, "haiku") {
        return Some(());
    }
    None
}

fn digits_to_f64(units: &[u16]) -> f64 {
    let mut s = String::with_capacity(units.len());
    for &u in units {
        s.push(char::from_u32(u as u32).unwrap_or('\u{fffd}'));
    }
    s.parse::<f64>().unwrap_or(f64::INFINITY)
}

/// `^srvtoolu_[a-zA-Z0-9_]+$` test on `String(block.id ?? "")`.
fn is_foreign_server_tool_use_id(block: &Value) -> bool {
    if !type_is(block, BLOCK_SERVER_TOOL_USE) {
        return false;
    }
    let id = js_to_string_nn_empty(prop_nn(block, "id"));
    let Some(rest) = id.strip_prefix("srvtoolu_") else {
        return true; // fails the anchored regex
    };
    if rest.is_empty() {
        return true;
    }
    !rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `isValidClaudeSignature` — delegates to the ported claude-signature crate,
/// exactly like the JS wrapper delegates to `rust/claude-signature`.
fn is_valid_claude_signature(v: &Value) -> Result<bool, String> {
    let out = openproxy_providers::claude_signature::is_valid_claude_signature_value(v.clone())?;
    Ok(out == Value::Bool(true))
}

fn is_thinking_block(b: &Value) -> bool {
    type_is(b, BLOCK_THINKING) || type_is(b, BLOCK_REDACTED_THINKING)
}

/// `buildThinkingPlaceholder("claude")` — normalizeClaudePassthrough always
/// passes the literal provider `"claude"` (claude.js:306), so the signature
/// is always attached.
fn thinking_placeholder() -> Value {
    json!({
        "type": BLOCK_THINKING,
        "thinking": ".",
        "signature": DEFAULT_THINKING_CLAUDE_SIGNATURE,
    })
}

// ── exported ports ───────────────────────────────────────────────────────────

/// Port of `lastCacheableToolIndex` (`open-sse/translator/formats/claude.js:20`).
pub fn last_cacheable_tool_index(tools: serde_json::Value) -> Result<serde_json::Value, String> {
    let Value::Array(arr) = &tools else {
        return Ok(json!(-1));
    };
    for i in (0..arr.len()).rev() {
        // tools[i]?.defer_loading !== true — only literal `true` skips
        if !matches!(prop(&arr[i], "defer_loading"), Some(Value::Bool(true))) {
            return Ok(json!(i));
        }
    }
    Ok(json!(-1))
}

/// Port of `hasValidContent` (`open-sse/translator/formats/claude.js:48`).
pub fn has_valid_content(msg: serde_json::Value) -> Result<serde_json::Value, String> {
    let c = req_prop(&msg, "content")?.cloned();
    let Some(c) = c else {
        return Ok(json!(false));
    };
    // `typeof msg.content === "string" && msg.content.trim()`
    if js_typeof(&c) == "string" {
        return Ok(json!(!js_str_trim(&c).is_empty()));
    }
    // `msg.content && typeof === "object" && !Array.isArray` → single block
    if js_truthy(&c) && js_typeof(&c) == "object" && !matches!(c, Value::Array(_)) {
        return Ok(json!(is_contentful_block(&c)?));
    }
    // `Array.isArray(msg.content)` → some(isContentfulBlock)
    if let Value::Array(blocks) = &c {
        for b in blocks {
            if is_contentful_block(b)? {
                return Ok(json!(true));
            }
        }
        return Ok(json!(false));
    }
    Ok(json!(false))
}

/// Port of `fixToolUseOrdering` (`open-sse/translator/formats/claude.js:116`).
pub fn fix_tool_use_ordering(messages: serde_json::Value) -> Result<serde_json::Value, String> {
    // `messages.length <= 1` — length read throws on null/undefined; other
    // non-arrays have undefined length → `undefined <= 1` is false → proceed.
    if is_undef(&messages) {
        return Err(
            "TypeError: Cannot read properties of undefined (reading 'length')".to_string(),
        );
    }
    if messages.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".to_string());
    }
    let len = match &messages {
        Value::Array(a) => a.len(),
        Value::String(s) => js_values::utf16::units(s).len(),
        _ => usize::MAX, // length undefined → `<= 1` false → continue
    };
    if len <= 1 {
        return Ok(messages);
    }
    // `for (const msg of messages)` — arrays iterate elements, strings
    // iterate code points; everything else throws `messages is not iterable`.
    let items: Vec<Value> = match &messages {
        Value::Array(a) => a.clone(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        _ => return Err("TypeError: messages is not iterable".to_string()),
    };

    // Pass 1: fix assistant messages with tool_use
    let mut pass1: Vec<Value> = Vec::with_capacity(items.len());
    for msg in items {
        let mut msg = msg;
        // `msg.role === "assistant"` — null msg throws on .role read
        req_prop(&msg, "role")?;
        let is_assistant = role_is(&msg, ROLE_ASSISTANT);
        let content_arr = prop(&msg, "content").and_then(|c| c.as_array()).cloned();
        if is_assistant && let Some(blocks) = content_arr {
            let mut has_tool_use = false;
            for b in &blocks {
                req_block_prop(b, "type")?;
                if type_is(b, BLOCK_TOOL_USE) {
                    has_tool_use = true;
                    break;
                }
            }
            if has_tool_use {
                let mut new_content: Vec<Value> = Vec::new();
                let mut found_tool_use = false;
                for block in blocks {
                    req_block_prop(&block, "type")?;
                    if type_is(&block, BLOCK_TOOL_USE) {
                        found_tool_use = true;
                        new_content.push(block);
                    } else if is_thinking_block(&block) || !found_tool_use {
                        new_content.push(block);
                    }
                }
                if let Some(c) = obj_get_mut(&mut msg, "content") {
                    *c = Value::Array(new_content);
                }
            }
        }
        pass1.push(msg);
    }

    // Pass 2: merge consecutive same-role messages
    let mut merged: Vec<Value> = Vec::new();
    for msg in pass1 {
        // `last && last.role === msg.role` — msg.role read throws on null
        req_prop(&msg, "role")?;
        let merge = match merged.last() {
            Some(last) => {
                let lr = prop(last, "role")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let mr = prop(&msg, "role")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                js_strict_eq(&lr, &mr)
            }
            None => false,
        };
        if merge {
            let last = merged.last_mut().unwrap(); // INFALLIBLE: merge implies last exists
            // `Array.isArray(x.content) ? x.content : [{type:"text",text:x.content}]`
            let wrap_content = |owner: &Value| -> Vec<Value> {
                match prop(owner, "content") {
                    Some(Value::Array(a)) => a.clone(),
                    Some(c) => vec![json!({ "type": BLOCK_TEXT, "text": c.clone() })],
                    None => vec![json!({
                        "type": BLOCK_TEXT,
                        "text": js_values::js::undefined()
                    })],
                }
            };
            let last_content = wrap_content(last);
            let msg_content = wrap_content(&msg);
            let mut tool_results: Vec<Value> = Vec::new();
            let mut other: Vec<Value> = Vec::new();
            for b in last_content.iter().chain(msg_content.iter()) {
                req_block_prop(b, "type")?;
                if type_is(b, BLOCK_TOOL_RESULT) {
                    tool_results.push(b.clone());
                } else {
                    other.push(b.clone());
                }
            }
            tool_results.extend(other);
            if let Some(c) = obj_get_mut(last, "content") {
                *c = Value::Array(tool_results);
            }
        } else {
            let content = match prop(&msg, "content") {
                Some(Value::Array(a)) => a.clone(),
                Some(c) => vec![json!({ "type": BLOCK_TEXT, "text": c.clone() })],
                None => vec![json!({
                    "type": BLOCK_TEXT,
                    "text": js_values::js::undefined()
                })],
            };
            let role = prop(&msg, "role")
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let mut m = Map::new();
            m.insert("role".to_string(), role);
            m.insert("content".to_string(), Value::Array(content));
            merged.push(Value::Object(m));
        }
    }
    Ok(Value::Array(merged))
}

/// Port of `normalizeClaudePassthrough` (`open-sse/translator/formats/claude.js:221`).
///
/// The original mutates `body` in place and returns it; the `&mut` binding
/// must leave `*body` exactly as the JS leaves its argument.
pub fn normalize_claude_passthrough(
    body: &mut serde_json::Value,
    model: Option<String>,
) -> Result<serde_json::Value, String> {
    let mut b = body.clone();
    let model_s = model.unwrap_or_default();

    // `!body || typeof body !== "object"` → return unchanged
    if !js_truthy(&b) || js_typeof(&b) != "object" {
        *body = b;
        return Ok(body.clone());
    }

    // 1. adaptive → enabled downgrade for Haiku <5
    let adaptive = prop(&b, "thinking")
        .and_then(|t| prop(t, "type"))
        .and_then(js_str)
        .is_some_and(|t| t == "adaptive");
    let haiku_old = is_adaptive_thinking_unsupported(&model_s);
    if adaptive
        && haiku_old
        && let Some(t) = obj_get_mut(&mut b, "thinking")
    {
        *t = json!({ "type": "enabled", "budget_tokens": 10000 });
    }

    // 2. strip output_config.effort for Haiku <5
    if haiku_old {
        let has_effort = prop(&b, "output_config")
            .and_then(|oc| prop_nn(oc, "effort"))
            .is_some();
        if has_effort {
            let mut drop_oc = false;
            if let Some(oc) = obj_get_mut(&mut b, "output_config") {
                js_delete_prop(oc, "effort")?;
                drop_oc = matches!(oc, Value::Object(m) if m.is_empty());
            }
            if drop_oc {
                obj_remove(&mut b, "output_config");
            }
        }
    }

    // originalLastRole (before folding)
    let original_last_role = prop(&b, "messages")
        .and_then(|m| m.as_array())
        .and_then(|a| a.last())
        .and_then(|m| prop(m, "role"))
        .cloned();

    // 3. wrap bare content-block objects
    if prop(&b, "messages").is_some_and(|m| m.is_array())
        && let Some(arr) = obj_get_mut(&mut b, "messages").and_then(|m| m.as_array_mut())
    {
        for msg in arr.iter_mut() {
            normalize_message_content(msg);
        }
    }

    // 4. fold mid-conversation system messages into neighbouring turns
    if prop(&b, "messages").is_some_and(|m| m.is_array()) {
        let src = prop(&b, "messages").unwrap().clone();
        let mut messages: Vec<Value> = Vec::new();
        for msg in src.as_array().unwrap().iter() {
            // `msg.role !== ROLE.SYSTEM` — plain read throws on nullish msg
            req_prop(msg, "role")?;
            if !role_is(msg, ROLE_SYSTEM) {
                messages.push(msg.clone());
                continue;
            }
            // `typeof msg.content === "string" ? … : Array.isArray ? map+join : ""`
            let text = match prop(msg, "content") {
                Some(c) if js_typeof(c) == "string" => js_str(c).unwrap_or_default(),
                Some(c) if c.is_array() => c
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|b| {
                        if js_typeof(b) == "string" {
                            js_str(b).unwrap_or_default()
                        } else {
                            // `b?.text || ""` — falsy → "", truthy → String(v)
                            let t = prop(b, "text")
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            if js_truthy(&t) {
                                js_to_string(&t)
                            } else {
                                String::new()
                            }
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if js_trim(&text).is_empty() {
                continue;
            }
            let block = json!({ "type": BLOCK_TEXT, "text": text });
            let prev_is_user = messages.last().is_some_and(|p| role_is(p, ROLE_USER));
            if prev_is_user {
                // copy-on-write: never mutate the caller's message objects
                let prev = messages.last_mut().unwrap(); // INFALLIBLE: checked above
                let mut content: Vec<Value> = match prop(prev, "content") {
                    Some(c) if js_typeof(c) == "string" => vec![json!({
                        "type": BLOCK_TEXT,
                        "text": c.clone()
                    })],
                    Some(Value::Array(a)) => a.clone(),
                    _ => Vec::new(),
                };
                content.push(block);
                *prev = spread_set(prev, "content", Value::Array(content));
                continue;
            }
            messages.push(json!({ "role": ROLE_USER, "content": [block] }));
        }
        if let Some(m) = obj_get_mut(&mut b, "messages") {
            *m = Value::Array(messages);
        }
    }

    // 5. drop invalid-signature thinking + foreign server_tool_use ids
    let thinking_enabled = prop(&b, "thinking")
        .and_then(|t| prop(t, "type"))
        .and_then(js_str)
        .is_some_and(|t| t == "enabled");
    let mut dropped_server_tool_use_ids: Vec<String> = Vec::new();
    if prop(&b, "messages").is_some_and(|m| m.is_array()) {
        let arr = obj_get_mut(&mut b, "messages")
            .and_then(|m| m.as_array_mut())
            .unwrap(); // INFALLIBLE: checked is_array
        for msg in arr.iter_mut() {
            // `msg.role !== ROLE.ASSISTANT` — plain read throws on nullish msg
            req_prop(msg, "role")?;
            if !role_is(msg, ROLE_ASSISTANT) {
                continue;
            }
            // `!Array.isArray(msg.content)` — plain read
            let content_is_array = req_prop(msg, "content")?.is_some_and(|c| c.is_array());
            if !content_is_array {
                continue;
            }
            let blocks = obj_get_mut(msg, "content")
                .and_then(|c| c.as_array_mut())
                .unwrap(); // INFALLIBLE: checked is_array
            let mut has_tool_use = false;
            let mut has_kept_thinking = false;
            let mut kept: Vec<Value> = Vec::with_capacity(blocks.len());
            for block in blocks.drain(..) {
                req_block_prop(&block, "type")?;
                if is_thinking_block(&block) {
                    let sig = prop(&block, "signature")
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if is_valid_claude_signature(&sig)? {
                        has_kept_thinking = true;
                        kept.push(block);
                    }
                    continue;
                }
                if is_foreign_server_tool_use_id(&block) {
                    if let Some(id) = prop_nn(&block, "id") {
                        dropped_server_tool_use_ids.push(js_to_string(id));
                    }
                    continue;
                }
                if type_is(&block, BLOCK_TOOL_USE) {
                    has_tool_use = true;
                }
                kept.push(block);
            }
            if let Some(c) = obj_get_mut(msg, "content") {
                *c = Value::Array(kept);
            }
            if thinking_enabled
                && !has_kept_thinking
                && has_tool_use
                && let Some(c) = obj_get_mut(msg, "content").and_then(|c| c.as_array_mut())
            {
                c.insert(0, thinking_placeholder());
            }
        }
    }

    // orphaned tool_result cleanup for dropped server_tool_use ids
    if !dropped_server_tool_use_ids.is_empty() && prop(&b, "messages").is_some_and(|m| m.is_array())
    {
        let arr = obj_get_mut(&mut b, "messages")
            .and_then(|m| m.as_array_mut())
            .unwrap();
        for msg in arr.iter_mut() {
            // `!Array.isArray(msg.content)` — plain read throws on nullish msg
            let content_is_array = req_prop(msg, "content")?.is_some_and(|c| c.is_array());
            if !content_is_array {
                continue;
            }
            let blocks = obj_get_mut(msg, "content")
                .and_then(|c| c.as_array_mut())
                .unwrap();
            blocks.retain(|block| {
                // `(block?.type === TOOL_RESULT || WEB_SEARCH) && ids.has(String(block.tool_use_id ?? ""))`
                let is_result = type_is(block, BLOCK_TOOL_RESULT)
                    || type_is(block, BLOCK_WEB_SEARCH_TOOL_RESULT);
                if !is_result {
                    return true;
                }
                let id_str = js_to_string_nn_empty(prop(block, "tool_use_id"));
                !dropped_server_tool_use_ids.contains(&id_str)
            });
        }
    }

    // 6. drop empty text/thinking blocks and emptied messages; restore tail
    if prop(&b, "messages").is_some_and(|m| m.is_array()) {
        let src = prop(&b, "messages").unwrap().clone();
        let mut out: Vec<Value> = Vec::new();
        'msgs: for mut msg in src.as_array().unwrap().iter().cloned() {
            // `msg.content` reads inside the filter throw on nullish msg
            req_prop(&msg, "content")?;
            match prop(&msg, "content") {
                Some(c) if js_typeof(c) == "string" => {
                    if js_str_trim(c).is_empty() {
                        continue 'msgs;
                    }
                    out.push(msg);
                }
                Some(Value::Array(_)) => {
                    let blocks = obj_get_mut(&mut msg, "content")
                        .and_then(|c| c.as_array_mut())
                        .unwrap(); // INFALLIBLE: matched Array above
                    blocks.retain(|block| {
                        // `block?.type` — optional chaining, nullish-safe
                        let drop_text = type_is(block, BLOCK_TEXT)
                            && block_text_trimmed(prop(block, "text")).is_empty();
                        let drop_thinking = type_is(block, BLOCK_THINKING)
                            && block_text_trimmed(prop(block, "thinking")).is_empty();
                        !(drop_text || drop_thinking)
                    });
                    if !blocks.is_empty() {
                        out.push(msg);
                    }
                }
                _ => out.push(msg),
            }
        }
        let tail_role = original_last_role.unwrap_or_else(js_values::js::undefined);
        let final_msgs = ensure_trailing_user_turn(Value::Array(out), tail_role)?;
        if let Some(m) = obj_get_mut(&mut b, "messages") {
            *m = final_msgs;
        }
    }

    *body = b.clone();
    Ok(b)
}

/// Port of `ensureTrailingUserTurn` (`open-sse/translator/formats/claude.js:355`).
pub fn ensure_trailing_user_turn(
    messages: serde_json::Value,
    original_last_role: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `!Array.isArray(messages) || originalLastRole === "assistant"` → unchanged
    let orig_is_assistant = js_str(&original_last_role).is_some_and(|r| r == ROLE_ASSISTANT);
    if !messages.is_array() || orig_is_assistant {
        return Ok(messages);
    }
    let arr = messages.as_array().unwrap(); // INFALLIBLE: is_array checked
    // `messages[messages.length - 1]?.role !== "assistant"` → unchanged
    let last_is_assistant = arr
        .last()
        .and_then(|m| prop(m, "role"))
        .and_then(js_str)
        .is_some_and(|r| r == ROLE_ASSISTANT);
    if !last_is_assistant {
        return Ok(messages);
    }
    let mut out = arr.clone();
    out.push(json!({
        "role": ROLE_USER,
        "content": [{ "type": BLOCK_TEXT, "text": TRAILING_USER_PLACEHOLDER }]
    }));
    Ok(Value::Array(out))
}

/// `capCacheControlBlocks` (claude.js:91-111) — trim markers past the
/// 4-marker budget, keeping the head anchors (last system block + last
/// cacheable tool) and the tail-most of the rest.
fn cap_cache_control_blocks(body: &mut Value) -> Result<(), String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Loc {
        Sys(usize),
        Tool(usize),
        Msg(usize, usize),
    }

    let sys_len = prop(body, "system")
        .and_then(|s| s.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let mut marked: Vec<Loc> = Vec::new();
    if let Some(sys) = prop(body, "system").and_then(|s| s.as_array()) {
        for (i, b) in sys.iter().enumerate() {
            if prop(b, "cache_control").is_some_and(js_truthy) {
                marked.push(Loc::Sys(i));
            }
        }
    }
    if let Some(tools) = prop(body, "tools").and_then(|t| t.as_array()) {
        for (i, t) in tools.iter().enumerate() {
            if prop(t, "cache_control").is_some_and(js_truthy) {
                marked.push(Loc::Tool(i));
            }
        }
    }
    if let Some(msgs) = prop(body, "messages").and_then(|m| m.as_array()) {
        for (mi, m) in msgs.iter().enumerate() {
            if let Some(blocks) = prop(m, "content").and_then(|c| c.as_array()) {
                for (bi, b) in blocks.iter().enumerate() {
                    if prop(b, "cache_control").is_some_and(js_truthy) {
                        marked.push(Loc::Msg(mi, bi));
                    }
                }
            }
        }
    }

    // lastCacheableToolIndex for the head check
    let last_tool = prop(body, "tools")
        .and_then(|t| t.as_array())
        .map(|tools| {
            let mut idx = -1i64;
            for (i, t) in tools.iter().enumerate().rev() {
                if !matches!(prop(t, "defer_loading"), Some(Value::Bool(true))) {
                    idx = i as i64;
                    break;
                }
            }
            idx
        })
        .unwrap_or(-1);

    let is_head = |loc: &Loc| -> bool {
        match loc {
            Loc::Sys(i) => sys_len > 0 && *i == sys_len - 1,
            Loc::Tool(i) => *i as i64 == last_tool,
            Loc::Msg(..) => false,
        }
    };
    let head_count = marked.iter().filter(|l| is_head(l)).count();
    let keep = 4usize.saturating_sub(head_count);
    let rest_count = marked.iter().filter(|l| !is_head(l)).count();
    let drop_n = rest_count.saturating_sub(keep);

    // delete cache_control from the first `drop_n` non-head marked blocks
    let mut dropped = 0usize;
    for loc in &marked {
        if dropped >= drop_n {
            break;
        }
        if is_head(loc) {
            continue;
        }
        let target = match loc {
            Loc::Sys(i) => path_get_mut(body, &[PathSeg::Key("system"), PathSeg::Idx(*i)]),
            Loc::Tool(i) => path_get_mut(body, &[PathSeg::Key("tools"), PathSeg::Idx(*i)]),
            Loc::Msg(mi, bi) => path_get_mut(
                body,
                &[
                    PathSeg::Key("messages"),
                    PathSeg::Idx(*mi),
                    PathSeg::Key("content"),
                    PathSeg::Idx(*bi),
                ],
            ),
        };
        if let Some(t) = target {
            js_delete_prop(t, "cache_control")?;
        }
        dropped += 1;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum PathSeg {
    Key(&'static str),
    Idx(usize),
}

/// Navigate `body` along key/index segments to a mutable element.
fn path_get_mut<'a>(v: &'a mut Value, path: &[PathSeg]) -> Option<&'a mut Value> {
    let mut cur = v;
    for seg in path {
        cur = match (cur, seg) {
            (Value::Object(m), PathSeg::Key(k)) => m.get_mut(*k)?,
            (Value::Array(a), PathSeg::Idx(i)) => a.get_mut(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Port of `anchorClaudeCache` (`open-sse/translator/formats/claude.js:395`).
pub fn anchor_claude_cache(body: serde_json::Value) -> Result<serde_json::Value, String> {
    let mut b = body;
    if !js_truthy(&b) || js_typeof(&b) != "object" {
        return Ok(b);
    }

    // normalize bare content-block objects first
    if prop(&b, "messages").is_some_and(|m| m.is_array())
        && let Some(arr) = obj_get_mut(&mut b, "messages").and_then(|m| m.as_array_mut())
    {
        for msg in arr.iter_mut() {
            normalize_message_content(msg);
        }
    }

    // defer_loading tools must not carry cache_control (#3567)
    if let Some(tools) = obj_get_mut(&mut b, "tools").and_then(|t| t.as_array_mut()) {
        for t in tools.iter_mut() {
            // `t?.defer_loading === true` — optional chaining, nullish-safe
            if matches!(prop(t, "defer_loading"), Some(Value::Bool(true))) {
                js_delete_prop(t, "cache_control")?;
            }
        }
    }

    // head anchor 1: last system block → 1h, others stripped
    if let Some(sys) = obj_get_mut(&mut b, "system").and_then(|s| s.as_array_mut()) {
        let last = sys.len().saturating_sub(1);
        for (i, block) in sys.iter_mut().enumerate() {
            // `typeof block !== "object" || block === null` → skip
            if js_typeof(block) != "object" || block.is_null() {
                continue;
            }
            if i == last {
                js_set_prop(
                    block,
                    "cache_control",
                    json!({ "type": "ephemeral", "ttl": "1h" }),
                )?;
            } else {
                js_delete_prop(block, "cache_control")?;
            }
        }
    }

    // head anchor 2: last cacheable tool → 1h, others stripped
    if let Some(tools) = obj_get_mut(&mut b, "tools").and_then(|t| t.as_array_mut()) {
        let mut last_idx = -1i64;
        for (i, t) in tools.iter().enumerate().rev() {
            if !matches!(prop(t, "defer_loading"), Some(Value::Bool(true))) {
                last_idx = i as i64;
                break;
            }
        }
        for (i, tool) in tools.iter_mut().enumerate() {
            if i as i64 == last_idx {
                js_set_prop(
                    tool,
                    "cache_control",
                    json!({ "type": "ephemeral", "ttl": "1h" }),
                )?;
            } else {
                js_delete_prop(tool, "cache_control")?;
            }
        }
    }

    // budget guard: >=4 markers → cap and return
    if count_cache_control_blocks(&b) >= 4 {
        cap_cache_control_blocks(&mut b)?;
        return Ok(b);
    }

    // tail anchor: last assistant's last cacheable block → 5m, then first-turn
    // fallback, then a tool loop's final tool results.
    let has_msgs = prop(&b, "messages").is_some_and(|m| m.is_array());
    if has_msgs {
        {
            let msgs = obj_get_mut(&mut b, "messages")
                .and_then(|m| m.as_array_mut())
                .unwrap(); // INFALLIBLE: checked is_array
            let mut anchored = false;
            for msg in msgs.iter_mut().rev() {
                // `!Array.isArray(msg.content)` — plain read throws on nullish
                let content_is_array = req_prop(msg, "content")?.is_some_and(|c| c.is_array());
                if !content_is_array {
                    continue;
                }
                // strip every block's cache_control (document order, reversed)
                if let Some(blocks) = obj_get_mut(msg, "content").and_then(|c| c.as_array_mut()) {
                    for block in blocks.iter_mut() {
                        js_delete_prop(block, "cache_control")?;
                    }
                }
                // prefer the last assistant turn
                if anchored || !role_is(msg, ROLE_ASSISTANT) {
                    continue;
                }
                anchored = mark_last_cacheable_block(msg)?;
            }
            // first turn of a conversation has no assistant yet
            if !anchored {
                for msg in msgs.iter_mut().rev() {
                    if mark_last_cacheable_block(msg)? {
                        break;
                    }
                }
            }
        }
        mark_final_tool_results(&mut b)?;
    }

    Ok(b)
}

/// Port of `hoistToolResultImages` (`open-sse/translator/formats/claude.js:473`).
pub fn hoist_tool_result_images(body: serde_json::Value) -> Result<serde_json::Value, String> {
    let mut b = body;
    // `!Array.isArray(body?.messages)` → unchanged (body may be nullish)
    let msgs_is_array =
        !b.is_null() && !is_undef(&b) && prop(&b, "messages").is_some_and(|m| m.is_array());
    if !msgs_is_array {
        return Ok(b);
    }

    let mut touched = false;
    let src = prop(&b, "messages").unwrap().clone();
    let mut new_messages: Vec<Value> = Vec::with_capacity(src.as_array().unwrap().len());
    for msg in src.as_array().unwrap().iter() {
        // `msg?.role !== "user" || !Array.isArray(msg.content)` → unchanged
        let is_user = !msg.is_null() && !is_undef(msg) && role_is(msg, ROLE_USER);
        let blocks = if is_user {
            prop(msg, "content").and_then(|c| c.as_array())
        } else {
            None
        };
        let Some(blocks) = blocks else {
            new_messages.push(msg.clone());
            continue;
        };
        let mut hoisted: Vec<Value> = Vec::new();
        let mut content: Vec<Value> = Vec::with_capacity(blocks.len());
        for block in blocks.iter() {
            // `block?.type !== TOOL_RESULT || !Array.isArray(block.content)`
            let is_tr = type_is(block, BLOCK_TOOL_RESULT);
            let inner = if is_tr {
                prop(block, "content").and_then(|c| c.as_array())
            } else {
                None
            };
            let Some(inner) = inner else {
                content.push(block.clone());
                continue;
            };
            let images: Vec<Value> = inner
                .iter()
                .filter(|c| type_is(c, BLOCK_IMAGE))
                .cloned()
                .collect();
            if images.is_empty() {
                content.push(block.clone());
                continue;
            }
            let rest: Vec<Value> = inner
                .iter()
                .filter(|c| !type_is(c, BLOCK_IMAGE))
                .cloned()
                .collect();
            let tool_use_id = js_to_string_nn_empty(prop(block, "tool_use_id"));
            hoisted.push(json!({
                "type": BLOCK_TEXT,
                "text": format!("[Image from tool result {tool_use_id}]")
            }));
            hoisted.extend(images);
            let new_inner = if rest.is_empty() {
                vec![json!({ "type": BLOCK_TEXT, "text": "(image attached below)" })]
            } else {
                rest
            };
            content.push(spread_set(block, "content", Value::Array(new_inner)));
        }
        if hoisted.is_empty() {
            new_messages.push(msg.clone());
            continue;
        }
        touched = true;
        // `[...content, ...hoisted]` — tool_result blocks lead, images follow
        let mut nc = content;
        nc.extend(hoisted);
        new_messages.push(spread_set(msg, "content", Value::Array(nc)));
    }

    if touched {
        b = spread_set(&b, "messages", Value::Array(new_messages));
    }
    Ok(b)
}

/// Provider quirks from the registry (oracle `PROVIDERS[p].quirks`):
/// minimax/minimax-cn drop output_config; deepseek whitelists
/// web_search tool types. (Registry data lives in providers crate;
/// these two quirks are the only ones prepareClaudeRequest reads.)
fn provider_quirks(provider: &str) -> (bool, Option<Vec<String>>) {
    match provider {
        "minimax" | "minimax-cn" => (true, None),
        "deepseek" => (
            false,
            Some(vec![
                "web_search_20250305".to_string(),
                "web_search_20260209".to_string(),
            ]),
        ),
        _ => (false, None),
    }
}

fn model_capabilities(provider: &Value, model: &Value) -> Value {
    match openproxy_providers::registry_capabilities::resolve_capabilities(
        provider.clone(),
        model.clone(),
    ) {
        Ok(v) => v
            .get("$caps")
            .cloned()
            .or_else(|| v.pointer("/$refine/base").cloned())
            .unwrap_or_else(|| json!({})),
        Err(_) => json!({}),
    }
}

fn sha256_hex(data: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `applyCloaking` (`claudeCloaking.js:113-140`): OAuth tokens only.
fn apply_cloaking(body: &Value, api_key: &str, session_id: Option<&str>) -> Value {
    if !api_key.contains("sk-ant-oat") {
        return body.clone();
    }
    let mut result = body.clone();
    let content = serde_json::to_string(body).unwrap_or_default();
    let cch = &sha256_hex(&content)[..5];
    let build_hash = {
        use rand::RngCore;
        let mut b = [0u8; 2];
        rand::rng().fill_bytes(&mut b);
        format!("{:02x}{:02x}", b[0], b[1])[..3].to_string()
    };
    let version = openproxy_providers::claude_cli_version::get_claude_cli_version()
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "2.0.0".to_string());
    let billing = format!(
        "x-anthropic-billing-header: cc_version={version}.{build_hash}; cc_entrypoint=sdk-cli; cch={cch};"
    );
    let billing_block = json!({"type": "text", "text": billing});
    if let Some(obj) = result.as_object_mut() {
        let system = obj.get("system").cloned();
        let new_system = match system {
            Some(Value::Array(blocks)) => {
                let already = blocks
                    .first()
                    .and_then(|b| b.get("text"))
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.starts_with("x-anthropic-billing-header:"));
                if already {
                    Value::Array(blocks)
                } else {
                    let mut v = vec![billing_block];
                    v.extend(blocks);
                    Value::Array(v)
                }
            }
            Some(Value::String(text)) => {
                json!([billing_block, {"type": "text", "text": text}])
            }
            _ => json!([billing_block]),
        };
        obj.insert("system".into(), new_system);
        let existing_user = obj
            .get("metadata")
            .and_then(|m| m.get("user_id"))
            .filter(|v| js_truthy(v))
            .cloned();
        if existing_user.is_none() {
            let device_id = sha256_hex(&format!("device:{api_key}"));
            let h = sha256_hex(&format!("account:{api_key}"));
            let variant = {
                let n = u8::from_str_radix(&h[16..17], 16).unwrap_or(0);
                format!("{:x}", (n & 0x3) | 0x8)
            };
            let account_uuid = format!(
                "{}-{}-4{}-{}{}-{}",
                &h[0..8],
                &h[8..12],
                &h[13..16],
                variant,
                &h[17..20],
                &h[20..32]
            );
            let session_uuid = session_id
                .map(|s| {
                    s.strip_prefix("claude:")
                        .or_else(|| s.strip_prefix("Claude:"))
                        .unwrap_or(s)
                        .trim()
                        .to_string()
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    use rand::RngCore;
                    let mut b = [0u8; 16];
                    rand::rng().fill_bytes(&mut b);
                    b[6] = (b[6] & 0x0f) | 0x40;
                    b[8] = (b[8] & 0x3f) | 0x80;
                    format!(
                        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10],
                        b[11], b[12], b[13], b[14], b[15]
                    )
                });
            let user_id = format!(
                "{{\"device_id\":\"{device_id}\",\"account_uuid\":\"{account_uuid}\",\"session_id\":\"{session_uuid}\"}}"
            );
            let mut metadata = obj
                .get("metadata")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            metadata.insert("user_id".into(), json!(user_id));
            obj.insert("metadata".into(), Value::Object(metadata));
        }
    }
    result
}

/// `prepareClaudeRequest(body, provider, apiKey, connectionId,
/// rawHeaders, sessionId)` (`translator/formats/claude.js:187-441`):
/// quirks, context_management gate, capability thinking/tool-choice
/// fixes, max_tokens clamp + thinking-budget reconcile, system /
/// message / tool cache anchoring, empty-message filtering,
/// tool ordering, thinking-block handling, tool filtering +
/// normalization, image hoisting, final tool-result marker, and
/// OAuth cloaking. Mutates `body` in place and returns it.
pub fn prepare_claude_request(
    body: &mut serde_json::Value,
    provider: Option<serde_json::Value>,
    api_key: Option<serde_json::Value>,
    connection_id: Option<serde_json::Value>,
    raw_headers: Option<serde_json::Value>,
    session_id: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let provider_v = provider.clone().unwrap_or(Value::Null);
    let provider_s = provider_v.as_str().unwrap_or_default().to_string();
    let (drop_output_config, supported_tool_types) = provider_quirks(&provider_s);
    if drop_output_config && let Some(o) = body.as_object_mut() {
        o.remove("output_config");
    }
    let is_anthropic_serving =
        provider_s == "claude" || provider_s.starts_with("anthropic-compatible-");
    if !is_anthropic_serving && let Some(o) = body.as_object_mut() {
        o.remove("context_management");
    }

    let model_v = prop(body, "model").cloned().unwrap_or(Value::Null);
    let caps = model_capabilities(&provider_v, &model_v);
    if let Some(off_type) = caps.get("thinkingOffType").filter(|v| js_truthy(v))
        && prop(body, "thinking")
            .and_then(|t| prop(t, "type"))
            .and_then(Value::as_str)
            == Some("disabled")
    {
        if let Some(o) = body.as_object_mut() {
            o.insert("thinking".into(), json!({"type": off_type}));
        }
        let effort = prop(body, "output_config")
            .and_then(|c| prop(c, "effort"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if matches!(effort.as_deref(), Some("xhigh" | "max"))
            && let Some(oc) = body
                .as_object_mut()
                .and_then(|o| o.get_mut("output_config"))
                .and_then(Value::as_object_mut)
        {
            oc.insert("effort".into(), json!("high"));
        }
    }
    if caps.get("forcedToolChoice") == Some(&Value::Bool(false)) {
        let tc_type = prop(body, "tool_choice")
            .and_then(|t| prop(t, "type"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if matches!(tc_type.as_deref(), Some("any" | "tool")) {
            let disable = prop(body, "tool_choice")
                .and_then(|t| t.get("disable_parallel_tool_use"))
                .cloned();
            let mut tc = Map::new();
            tc.insert("type".into(), json!("auto"));
            if let Some(d) = disable {
                tc.insert("disable_parallel_tool_use".into(), d);
            }
            if let Some(o) = body.as_object_mut() {
                o.insert("tool_choice".into(), Value::Object(tc));
            }
        }
    }

    // max_tokens clamp + thinking budget reconcile
    let max_tokens = prop(body, "max_tokens").and_then(Value::as_f64);
    if let Some(mut mt) = max_tokens.filter(|n| *n != 0.0) {
        let ceiling = caps
            .get("maxOutput")
            .and_then(Value::as_f64)
            .filter(|n| *n != 0.0)
            .unwrap_or(64_000.0);
        if mt > ceiling {
            mt = ceiling;
        }
        let thinking_type = prop(body, "thinking")
            .and_then(|t| prop(t, "type"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let budget = prop(body, "thinking")
            .and_then(|t| prop(t, "budget_tokens"))
            .and_then(Value::as_f64);
        if thinking_type.as_deref() == Some("enabled")
            && let Some(mut budget) = budget.filter(|b| *b != 0.0)
            && budget >= mt
        {
            mt = (budget + 1024.0).min(ceiling);
            if budget >= mt {
                budget = (mt - 1024.0).max(1024.0);
                if let Some(th) = body
                    .as_object_mut()
                    .and_then(|o| o.get_mut("thinking"))
                    .and_then(Value::as_object_mut)
                {
                    th.insert("budget_tokens".into(), json!(budget));
                }
            }
        }
        if let Some(o) = body.as_object_mut() {
            o.insert("max_tokens".into(), json!(mt));
        }
    }

    // 1. System cache anchor (last block, 1h)
    if let Some(system) = prop(body, "system").and_then(Value::as_array).cloned() {
        let len = system.len();
        let mapped: Vec<Value> = system
            .into_iter()
            .enumerate()
            .map(|(i, block)| {
                let mut b = match block {
                    Value::Object(mut m) => {
                        m.remove("cache_control");
                        Value::Object(m)
                    }
                    other => other,
                };
                if i + 1 == len
                    && let Some(m) = b.as_object_mut()
                {
                    m.insert(
                        "cache_control".into(),
                        json!({"type": "ephemeral", "ttl": "1h"}),
                    );
                }
                b
            })
            .collect();
        if let Some(o) = body.as_object_mut() {
            o.insert("system".into(), Value::Array(mapped));
        }
    }

    // 2. Messages
    if let Some(messages) = prop(body, "messages").and_then(Value::as_array).cloned() {
        let len = messages.len();
        let original_last_role = messages
            .last()
            .and_then(|m| prop(m, "role"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut filtered: Vec<Value> = Vec::new();
        for (i, mut msg) in messages.into_iter().enumerate() {
            // normalizeMessageContent: bare block object -> [block]
            if let Some(content) = msg.get("content").cloned()
                && content.is_object()
                && let Some(m) = msg.as_object_mut()
            {
                let mut block = content;
                if let Some(b) = block.as_object_mut() {
                    b.remove("cache_control");
                }
                m.insert("content".into(), Value::Array(vec![block]));
            }
            if let Some(blocks) = msg
                .as_object_mut()
                .and_then(|m| m.get_mut("content"))
                .and_then(Value::as_array_mut)
            {
                for block in blocks.iter_mut() {
                    if let Some(b) = block.as_object_mut() {
                        b.remove("cache_control");
                    }
                }
            }
            let is_final_assistant = i + 1 == len && role_is(&msg, ROLE_ASSISTANT);
            if is_final_assistant || has_valid_content(msg.clone())? == Value::Bool(true) {
                filtered.push(msg);
            }
        }
        let filtered_v = fix_tool_use_ordering(Value::Array(filtered))?;
        let filtered_v = ensure_trailing_user_turn(filtered_v, original_last_role)?;
        let mut filtered: Vec<Value> = filtered_v.as_array().cloned().unwrap_or_default();

        let last_is_user = filtered.last().is_some_and(|m| role_is(m, ROLE_USER));
        let deepseek_served = provider_s == "deepseek"
            || (provider_s == "opencode-go"
                && openproxy_providers::provider_models::is_deep_seek_model_value(
                    model_v.clone(),
                )? == Value::Bool(true));
        let thinking_type = prop(body, "thinking")
            .and_then(|t| prop(t, "type"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let thinking_enabled = last_is_user
            && (thinking_type.as_deref() == Some("enabled")
                || (deepseek_served && thinking_type.as_deref() == Some("adaptive")));
        let handles_thinking = provider_s == "claude"
            || provider_s.starts_with("anthropic-compatible")
            || provider_s == "deepseek";

        let mut last_assistant_processed = false;
        for msg in filtered.iter_mut().rev() {
            if !role_is(msg, ROLE_ASSISTANT) {
                continue;
            }
            let Some(blocks) = msg
                .as_object_mut()
                .and_then(|m| m.get_mut("content"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            if !last_assistant_processed && !blocks.is_empty() {
                for block in blocks.iter_mut().rev() {
                    if !is_thinking_block(block) {
                        if let Some(b) = block.as_object_mut() {
                            b.insert("cache_control".into(), json!({"type": "ephemeral"}));
                        }
                        break;
                    }
                }
                last_assistant_processed = true;
            }
            if handles_thinking || deepseek_served {
                let is_claude_native = provider_s == "claude";
                let mut has_tool_use = false;
                let mut has_kept_thinking = false;
                let mut kept: Vec<Value> = Vec::new();
                for mut block in blocks.drain(..) {
                    if is_thinking_block(&block) {
                        let text = prop(&block, "thinking")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if text.trim().is_empty() {
                            continue;
                        }
                        if is_claude_native {
                            let sig = prop(&block, "signature").cloned().unwrap_or(Value::Null);
                            if is_valid_claude_signature(&sig)? {
                                has_kept_thinking = true;
                                kept.push(block);
                            }
                        } else if deepseek_served {
                            has_kept_thinking = true;
                            kept.push(block);
                        } else {
                            if let Some(b) = block.as_object_mut() {
                                b.insert(
                                    "signature".into(),
                                    json!(DEFAULT_THINKING_CLAUDE_SIGNATURE),
                                );
                            }
                            has_kept_thinking = true;
                            kept.push(block);
                        }
                        continue;
                    }
                    if type_is(&block, BLOCK_TOOL_USE) {
                        has_tool_use = true;
                    }
                    kept.push(block);
                }
                *blocks = kept;
                if thinking_enabled && !has_kept_thinking && has_tool_use {
                    let mut placeholder = json!({
                        "type": BLOCK_THINKING,
                        "thinking": ".",
                    });
                    if provider_s != "deepseek" && !deepseek_served {
                        placeholder
                            .as_object_mut()
                            .unwrap()
                            .insert("signature".into(), json!(DEFAULT_THINKING_CLAUDE_SIGNATURE));
                    }
                    blocks.insert(0, placeholder);
                }
            }
        }
        if let Some(o) = body.as_object_mut() {
            o.insert("messages".into(), Value::Array(filtered));
        }
    }

    // 3. Tools
    if let Some(tools) = prop(body, "tools").and_then(Value::as_array).cloned() {
        let mut tools = tools;
        if provider_s != "claude" {
            tools = tools
                .into_iter()
                .filter(|tool| {
                    let t = prop(tool, "type").and_then(Value::as_str);
                    match t {
                        None => true,
                        Some("function") => true,
                        Some(other) => supported_tool_types
                            .as_ref()
                            .is_some_and(|w| w.iter().any(|x| x == other)),
                    }
                })
                .map(|tool| {
                    if let Some(f) = prop(&tool, "function").cloned() {
                        return json!({
                            "name": f.get("name").cloned().unwrap_or(Value::Null),
                            "description": f.get("description").cloned().unwrap_or(Value::Null),
                            "input_schema": f.get("parameters").cloned().unwrap_or(Value::Null),
                        });
                    }
                    if supported_tool_types.is_some() {
                        return tool;
                    }
                    match tool {
                        Value::Object(mut m) => {
                            m.remove("type");
                            Value::Object(m)
                        }
                        other => other,
                    }
                })
                .collect();
        }
        let last_cacheable = last_cacheable_tool_index(Value::Array(tools.clone()))?
            .as_i64()
            .unwrap_or(-1);
        let tools: Vec<Value> = tools
            .into_iter()
            .enumerate()
            .map(|(i, tool)| {
                let mut t = match tool {
                    Value::Object(mut m) => {
                        m.remove("cache_control");
                        Value::Object(m)
                    }
                    other => other,
                };
                if i as i64 == last_cacheable
                    && let Some(m) = t.as_object_mut()
                {
                    m.insert(
                        "cache_control".into(),
                        json!({"type": "ephemeral", "ttl": "1h"}),
                    );
                }
                t
            })
            .collect();
        if let Some(o) = body.as_object_mut() {
            if tools.is_empty() {
                o.remove("tools");
                o.remove("tool_choice");
            } else {
                o.insert("tools".into(), Value::Array(tools));
            }
        }
    }

    if provider_s != "claude" && !provider_s.starts_with("anthropic-compatible") {
        *body = hoist_tool_result_images(body.clone())?;
    }
    mark_final_tool_results(body)?;

    // Cloaking for OAuth tokens
    let api_key_s = api_key
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if (provider_s == "claude" || provider_s.starts_with("anthropic-compatible"))
        && !api_key_s.is_empty()
    {
        let sid = session_id
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let opts = json!({
                    "headers": raw_headers.clone().unwrap_or(Value::Null),
                    "body": body.clone(),
                    "connectionId": connection_id.clone().unwrap_or(Value::Null),
                    "scope": "claude",
                });
                openproxy_core::session::resolve_session_id(&opts)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
            });
        *body = apply_cloaking(body, &api_key_s, sid.as_deref());
    }
    Ok(body.clone())
}
