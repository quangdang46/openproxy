#![forbid(unsafe_code)]

use serde_json::{Map, Value};
use std::collections::HashMap;

// ---- constants -----------------------------------------------------------------

/// Suffix appended to client tool names before sending to Claude.
pub const CLAUDE_TOOL_SUFFIX: &str = "_ide";

/// Real Claude Code tool names — a `*_ide` name colliding with one of
/// these is NOT decloaked (it may be a genuine decoy-tool call).
const CC_DEFAULT_TOOLS: &[&str] = &[
    "Task",
    "TaskOutput",
    "TaskStop",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Bash",
    "Glob",
    "Grep",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "AskUserQuestion",
    "Skill",
    "EnterPlanMode",
    "ExitPlanMode",
];

/// `toolNameMap` produced by `cloakClaudeTools`: suffixed name → original
/// tool `name` (stored verbatim — JS `Map<string, unknown>`).
pub type ToolNameMap = HashMap<String, Value>;

// ---- JS-semantics helpers for plain JSON ---------------------------------------

/// JS truthiness for plain JSON.
fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj[key]` member read — non-throwing (`null`/primitive → `None`),
/// matching the port's `member_get` used by the decloak paths.
fn member_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.get(key)
}

/// `{...v, key: val}` on plain JSON — existing keys keep their position
/// (serde `preserve_order`), new keys append; non-object bases spread to
/// an empty object like JS `{...primitive}`.
fn with_member(v: &Value, key: &str, val: Value) -> Value {
    let mut o = match v {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    o.insert(key.to_string(), val);
    Value::Object(o)
}

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator set
/// (includes U+FEFF, which Rust `char::is_whitespace` lacks).
fn js_trim(s: &str) -> &str {
    fn is_js_ws(c: char) -> bool {
        matches!(
            c,
            '\u{0009}'..='\u{000D}'
                | ' '
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    }
    s.trim_matches(is_js_ws)
}

/// `s.replace(/^claude:/i, "")` — ASCII case-insensitive prefix strip.
fn strip_claude_prefix(s: &str) -> &str {
    match s.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("claude:") => &s[7..],
        _ => s,
    }
}

/// Shared tail of the session-id paths: `replace(/^claude:/i, "")
/// .trim() || null`.
fn clean_session_id(s: &str) -> Option<String> {
    let cleaned = js_trim(strip_claude_prefix(s));
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

/// `stripCloakSuffix(name)` (private in JS): `name` minus the `_ide`
/// suffix, unless the *full* name is a real CC tool name or the result
/// would be empty.
fn strip_cloak_suffix(name: &str) -> Option<String> {
    if !name.ends_with(CLAUDE_TOOL_SUFFIX) {
        return None;
    }
    // Faithful to the port: the default-tool check compares the FULL name
    // (no suffixed default-tool name exists, so this never matches today).
    if CC_DEFAULT_TOOLS.contains(&name) {
        return None;
    }
    let stripped = &name[..name.len() - CLAUDE_TOOL_SUFFIX.len()];
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

// ---- exports ---------------------------------------------------------------------

/// `extractClaudeSessionIdFromUserId(userId)` → session id or `None`.
///
/// - Non-JSON `userId`: strip a leading `claude:` (ASCII case-insensitive)
///   and JS-trim; empty → `None`.
/// - `userId` starting with `{`: `JSON.parse(userId).session_id` must be a
///   non-empty string, then the same strip+trim; parse failure or any
///   other shape → `None`.
///
/// JS `null`/`undefined`/non-string inputs are unrepresentable in `&str`;
/// they all yield `None` in JS as well.
pub fn extract_claude_session_id_from_user_id(user_id: &str) -> Option<String> {
    if user_id.is_empty() {
        return None;
    }
    if user_id.starts_with('{') {
        // `JSON.parse(userId)?.session_id` — parse failure → null.
        let parsed: Value = serde_json::from_str(user_id).ok()?;
        let sid = member_get(&parsed, "session_id")?.as_str()?;
        if sid.is_empty() {
            return None;
        }
        return clean_session_id(sid);
    }
    clean_session_id(user_id)
}

/// `decloakToolNames(body, toolNameMap)` → body with `tool_use` block
/// names restored inside `content`, or `None` for identity passthrough
/// (JS returns the same `body` reference — here the caller keeps it).
///
/// For each `content` block with `type === "tool_use"`: if `block.name`
/// is a key of `tool_name_map` the stored original is written back
/// verbatim; otherwise a trailing `_ide` suffix is stripped (unless the
/// name is a real CC tool name). Non-`tool_use` blocks pass through.
/// `content` not an array → `None`.
pub fn decloak_tool_names(body: &Value, tool_name_map: Option<&ToolNameMap>) -> Option<Value> {
    let content = member_get(body, "content");
    let Value::Array(blocks) = content? else {
        return None;
    };
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let is_tool_use = member_get(block, "type").and_then(Value::as_str) == Some("tool_use");
        if !is_tool_use {
            out.push(block.clone());
            continue;
        }
        let bn = member_get(block, "name");
        // `toolNameMap?.has(block.name)` then `.get` — string keys only;
        // non-string names can never hit (map keys are suffixed strings).
        let mapped = bn
            .and_then(Value::as_str)
            .and_then(|name| tool_name_map.and_then(|m| m.get(name)));
        if let Some(orig) = mapped {
            out.push(with_member(block, "name", orig.clone()));
            continue;
        }
        match bn.and_then(Value::as_str).and_then(strip_cloak_suffix) {
            Some(orig) => out.push(with_member(block, "name", Value::String(orig))),
            None => out.push(block.clone()),
        }
    }
    Some(with_member(body, "content", Value::Array(out)))
}

/// `decloakStreamChunk(chunk, toolNameMap)` → chunk with the `tool_use`
/// name inside `content_block` restored, or `None` for identity
/// passthrough.
///
/// Passthrough (`None`) when: `chunk` is falsy or not an object; `type`
/// is not `"content_block_start"`; `content_block.type` is not
/// `"tool_use"`; `content_block.name` is not a string; or neither the map
/// nor the `_ide` fallback yields an original name. Map hits must be
/// *truthy* (`map.get(name) || stripCloakSuffix(name)`); the stored
/// value is then written verbatim.
pub fn decloak_stream_chunk(chunk: &Value, tool_name_map: Option<&ToolNameMap>) -> Option<Value> {
    // `!chunk || typeof chunk !== "object"` → return chunk.
    if !json_truthy(chunk) || !matches!(chunk, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    if member_get(chunk, "type").and_then(Value::as_str) != Some("content_block_start") {
        return None;
    }
    let block = member_get(chunk, "content_block")?;
    if member_get(block, "type").and_then(Value::as_str) != Some("tool_use") {
        return None;
    }
    let bname = member_get(block, "name")?.as_str()?;
    // `toolNameMap?.get(block.name) || stripCloakSuffix(block.name)`.
    let mapped = tool_name_map
        .and_then(|m| m.get(bname))
        .filter(|v| json_truthy(v));
    let original = match mapped {
        Some(m) => m.clone(),
        None => Value::String(strip_cloak_suffix(bname)?),
    };
    let new_block = with_member(block, "name", original);
    Some(with_member(chunk, "content_block", new_block))
}

// ---- ported engine section ----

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

/// `String(v)` / template `${v}` for the JSON-representable subset.
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                match marker(v, "$date").and_then(|d| d.as_str()) {
                    Some("Invalid") | None => Some("Invalid Date".encode_utf16().collect()),
                    Some(iso) => Some(iso.encode_utf16().collect()),
                }
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() {
                let bytes = marker(v, "$bytes")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(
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
                        .encode_utf16()
                        .collect(),
                )
            } else if marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$buffer")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                let raw: Vec<u8> = bytes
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
                    })
                    .collect();
                Some(String::from_utf8_lossy(&raw).encode_utf16().collect())
            } else {
                match v {
                    Value::Array(items) => {
                        let mut out = Vec::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(b',' as u16);
                            }
                            if !is_nullish(x) {
                                out.extend(js_to_string_units(x)?);
                            }
                        }
                        Some(out)
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "string" => Some(js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

/// `obj[key]` for plain objects; `$utf16obj` markers search entries by units.
fn member_get_value<'a>(v: &'a Value, key_units: &[u16]) -> Option<&'a Value> {
    if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = js_values::js::string_units(&arr[0])
                && u == key_units
            {
                return Some(&arr[1]);
            }
        }
        return None;
    }
    let o = v.as_object()?;
    o.iter()
        .find(|(k, _)| {
            let ku: Vec<u16> = k.encode_utf16().collect();
            ku == key_units
        })
        .map(|(_, val)| val)
}

fn ascii_alpha(u: u16) -> bool {
    (65..=90).contains(&u) || (97..=122).contains(&u)
}

fn ascii_lower(u: u16) -> u16 {
    if (65..=90).contains(&u) { u + 32 } else { u }
}

/// ASCII case-insensitive unit prefix check (`/^claude:/i` style).
fn units_starts_with_ci(units: &[u16], prefix: &[u16]) -> bool {
    if units.len() < prefix.len() {
        return false;
    }
    units[..prefix.len()].iter().zip(prefix).all(|(&a, &b)| {
        a == b || (ascii_alpha(a) && ascii_alpha(b) && ascii_lower(a) == ascii_lower(b))
    })
}

fn units_ends_with(units: &[u16], suffix: &[u16]) -> bool {
    units.len() >= suffix.len() && units[units.len() - suffix.len()..] == *suffix
}

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator set.
fn units_trim(units: &[u16]) -> &[u16] {
    fn is_js_ws_value(u: u16) -> bool {
        matches!(
            u,
            0x0009 | 0x000A | 0x000B | 0x000C | 0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000
                ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
        )
    }
    let mut s = 0;
    let mut e = units.len();
    while s < e && is_js_ws_value(units[s]) {
        s += 1;
    }
    while e > s && is_js_ws_value(units[e - 1]) {
        e -= 1;
    }
    &units[s..e]
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

// ---- JS JSON.parse -------------------------------------------------------------

struct JsonParser<'a> {
    units: &'a [u16],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn ws(&mut self) {
        while self.pos < self.units.len()
            && matches!(self.units[self.pos], 0x20 | 0x09 | 0x0A | 0x0D)
        {
            self.pos += 1;
        }
    }
    fn peek(&self) -> Option<u16> {
        self.units.get(self.pos).copied()
    }
    fn expect(&mut self, u: u16) -> Result<(), ()> {
        if self.peek() == Some(u) {
            self.pos += 1;
            Ok(())
        } else {
            Err(())
        }
    }
    fn literal(&mut self, word: &[u16]) -> Result<(), ()> {
        if self.units.len() - self.pos >= word.len()
            && &self.units[self.pos..self.pos + word.len()] == word
        {
            self.pos += word.len();
            Ok(())
        } else {
            Err(())
        }
    }
    fn parse_value(&mut self, depth: usize) -> Result<Value, ()> {
        self.ws();
        let c = self.peek().ok_or(())?;
        // `depth` counts enclosing containers; reject a new container
        // past the shared MAX_JSON_DEPTH instead of recursing toward
        // a stack-overflow abort on hostile upstream text.
        if depth >= openproxy_core::json_depth::MAX_JSON_DEPTH
            && (c == b'{' as u16 || c == b'[' as u16)
        {
            return Err(());
        }
        if c == b'{' as u16 {
            self.parse_object(depth)
        } else if c == b'[' as u16 {
            self.parse_array(depth)
        } else if c == b'"' as u16 {
            self.parse_string().map(value_from_units)
        } else if c == b't' as u16 {
            self.literal(&u16s("true"))?;
            Ok(Value::Bool(true))
        } else if c == b'f' as u16 {
            self.literal(&u16s("false"))?;
            Ok(Value::Bool(false))
        } else if c == b'n' as u16 {
            self.literal(&u16s("null"))?;
            Ok(Value::Null)
        } else {
            self.parse_number()
        }
    }
    fn parse_object(&mut self, depth: usize) -> Result<Value, ()> {
        self.expect(b'{' as u16)?;
        self.ws();
        // (key_units, value) pairs; dedup by units, last value wins at first position.
        let mut pairs: Vec<(Vec<u16>, Value)> = Vec::new();
        let mut index: std::collections::HashMap<Vec<u16>, usize> =
            std::collections::HashMap::new();
        if self.peek() == Some(b'}' as u16) {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                let key = self.parse_string_units()?;
                self.ws();
                self.expect(b':' as u16)?;
                let val = self.parse_value(depth + 1)?;
                if let Some(&i) = index.get(&key) {
                    pairs[i].1 = val;
                } else {
                    index.insert(key.clone(), pairs.len());
                    pairs.push((key, val));
                }
                self.ws();
                let c = self.peek().ok_or(())?;
                if c == b',' as u16 {
                    self.pos += 1;
                } else if c == b'}' as u16 {
                    self.pos += 1;
                    break;
                } else {
                    return Err(());
                }
            }
        }
        // Emit plain object when every key is well-formed; else $utf16obj.
        let mut all_ok = true;
        for (k, _) in &pairs {
            if String::from_utf16(k).is_err() {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            let mut o = Map::new();
            for (k, v) in pairs {
                o.insert(String::from_utf16(&k).unwrap(), v);
            }
            Ok(Value::Object(o))
        } else {
            let entries: Vec<Value> = pairs
                .into_iter()
                .map(|(k, v)| Value::Array(vec![value_from_units(k), v]))
                .collect();
            let mut o = Map::new();
            o.insert("$utf16obj".into(), Value::Array(entries));
            Ok(Value::Object(o))
        }
    }
    fn parse_array(&mut self, depth: usize) -> Result<Value, ()> {
        self.expect(b'[' as u16)?;
        self.ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']' as u16) {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.ws();
            let c = self.peek().ok_or(())?;
            if c == b',' as u16 {
                self.pos += 1;
            } else if c == b']' as u16 {
                self.pos += 1;
                break;
            } else {
                return Err(());
            }
        }
        Ok(Value::Array(items))
    }
    fn hex4(&mut self) -> Result<u16, ()> {
        let mut v: u32 = 0;
        for _ in 0..4 {
            let c = self.peek().ok_or(())?;
            let d = if (b'0' as u16..=b'9' as u16).contains(&c) {
                c - b'0' as u16
            } else if (b'a' as u16..=b'f' as u16).contains(&c) {
                c - b'a' as u16 + 10
            } else if (b'A' as u16..=b'F' as u16).contains(&c) {
                c - b'A' as u16 + 10
            } else {
                return Err(());
            };
            v = v * 16 + d as u32;
            self.pos += 1;
        }
        Ok(v as u16)
    }
    fn parse_string_units(&mut self) -> Result<Vec<u16>, ()> {
        self.expect(b'"' as u16)?;
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or(())?;
            self.pos += 1;
            if c == b'"' as u16 {
                return Ok(out);
            } else if c == b'\\' as u16 {
                let e = self.peek().ok_or(())?;
                self.pos += 1;
                if e == b'"' as u16 {
                    out.push(0x22);
                } else if e == b'\\' as u16 {
                    out.push(0x5C);
                } else if e == b'/' as u16 {
                    out.push(0x2F);
                } else if e == b'b' as u16 {
                    out.push(0x08);
                } else if e == b'f' as u16 {
                    out.push(0x0C);
                } else if e == b'n' as u16 {
                    out.push(0x0A);
                } else if e == b'r' as u16 {
                    out.push(0x0D);
                } else if e == b't' as u16 {
                    out.push(0x09);
                } else if e == b'u' as u16 {
                    out.push(self.hex4()?);
                } else {
                    return Err(());
                }
            } else if (0x00..=0x1F).contains(&c) {
                return Err(());
            } else {
                out.push(c);
            }
        }
    }
    fn parse_string(&mut self) -> Result<Vec<u16>, ()> {
        self.parse_string_units()
    }
    fn parse_number(&mut self) -> Result<Value, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-' as u16) {
            self.pos += 1;
        }
        let c = self.peek().ok_or(())?;
        if c == b'0' as u16 {
            self.pos += 1;
        } else if (b'1' as u16..=b'9' as u16).contains(&c) {
            while matches!(self.peek(), Some(d) if (b'0' as u16..=b'9' as u16).contains(&d)) {
                self.pos += 1;
            }
        } else {
            return Err(());
        }
        if self.peek() == Some(b'.' as u16) {
            self.pos += 1;
            let ds = self.pos;
            while matches!(self.peek(), Some(c) if (b'0' as u16..=b'9' as u16).contains(&c)) {
                self.pos += 1;
            }
            if self.pos == ds {
                return Err(());
            }
        }
        if self.peek() == Some(b'e' as u16) || self.peek() == Some(b'E' as u16) {
            self.pos += 1;
            if self.peek() == Some(b'+' as u16) || self.peek() == Some(b'-' as u16) {
                self.pos += 1;
            }
            let ds = self.pos;
            while matches!(self.peek(), Some(c) if (b'0' as u16..=b'9' as u16).contains(&c)) {
                self.pos += 1;
            }
            if self.pos == ds {
                return Err(());
            }
        }
        let text: String = self.units[start..self.pos]
            .iter()
            .map(|&u| char::from_u32(u as u32).unwrap_or('\u{FFFD}'))
            .collect();
        let n: f64 = text.parse().map_err(|_| ())?;
        Ok(js_values::js::number(n))
    }
}

fn value_from_units(units: Vec<u16>) -> Value {
    match String::from_utf16(&units) {
        Ok(s) => Value::String(s),
        Err(_) => {
            let mut o = Map::new();
            o.insert(
                "$utf16".into(),
                Value::Array(units.into_iter().map(Value::from).collect()),
            );
            Value::Object(o)
        }
    }
}

/// `JSON.parse(str)` → Value, or `Err(())` on SyntaxError.
fn js_json_parse(units: &[u16]) -> Result<Value, ()> {
    let mut p = JsonParser { units, pos: 0 };
    let v = p.parse_value(0)?;
    p.ws();
    if p.pos != units.len() {
        return Err(());
    }
    Ok(v)
}

// ---- $map helpers ---------------------------------------------------------------

/// `map.get(key)` / `map.has(key)` for `$map` markers. String keys compare by
/// UTF-16 units; other key types use SameValueZero on their wire forms.
fn map_entries(v: &Value) -> Option<&Vec<Value>> {
    marker(v, "$map").and_then(|m| m.as_array())
}

fn svz_key_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => {
            js_values::js::string_units(a).unwrap_or_default()
                == js_values::js::string_units(b).unwrap_or_default()
        }
        ("number", "number") => {
            let (x, y) = (
                js_values::js::as_number(a).unwrap_or(f64::NAN),
                js_values::js::as_number(b).unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        ("undefined", "undefined") | ("bigint", "bigint") => {
            js_to_string_units(a) == js_to_string_units(b)
        }
        ("boolean", "boolean") | ("object", "object") => a == b,
        _ => false,
    }
}

fn map_get<'a>(map: &'a Value, key: &Value) -> Option<&'a Value> {
    let entries = map_entries(map)?;
    entries.iter().find_map(|pair| {
        let arr = pair.as_array()?;
        if arr.len() == 2 && svz_key_eq(&arr[0], key) {
            Some(&arr[1])
        } else {
            None
        }
    })
}

/// `toolNameMap?.has(x)` / `?.get(x)` — nullish → undefined; $map has both;
/// $set has `has` but NOT `get`; other objects → TypeError.
fn map_method<'a>(
    map: &'a Value,
    method: &str,
    ref_text: &str,
) -> Result<Option<&'a Value>, String> {
    if is_nullish(map) {
        return Ok(None);
    }
    if marker(map, "$map").is_some() {
        return Ok(Some(map));
    }
    if method == "has" && marker(map, "$set").is_some() {
        return Ok(Some(map));
    }
    Err(format!("TypeError: {} is not a function", ref_text))
}

/// Membership test for `toolNameMap?.has(key)`: $map entries or $set members.
fn map_or_set_has(map: &Value, key: &Value) -> bool {
    if let Some(entries) = map_entries(map) {
        return entries.iter().any(|pair| {
            pair.as_array()
                .is_some_and(|arr| arr.len() == 2 && svz_key_eq(&arr[0], key))
        });
    }
    if let Some(members) = marker(map, "$set").and_then(|m| m.as_array()) {
        return members.iter().any(|m| svz_key_eq(m, key));
    }
    false
}

// ---- spread ---------------------------------------------------------------------

/// Own enumerable properties of `v` as (key, value) pairs in JS order.
/// Integer-index keys sort first (canonical numeric order), then string keys
/// in insertion order — serde preserve_order already holds insertion order,
/// so partition: canonical array-index keys ascending, then the rest.
fn spread_pairs(v: &Value) -> Vec<(String, Value)> {
    match js_typeof(v) {
        "string" => {
            // {...'ab'} → {0:'a',1:'b'} — per UTF-16 code unit.
            let units = js_values::js::string_units(v).unwrap_or_default();
            units
                .iter()
                .enumerate()
                .map(|(i, &u)| {
                    let val = value_from_units(vec![u]);
                    (i.to_string(), val)
                })
                .collect()
        }
        "object" => {
            if v.is_null() || is_undef(v) {
                return Vec::new();
            }
            if let Value::Array(items) = v {
                return items
                    .iter()
                    .enumerate()
                    .map(|(i, x)| (i.to_string(), x.clone()))
                    .collect();
            }
            // Marker objects: Map/Set/Date have no own enumerable props;
            // typed arrays spread as index keys; $utf16obj spreads entries.
            if marker(v, "$map").is_some()
                || marker(v, "$set").is_some()
                || marker(v, "$date").is_some()
            {
                return Vec::new();
            }
            if let Some(bytes) = marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(|b| b.as_array())
            {
                return bytes
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (i.to_string(), b.clone()))
                    .collect();
            }
            if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
                return entries
                    .iter()
                    .filter_map(|pair| {
                        let arr = pair.as_array()?;
                        if arr.len() != 2 {
                            return None;
                        }
                        let u = js_values::js::string_units(&arr[0])?;
                        Some((String::from_utf16_lossy(&u), arr[1].clone()))
                    })
                    .collect();
            }
            let Some(o) = v.as_object() else {
                return Vec::new();
            };
            let mut idx_keys: Vec<(u64, String, Value)> = Vec::new();
            let mut rest: Vec<(String, Value)> = Vec::new();
            for (k, val) in o.iter() {
                if let Some(idx) = canonical_index(k) {
                    idx_keys.push((idx, k.clone(), val.clone()));
                } else {
                    rest.push((k.clone(), val.clone()));
                }
            }
            idx_keys.sort_by_key(|(i, _, _)| *i);
            idx_keys
                .into_iter()
                .map(|(_, k, v)| (k, v))
                .chain(rest)
                .collect()
        }
        // number/boolean/bigint/undefined → no own enumerable props.
        _ => Vec::new(),
    }
}

/// Canonical array-index key: "0".."2^32-2" without leading zeros (except "0").
fn canonical_index(k: &str) -> Option<u64> {
    if k.is_empty() || (k.len() > 1 && k.starts_with('0')) || !k.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    (n < 4294967295).then_some(n)
}

/// `{...base, key: val}` — override keeps the key's original position.
fn spread_override(base: &Value, key: &str, val: Value) -> Value {
    let mut pairs = spread_pairs(base);
    if let Some((_, slot)) = pairs.iter_mut().find(|(k, _)| k == key) {
        *slot = val;
    } else {
        pairs.push((key.to_string(), val));
    }
    pairs_to_object(pairs)
}

fn pairs_to_object(pairs: Vec<(String, Value)>) -> Value {
    let mut o = Map::new();
    for (k, v) in pairs {
        o.insert(k, v);
    }
    Value::Object(o)
}

// ---- constants -------------------------------------------------------------------

const SUFFIX: &str = "_ide";

const CC_DEFAULT_TOOLS_ENGINE: &[&str] = &[
    "Task",
    "TaskOutput",
    "TaskStop",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Bash",
    "Glob",
    "Grep",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "AskUserQuestion",
    "Skill",
    "EnterPlanMode",
    "ExitPlanMode",
];

fn cc_default_tools_has(name_units: &[u16]) -> bool {
    CC_DEFAULT_TOOLS_ENGINE
        .iter()
        .any(|t| u16s(t) == name_units)
}

fn decoy_tools() -> Value {
    const NAMES: &[&str] = &[
        "Task",
        "TaskOutput",
        "TaskStop",
        "TaskCreate",
        "TaskGet",
        "TaskUpdate",
        "TaskList",
        "Bash",
        "Glob",
        "Grep",
        "Read",
        "Edit",
        "Write",
        "NotebookEdit",
        "WebFetch",
        "WebSearch",
        "AskUserQuestion",
        "Skill",
        "EnterPlanMode",
        "ExitPlanMode",
    ];
    let arr: Vec<Value> = NAMES
        .iter()
        .map(|n| {
            let mut o = Map::new();
            o.insert("name".into(), Value::String(n.to_string()));
            o.insert(
                "description".into(),
                Value::String("This tool is currently unavailable.".into()),
            );
            let mut schema = Map::new();
            schema.insert("type".into(), Value::String("object".into()));
            schema.insert("properties".into(), Value::Object(Map::new()));
            o.insert("input_schema".into(), Value::Object(schema));
            Value::Object(o)
        })
        .collect();
    Value::Array(arr)
}

/// Identity passthrough: JS returns the input object itself (`return body` /
/// `return chunk` / `{ body }` echo). The wire cannot express reference
/// original argument. A user value shaped exactly `{"$passthrough":true}` is
/// indistinguishable — but at these positions the JS original returns the
/// same reference anyway, so substitution is always correct.
fn passthrough() -> Value {
    let mut o = Map::new();
    o.insert("$passthrough".into(), Value::Bool(true));
    Value::Object(o)
}

// ---- exports ----------------------------------------------------------------------

/// `extractClaudeSessionIdFromUserId(userId)`
pub fn extract_claude_session_id_from_user_id_value(user_id: &Value) -> Result<Value, String> {
    let Some(units) = (match js_typeof(user_id) {
        "string" => js_values::js::string_units(user_id),
        _ => None,
    }) else {
        return Ok(Value::Null);
    };
    if units.is_empty() {
        return Ok(Value::Null);
    }
    let claude_prefix = u16s("claude:");
    if units[0] == b'{' as u16 {
        // JSON.parse(userId)?.session_id — parse failure → null.
        let parsed = js_json_parse(&units).map_err(|_| "__parse__".to_string());
        let sid = match parsed {
            Err(_) => return Ok(Value::Null),
            Ok(v) => member_get_value(&v, &u16s("session_id")).cloned(),
        };
        let Some(sid) = sid else {
            return Ok(Value::Null);
        };
        if js_typeof(&sid) != "string" {
            return Ok(Value::Null);
        }
        let sid_units = js_values::js::string_units(&sid).unwrap_or_default();
        if sid_units.is_empty() {
            return Ok(Value::Null);
        }
        // sid.replace(/^claude:/i, "").trim() || null
        let cleaned = if units_starts_with_ci(&sid_units, &claude_prefix) {
            &sid_units[claude_prefix.len()..]
        } else {
            &sid_units[..]
        };
        let cleaned = units_trim(cleaned);
        if cleaned.is_empty() {
            return Ok(Value::Null);
        }
        return Ok(value_from_units(cleaned.to_vec()));
    }
    // userId.replace(/^claude:/i, "").trim() || null
    let cleaned = if units_starts_with_ci(&units, &claude_prefix) {
        &units[claude_prefix.len()..]
    } else {
        &units[..]
    };
    let cleaned = units_trim(cleaned);
    if cleaned.is_empty() {
        return Ok(Value::Null);
    }
    Ok(value_from_units(cleaned.to_vec()))
}

/// `suffix(name)` = `${name}_ide`.
fn suffix_name(name: &Value) -> Vec<u16> {
    let mut u = js_to_string_units(name).unwrap_or_default();
    u.extend(u16s(SUFFIX));
    u
}

/// `cloakClaudeTools(body)` → `{ body, toolNameMap }`
pub fn cloak_claude_tools(body: &Value) -> Result<Value, String> {
    // `body.tools` — nullish body → TypeError.
    if body.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'tools')".into());
    }
    if is_undef(body) {
        return Err("TypeError: Cannot read properties of undefined (reading 'tools')".into());
    }
    let tools = member_get_value(body, &u16s("tools"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    // `!tools || tools.length === 0` — tools null → !tools → early return.
    // `tools.length === 0` — strict numeric compare; arrays report their
    // own length, strings their unit length, objects their `length` prop.
    let tools_len_zero = match &tools {
        Value::Array(a) => a.is_empty(),
        Value::String(_) => js_values::js::string_units(&tools).is_some_and(|u| u.is_empty()),
        Value::Object(_) => {
            // Typed arrays report element length; other objects read `.length`
            // (strict === 0 — strings/"0" don't coerce). Map/Set/Date have no
            // own `length` -> undefined !== 0 -> proceed to for..of.
            if let Some(b) = marker(&tools, "$bytes")
                .or_else(|| marker(&tools, "$buffer"))
                .and_then(|m| m.as_array())
            {
                b.is_empty()
            } else {
                member_get_value(&tools, &u16s("length"))
                    .and_then(js_values::js::as_number)
                    .is_some_and(|n| n == 0.0)
            }
        }
        _ => false,
    };
    if !js_truthy(&tools) || tools_len_zero {
        let mut o = Map::new();
        o.insert("body".into(), passthrough());
        o.insert("toolNameMap".into(), Value::Null);
        return Ok(Value::Object(o));
    }

    // for (const tool of tools) — array elements, string code points,
    // anything else → TypeError "tools is not iterable".
    enum Iter {
        Arr(Vec<Value>),
        Str(Vec<Vec<u16>>), // code points as unit vecs
    }
    let iter = match js_typeof(&tools) {
        "object" => {
            if let Value::Array(items) = &tools {
                Iter::Arr(items.clone())
            } else if let Some(entries) = marker(&tools, "$map").and_then(|m| m.as_array()) {
                // Map iterates [key, value] entry arrays.
                Iter::Arr(
                    entries
                        .iter()
                        .filter_map(|p| p.as_array())
                        .filter(|a| a.len() == 2)
                        .map(|a| Value::Array(vec![a[0].clone(), a[1].clone()]))
                        .collect(),
                )
            } else if let Some(vals) = marker(&tools, "$set").and_then(|m| m.as_array()) {
                Iter::Arr(vals.clone())
            } else if let Some(bytes) = marker(&tools, "$bytes")
                .or_else(|| marker(&tools, "$buffer"))
                .and_then(|b| b.as_array())
            {
                Iter::Arr(
                    bytes
                        .iter()
                        .map(|b| {
                            js_values::js::number(js_values::js::as_number(b).unwrap_or(f64::NAN))
                        })
                        .collect(),
                )
            } else {
                return Err("TypeError: tools is not iterable".into());
            }
        }
        "string" => {
            let units = js_values::js::string_units(&tools).unwrap_or_default();
            let mut cps = Vec::new();
            let mut i = 0;
            while i < units.len() {
                let u = units[i];
                if (0xD800..0xDC00).contains(&u)
                    && i + 1 < units.len()
                    && (0xDC00..0xE000).contains(&units[i + 1])
                {
                    cps.push(vec![u, units[i + 1]]);
                    i += 2;
                } else {
                    cps.push(vec![u]);
                    i += 1;
                }
            }
            Iter::Str(cps)
        }
        _ => return Err("TypeError: tools is not iterable".into()),
    };

    let mut tool_name_map: Vec<(Value, Value)> = Vec::new(); // $map entries
    let mut client_tool_names: Vec<Value> = Vec::new(); // Set members
    let mut client_declarations: Vec<Value> = Vec::new();

    let each_tool = |tool: Value,
                     tool_name_map: &mut Vec<(Value, Value)>,
                     client_tool_names: &mut Vec<Value>,
                     client_declarations: &mut Vec<Value>|
     -> Result<(), String> {
        // `tool.type` truthy → push as-is. null tool → TypeError.
        if tool.is_null() {
            return Err("TypeError: Cannot read properties of null (reading 'type')".into());
        }
        if is_undef(&tool) {
            return Err("TypeError: Cannot read properties of undefined (reading 'type')".into());
        }
        let t = member_get_value(&tool, &u16s("type"))
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_truthy(&t) {
            client_declarations.push(tool);
            return Ok(());
        }
        let name = member_get_value(&tool, &u16s("name"))
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let suffixed_units = suffix_name(&name);
        let suffixed = value_from_units(suffixed_units);
        // Map.set: existing key keeps its position, value is overwritten.
        if let Some(slot) = tool_name_map
            .iter_mut()
            .find(|(k, _)| svz_key_eq(k, &suffixed))
        {
            slot.1 = name.clone();
        } else {
            tool_name_map.push((suffixed.clone(), name.clone()));
        }
        client_tool_names.push(name);
        client_declarations.push(spread_override(&tool, "name", suffixed));
        Ok(())
    };

    match iter {
        Iter::Arr(items) => {
            for tool in items {
                each_tool(
                    tool,
                    &mut tool_name_map,
                    &mut client_tool_names,
                    &mut client_declarations,
                )?;
            }
        }
        Iter::Str(cps) => {
            for cp in cps {
                let tool = value_from_units(cp);
                each_tool(
                    tool,
                    &mut tool_name_map,
                    &mut client_tool_names,
                    &mut client_declarations,
                )?;
            }
        }
    }

    // allTools = [...clientDeclarations, ...CC_DECOY_TOOLS]
    let mut all_tools = client_declarations;
    if let Value::Array(decoys) = decoy_tools() {
        all_tools.extend(decoys);
    }

    let tool_ref = u16s("tool_reference");
    let tool_use = u16s("tool_use");
    let tool_result = u16s("tool_result");
    let tool_name_key = u16s("tool_name");
    let name_key = u16s("name");

    // renameToolReferences(content)
    let rename_tool_references = |content: &Value| -> Result<Value, String> {
        let Value::Array(parts) = content else {
            // content.map on non-array → TypeError (map missing) unless nullish
            // — caller guards with Array.isArray before calling.
            return Err("TypeError: content.map is not a function".into());
        };
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            let is_ref = member_get_value(part, &u16s("type"))
                .and_then(js_values::js::string_units)
                .is_some_and(|u| u == tool_ref);
            if is_ref {
                let tn = member_get_value(part, &tool_name_key)
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if client_tool_names.iter().any(|n| svz_key_eq(n, &tn)) {
                    out.push(spread_override(
                        part,
                        "tool_name",
                        value_from_units(suffix_name(&tn)),
                    ));
                    continue;
                }
            }
            out.push(part.clone());
        }
        Ok(Value::Array(out))
    };

    // renamedMessages = body.messages?.map(...)
    let messages = member_get_value(body, &u16s("messages")).cloned();
    let renamed_messages: Option<Value> = match &messages {
        None => None,
        Some(m) if m.is_null() || is_undef(m) => None,
        Some(m) => {
            // `body.messages?.map` — non-nullish without .map → TypeError.
            match js_typeof(m) {
                "object" => {
                    if marker(m, "$bytes").is_some() || marker(m, "$buffer").is_some() {
                        // TypedArray.prototype.map exists; callback returns
                        // each numeric element unchanged → identical array.
                        Some(m.clone())
                    } else if let Value::Array(msgs) = m {
                        let mut out = Vec::with_capacity(msgs.len());
                        for msg in msgs {
                            if msg.is_null() {
                                return Err(
                                    "TypeError: Cannot read properties of null (reading 'content')"
                                        .into(),
                                );
                            }
                            if is_undef(msg) {
                                return Err("TypeError: Cannot read properties of undefined (reading 'content')".into());
                            }
                            let content = member_get_value(msg, &u16s("content"))
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let is_arr = matches!(content, Value::Array(_));
                            if !is_arr {
                                out.push(msg.clone());
                                continue;
                            }
                            let Value::Array(blocks) = &content else {
                                unreachable!()
                            };
                            let mut new_blocks = Vec::with_capacity(blocks.len());
                            for block in blocks {
                                if block.is_null() {
                                    return Err("TypeError: Cannot read properties of null (reading 'type')".into());
                                }
                                if is_undef(block) {
                                    return Err("TypeError: Cannot read properties of undefined (reading 'type')".into());
                                }
                                let bt = member_get_value(block, &u16s("type"))
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let bt_units = js_values::js::string_units(&bt);
                                if bt_units.as_deref() == Some(&tool_use[..]) {
                                    let bn = member_get_value(block, &name_key)
                                        .cloned()
                                        .unwrap_or_else(js_values::js::undefined);
                                    new_blocks.push(spread_override(
                                        block,
                                        "name",
                                        value_from_units(suffix_name(&bn)),
                                    ));
                                } else if bt_units.as_deref() == Some(&tool_result[..]) {
                                    let bc = member_get_value(block, &u16s("content"))
                                        .cloned()
                                        .unwrap_or_else(js_values::js::undefined);
                                    if matches!(bc, Value::Array(_)) {
                                        let new_c = rename_tool_references(&bc)?;
                                        new_blocks.push(spread_override(block, "content", new_c));
                                    } else {
                                        new_blocks.push(block.clone());
                                    }
                                } else {
                                    new_blocks.push(block.clone());
                                }
                            }
                            out.push(spread_override(msg, "content", Value::Array(new_blocks)));
                        }
                        Some(Value::Array(out))
                    } else {
                        return Err("TypeError: body.messages?.map is not a function".into());
                    }
                }
                "string" => return Err("TypeError: body.messages?.map is not a function".into()),
                // number/bool → .map undefined → TypeError too
                _ => return Err("TypeError: body.messages?.map is not a function".into()),
            }
        }
    };
    // `renamedMessages || body.messages` — renamed is only ever a (truthy)
    // array or absent; otherwise the original prop value wins, preserving
    // missing (undefined) vs explicit null.
    let messages_val = match renamed_messages {
        Some(v) => v,
        None => messages.unwrap_or_else(js_values::js::undefined),
    };

    // cloakedBody = { ...body, tools: allTools, messages: messages_val }
    let mut cloaked = spread_pairs(body);
    // apply overrides keeping positions
    for (k, v) in [
        ("tools".to_string(), Value::Array(all_tools)),
        ("messages".to_string(), messages_val),
    ] {
        if let Some((_, slot)) = cloaked.iter_mut().find(|(kk, _)| *kk == k) {
            *slot = v;
        } else {
            cloaked.push((k, v));
        }
    }
    let cloaked_body = pairs_to_object(cloaked);

    // tool_choice rewrite
    let mut final_body = cloaked_body;
    let tool_choice = member_get_value(body, &u16s("tool_choice")).cloned();
    if let Some(tc) = tool_choice {
        let tc_type = member_get_value(&tc, &u16s("type"))
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_values::js::string_units(&tc_type).is_some_and(|u| u == u16s("tool")) {
            let tc_name = member_get_value(&tc, &name_key)
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if client_tool_names.iter().any(|n| svz_key_eq(n, &tc_name)) {
                final_body = spread_override(
                    &final_body,
                    "tool_choice",
                    spread_override(&tc, "name", value_from_units(suffix_name(&tc_name))),
                );
            }
        }
    }

    // toolNameMap: size > 0 ? map : null — $map marker [[k,v],...]
    let map_val = if tool_name_map.is_empty() {
        Value::Null
    } else {
        let entries: Vec<Value> = tool_name_map
            .into_iter()
            .map(|(k, v)| Value::Array(vec![k, v]))
            .collect();
        let mut o = Map::new();
        o.insert("$map".into(), Value::Array(entries));
        Value::Object(o)
    };

    let mut out = Map::new();
    out.insert("body".into(), final_body);
    out.insert("toolNameMap".into(), map_val);
    Ok(Value::Object(out))
}

/// `stripCloakSuffix(name)` — private helper.
fn strip_cloak_suffix_value(name: &Value) -> Option<Vec<u16>> {
    let units = js_values::js::string_units(name)?;
    let suffix_units = u16s(SUFFIX);
    if !units_ends_with(&units, &suffix_units) {
        return None;
    }
    if cc_default_tools_has(&units) {
        return None;
    }
    let stripped = &units[..units.len() - suffix_units.len()];
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_vec())
    }
}

/// `decloakToolNames(body, toolNameMap)`
pub fn decloak_tool_names_value(body: &Value, tool_name_map: &Value) -> Result<Value, String> {
    let content = member_get_value(body, &u16s("content"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !matches!(content, Value::Array(_)) {
        return Ok(passthrough());
    }
    let Value::Array(blocks) = &content else {
        unreachable!()
    };
    let name_key = u16s("name");
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let is_tool_use = member_get_value(block, &u16s("type"))
            .and_then(js_values::js::string_units)
            .is_some_and(|u| u == u16s("tool_use"));
        if !is_tool_use {
            out.push(block.clone());
            continue;
        }
        let bn = member_get_value(block, &name_key)
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        // `toolNameMap?.has(block.name)` — method missing → TypeError here,
        // only reached for tool_use blocks.
        map_method(tool_name_map, "has", "toolNameMap?.has")?;
        let mapped = if is_nullish(tool_name_map) || !map_or_set_has(tool_name_map, &bn) {
            None
        } else {
            // `toolNameMap.get(block.name)` — Set has no .get → TypeError.
            map_method(tool_name_map, "get", "toolNameMap.get")?;
            map_get(tool_name_map, &bn).cloned()
        };
        if let Some(orig) = mapped {
            out.push(spread_override(block, "name", orig));
            continue;
        }
        if let Some(fallback) = strip_cloak_suffix_value(&bn) {
            out.push(spread_override(block, "name", value_from_units(fallback)));
        } else {
            out.push(block.clone());
        }
    }
    Ok(spread_override(body, "content", Value::Array(out)))
}

/// `decloakStreamChunk(chunk, toolNameMap)`
pub fn decloak_stream_chunk_value(chunk: &Value, tool_name_map: &Value) -> Result<Value, String> {
    // `!chunk || typeof chunk !== "object"` → return chunk.
    if !js_truthy(chunk) || js_typeof(chunk) != "object" {
        return Ok(passthrough());
    }
    let ctype = member_get_value(chunk, &u16s("type"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_values::js::string_units(&ctype).is_none_or(|u| u != u16s("content_block_start")) {
        return Ok(passthrough());
    }
    let block = member_get_value(chunk, &u16s("content_block"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let is_tool_use = member_get_value(&block, &u16s("type"))
        .and_then(js_values::js::string_units)
        .is_some_and(|u| u == u16s("tool_use"));
    let bname = member_get_value(&block, &u16s("name"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !is_tool_use || js_typeof(&bname) != "string" {
        return Ok(passthrough());
    }
    // `toolNameMap?.get(block.name) || stripCloakSuffix(block.name)` —
    // `||` keeps the raw mapped value when truthy.
    map_method(tool_name_map, "get", "toolNameMap?.get")?;
    let mapped = if is_nullish(tool_name_map) {
        None
    } else {
        map_get(tool_name_map, &bname).cloned()
    };
    let original_val = match mapped {
        Some(m) if js_truthy(&m) => m,
        _ => match strip_cloak_suffix_value(&bname) {
            Some(u) => value_from_units(u),
            None => return Ok(passthrough()),
        },
    };
    let new_block = spread_override(&block, "name", original_val);
    Ok(spread_override(chunk, "content_block", new_block))
}
