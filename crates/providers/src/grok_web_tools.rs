#![forbid(unsafe_code)]

use std::sync::LazyLock;

/// `/<tool(?:_call)?$|<tool_call[^>]*$/` — matches a trailing partial
/// `<tool`/`<tool_call` opener or an unterminated `<tool_call …` tag.
/// Pure-ASCII pattern: UTF-16-unit and UTF-8-scalar matching agree.
static RE_OPEN_MARKUP: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"<tool(?:_call)?$|<tool_call[^>]*$").unwrap());

/// JS `hasOpenToolCallMarkup(text)` → bool.
///
/// True while a `<tool_call>` block may still be streaming in: either the
/// regex above hits, or the text contains `<tool_call>` without a closing
/// `</tool_call>`.
pub fn has_open_tool_call_markup(text: &str) -> bool {
    if RE_OPEN_MARKUP.is_match(text) {
        return true;
    }
    text.contains("<tool_call>") && !text.contains("</tool_call>")
}

/// Exact JS `String.prototype.trim` whitespace set (ECMAScript
/// WhiteSpace + LineTerminator): tab..CR, space, NBSP, Ogham, en/em quad
/// … U+200A, line/paragraph separators, narrow NBSP, medium math space,
/// ideographic space, and BOM/ZWNBSP (U+FEFF). Deliberately excludes
/// U+0085 NEL, which Rust's `char::is_whitespace` would strip.
fn is_js_ws(c: char) -> bool {
    matches!(
        c as u32,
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

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_ws)
}

/// JS `stripClientToolManifest(text)` → string.
///
/// Removes the first `CLIENT_TOOLS: ` block injected by the JS-side
/// `buildClientToolManifest`: everything from the marker up to (but
/// not including) the next blank line `\n\n` — or end of text when no
/// blank line follows — is cut, then the result is `trim()`ed. Text
/// without the marker is returned trimmed.
///
/// JS truthiness: `""` is falsy and short-circuits to an empty result;
/// every non-empty `&str` is truthy, so `&str` needs no special case.
pub fn strip_client_tool_manifest(text: &str) -> String {
    const PREFIX: &str = "CLIENT_TOOLS: ";
    if let Some(start) = text.find(PREFIX) {
        let content_start = start + PREFIX.len();
        // Lazy `([\s\S]*?)(?=\n\n|$)`: cut at the first `\n\n` at/after
        // content_start, else at end of text.
        let cut = text[content_start..]
            .find("\n\n")
            .map(|i| content_start + i)
            .unwrap_or(text.len());
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..start]);
        out.push_str(&text[cut..]);
        js_trim(&out).to_string()
    } else {
        js_trim(text).to_string()
    }
}

// ---- ported engine section ----
use serde_json::{Map, Value};

// ---- wire markers / JS type predicates ----------------------------------------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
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
    match js_typeof(v) {
        "undefined" => false,
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v)
            .map(|n| n != 0.0 && !n.is_nan())
            .unwrap_or(false),
        "bigint" => marker(v, "$bigint")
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

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn units_str(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

// ---- member access -------------------------------------------------------------

/// `obj[key]` member read: plain objects + `$utf16obj` (non-ASCII keys) +
/// array index access (`arr["0"]`). Missing → None (JS `undefined`).
fn member_get<'a>(v: &'a Value, key_units: &[u16]) -> Option<&'a Value> {
    if let Value::Array(items) = v {
        if let Ok(idx) = units_str(key_units).parse::<usize>() {
            // JS array index: canonical numeric string within bounds.
            if idx < items.len() && canonical_index(key_units).is_some() {
                return items.get(idx);
            }
        }
        return None;
    }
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
    let key = units_str(key_units);
    v.as_object()?.get(&key)
}

fn member_get_str<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    member_get(v, &u16s(key))
}

/// `key in obj` — own property OR Object.prototype member (incl. `__proto__`).
fn js_in(obj: &Value, key_units: &[u16]) -> bool {
    if let Some(m) = member_get(obj, key_units) {
        let _ = m;
        return true;
    }
    const PROTO: &[&str] = &[
        "constructor",
        "__defineGetter__",
        "__defineSetter__",
        "hasOwnProperty",
        "__lookupGetter__",
        "__lookupSetter__",
        "isPrototypeOf",
        "propertyIsEnumerable",
        "toString",
        "valueOf",
        "toLocaleString",
        "__proto__",
    ];
    PROTO.iter().any(|n| u16s(n) == key_units)
}

/// JS `Object.keys(v)` — own enumerable STRING-keyed properties:
/// canonical array indices ascending, then other keys in insertion order.
/// Marker-aware: $map/$set/$date have no own enumerable keys; $bytes/$buffer
/// expose index keys; arrays expose indices; $utf16obj exposes its entries.
fn object_keys_ordered(v: &Value) -> Vec<(Vec<u16>, &Value)> {
    let mut pairs: Vec<(Vec<u16>, &Value)> = Vec::new();
    // Marker objects first — their wire shape is NOT the JS object's keys.
    if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = js_values::js::string_units(&arr[0])
            {
                pairs.push((u, &arr[1]));
            }
        }
    } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
        let m = marker(v, "$bytes").or_else(|| marker(v, "$buffer"));
        if let Some(arr) = m.and_then(|b| b.as_array()) {
            for (i, b) in arr.iter().enumerate() {
                pairs.push((u16s(&i.to_string()), b));
            }
        }
    } else if let Value::Array(items) = v {
        for (i, item) in items.iter().enumerate() {
            pairs.push((u16s(&i.to_string()), item));
        }
    } else if let Value::Object(o) = v {
        // Single-key wire markers → the JS value has no own enumerable
        // string keys (Map/Set/Date/primitives/functions).
        let is_marker = o.len() == 1
            && [
                "$map",
                "$set",
                "$date",
                "$num",
                "$bigint",
                "$undefined",
                "$aliasproto",
                "$regexp",
                "$randcall",
                "$protoobj",
                "$fnref",
            ]
            .iter()
            .any(|k| o.contains_key(*k));
        if !is_marker {
            for (k, val) in o {
                pairs.push((u16s(k), val));
            }
        }
    }
    let mut int_keys: Vec<(u64, Vec<u16>, &Value)> = Vec::new();
    let mut rest: Vec<(Vec<u16>, &Value)> = Vec::new();
    for (ku, val) in pairs {
        if let Some(idx) = canonical_index(&ku) {
            int_keys.push((idx, ku, val));
        } else {
            rest.push((ku, val));
        }
    }
    int_keys.sort_by_key(|(i, _, _)| *i);
    int_keys
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// Canonical array-index key: "0" or [1-9][0-9]* < 2^32-1.
fn canonical_index(key_units: &[u16]) -> Option<u64> {
    if key_units.is_empty() || key_units.len() > 10 {
        return None;
    }
    if !key_units
        .iter()
        .all(|u| (b'0' as u16..=b'9' as u16).contains(u))
    {
        return None;
    }
    if key_units.len() > 1 && key_units[0] == b'0' as u16 {
        return None;
    }
    let n: u64 = units_str(key_units).parse().ok()?;
    (n < u32::MAX as u64).then_some(n)
}

// ---- JS coercions ----------------------------------------------------------------

fn is_js_ws_value(u: u16) -> bool {
    matches!(u,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A
        | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF)
}

/// JS `String.prototype.trim` on units.
fn units_trim(units: &[u16]) -> &[u16] {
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

fn js_str_to_number(units: &[u16]) -> f64 {
    let t = units_trim(units);
    if t.is_empty() {
        return 0.0;
    }
    let s = units_str(t);
    if s == "Infinity" || s == "+Infinity" {
        return f64::INFINITY;
    }
    if s == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

fn js_to_number(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "number" => Ok(js_values::js::as_number(v).unwrap_or(f64::NAN)),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "string" => Ok(js_str_to_number(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "undefined" => Ok(f64::NAN),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "object" => {
            if v.is_null() {
                Ok(0.0)
            } else if let Some(u) = js_values::js::string_units(v) {
                Ok(js_str_to_number(&u))
            } else if marker(v, "$bigint").is_some() {
                Err("TypeError: Cannot convert a BigInt value to a number".into())
            } else {
                Ok(f64::NAN)
            }
        }
        _ => Ok(f64::NAN),
    }
}

/// OrdinaryToPrimitive(hint string) → ToString for plain wire objects.
fn to_primitive_units(v: &Value) -> Result<Vec<u16>, String> {
    if let Some(o) = v.as_object() {
        for key in ["toString", "valueOf"] {
            match o.get(key) {
                Some(_) => continue,
                None if key == "toString" => return Ok(u16s("[object Object]")),
                None => {}
            }
        }
    }
    Err("TypeError: Cannot convert object to primitive value".into())
}

/// JS ToString (template-literal / String() semantics) as UTF-16 units.
fn js_to_string_units(v: &Value) -> Result<Vec<u16>, String> {
    Ok(match js_typeof(v) {
        "string" => js_values::js::string_units(v).unwrap_or_default(),
        "number" => u16s(
            &js_values::js::as_number(v)
                .map(js_values::js::number_to_string)
                .unwrap_or_default(),
        ),
        "boolean" => u16s(if matches!(v, Value::Bool(true)) {
            "true"
        } else {
            "false"
        }),
        "undefined" => u16s("undefined"),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .encode_utf16()
            .collect(),
        "object" => {
            if v.is_null() {
                u16s("null")
            } else if marker(v, "$buffer").is_some() {
                let data = marker(v, "$buffer")
                    .and_then(|m| m.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number(x).unwrap_or(f64::NAN);
                                if n.is_finite() {
                                    n.trunc().rem_euclid(256.0) as u8
                                } else {
                                    0
                                }
                            })
                            .collect::<Vec<u8>>()
                    })
                    .unwrap_or_default();
                String::from_utf8_lossy(&data).encode_utf16().collect()
            } else if marker(v, "$bytes").is_some() {
                marker(v, "$bytes")
                    .and_then(|m| m.as_array())
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number(x).unwrap_or(f64::NAN);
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
                    .unwrap_or_default()
                    .encode_utf16()
                    .collect()
            } else if marker(v, "$date").is_some() {
                // "Invalid Date" exact; valid dates approximated as ISO
                // (Date.prototype.toString is tz-bound — see spec).
                if marker(v, "$date").and_then(|d| d.as_str()) == Some("Invalid") {
                    u16s("Invalid Date")
                } else {
                    marker(v, "$date")
                        .and_then(|d| d.as_str())
                        .unwrap_or_default()
                        .encode_utf16()
                        .collect()
                }
            } else if marker(v, "$map").is_some() {
                u16s("[object Map]")
            } else if marker(v, "$set").is_some() {
                u16s("[object Set]")
            } else if let Value::Array(items) = v {
                let mut out = Vec::new();
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(44);
                    }
                    if !(x.is_null() || is_undef(x)) {
                        out.extend(js_to_string_units(x)?);
                    }
                }
                out
            } else {
                to_primitive_units(v)?
            }
        }
        _ => Vec::new(),
    })
}

/// `String(x)` — same as template ToString for all wire values.
fn js_string(v: &Value) -> Result<Vec<u16>, String> {
    js_to_string_units(v)
}

// ---- JS lowercase -----------------------------------------------------------------

/// `String.prototype.toLowerCase` on units (lossy for lone surrogates —
/// they become U+FFFD, still non-word for every regex used here).
fn units_lower(units: &[u16]) -> Vec<u16> {
    units_str(units).to_lowercase().encode_utf16().collect()
}

// ---- regexes ---------------------------------------------------------------------

macro_rules! rx {
    ($p:literal) => {
        LazyLock::new(|| regex::Regex::new($p).expect("static regex"))
    };
}

static RE_WS_PLUS: LazyLock<regex::Regex> = rx!(
    r"[\t\n\x0B\f\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]+"
);
static RE_QUOTES: LazyLock<regex::Regex> = rx!(r#"["'`]"#);

// JS `\b` is ASCII-only → scoped `(?-u:\b)`; regex-dot → JS dot class.
static RE_META_INFRA: LazyLock<regex::Regex> = rx!(
    r"(?-u:\b)(mcp|mcpproxy|upstream|registry|oauth|cache key|token usage|handoff|context management|memory|memories|lsp|language server|plan file|server management|tool discovery)(?-u:\b)"
);
static RE_CTX_MEMORY: LazyLock<regex::Regex> = rx!(
    r"(?-u:\b)(ctx_|memory|memories|conversation history|session notes|project memories|context\.db)(?-u:\b)"
);
static RE_TERMINAL_NAME: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(bash|shell|terminal|run_command|execute_command|exec|command)(?-u:\b)");
static RE_TERMINAL_TEXT: LazyLock<regex::Regex> = rx!(
    r"(?:run|execute)[^\n\r\u2028\u2029]{0,24}(?-u:\b)(?:shell|bash|terminal|command)(?-u:\b)|(?-u:\b)(?:shell|bash|terminal)(?-u:\b)"
);
static RE_FILE_READ_POS: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(read|file|filesystem|open)(?-u:\b)");
static RE_FILE_READ_NEG: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(write|edit|patch|delete|remove|grep|search|bash|shell|command)(?-u:\b)");
static RE_URL_NAME: LazyLock<regex::Regex> = rx!(
    r"(?-u:\b)(webfetch|web\.fetch|fetch_url|url_fetch|read_url|browse_page|browsepage)(?-u:\b)"
);
static RE_URL_TEXT: LazyLock<regex::Regex> = rx!(
    r"(?:fetch|browse|read)[^\n\r\u2028\u2029]{0,32}(?-u:\b)(?:url|uri|web page|page content)(?-u:\b)|(?-u:\b)(?:url|uri|web page|page content)[^\n\r\u2028\u2029]{0,32}(?-u:\b)(?:fetch|browse|read)(?-u:\b)"
);
static RE_WEB_POS: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(web|internet|exa|browser|browse|serp)(?-u:\b)");
static RE_GLOB_GREP: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(glob|grep|search files?|file search|content search)(?-u:\b)");
static RE_EDIT_WRITE: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(edit|write|patch|modify|apply)(?-u:\b)");
static RE_TASK_AGENT: LazyLock<regex::Regex> =
    rx!(r"(?-u:\b)(task|agent|delegate|subagent)(?-u:\b)");
static RE_SCORE_BASH_TXT: LazyLock<regex::Regex> = rx!(r"bash|shell|terminal|command|execute|run");
static RE_SCORE_BASH_NEG: LazyLock<regex::Regex> =
    rx!(r"read|search|grep|web|http|browser|context|note|memory");
static RE_SCORE_READ_POS: LazyLock<regex::Regex> =
    rx!(r"read[^\n\r\u2028\u2029]*file|file[^\n\r\u2028\u2029]*read|filesystem");
static RE_SCORE_READ_NEG: LazyLock<regex::Regex> =
    rx!(r"write|edit|delete|remove|bash|shell|command");
static RE_SCORE_URL_NAME: LazyLock<regex::Regex> =
    rx!(r"webfetch|web_fetch|fetch|browse|browse_page|read_url|url_fetch|page");
static RE_SCORE_URL_TXT: LazyLock<regex::Regex> = rx!(
    r"fetch|browse|url|web page|page content|extract[^\n\r\u2028\u2029]*url|read[^\n\r\u2028\u2029]*url"
);
static RE_SCORE_SEARCH_NAME: LazyLock<regex::Regex> = rx!(r"websearch|web_search|search");
static RE_SCORE_SEARCH_TXT: LazyLock<regex::Regex> =
    rx!(r"web[^\n\r\u2028\u2029]*search|search[^\n\r\u2028\u2029]*web|internet|browse");
static RE_SCORE_FILE_NEG: LazyLock<regex::Regex> = rx!(r"file|bash|shell|command|write|edit");
static RE_OPEN_MARKUP_ENGINE: LazyLock<regex::Regex> = rx!(r"<tool(?:_call)?$|<tool_call[^>]*$");

fn rx_test(re: &LazyLock<regex::Regex>, haystack_units: &[u16]) -> bool {
    let s = units_str(haystack_units);
    re.is_match(&s)
}

// ---- normalizeLike ---------------------------------------------------------------

/// `/\s+/g → " "`, strip `["'`]`, `.toLowerCase()` — string inputs only;
/// non-strings pass through (callers ToString them in templates).
fn normalize_like(v: &Value) -> Value {
    if js_typeof(v) != "string" {
        return v.clone();
    }
    let units = js_values::js::string_units(v).unwrap_or_default();
    let s = units_str(&units);
    let s = RE_WS_PLUS.replace_all(&s, " ");
    let s = RE_QUOTES.replace_all(&s, "");
    js_values::js::utf16_string(&s.to_lowercase().encode_utf16().collect::<Vec<u16>>())
}

// ---- JSON.parse ------------------------------------------------------------------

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
            self.parse_string_units().map(value_from_units)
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

/// `JSON.parse(str)` on UTF-16 units → Value, or `Err(())` on SyntaxError.
fn js_json_parse(units: &[u16]) -> Result<Value, ()> {
    let mut p = JsonParser { units, pos: 0 };
    let v = p.parse_value(0)?;
    p.ws();
    if p.pos != units.len() {
        return Err(());
    }
    Ok(v)
}

/// `JSON.parse(x)` where x is the JS-level argument: non-string → ToString
/// first? NO — JSON.parse coerces via ToString: number 5 → "5" → 5;
/// object → "[object Object]" → SyntaxError; undefined → SyntaxError
/// "Unexpected token 'u'". Returns Ok(parsed) or Err(()) on any failure —
/// callers treat all failures identically (try/catch → fallback).
fn json_parse_arg(v: &Value) -> Result<Value, ()> {
    let units = js_to_string_units(v).map_err(|_| ())?;
    js_json_parse(&units)
}

// ---- JSON.stringify ---------------------------------------------------------------

/// JS string quoting over UTF-16 units: escapes `"` `\` and C0 controls
/// (short escapes + \u00XX), lone surrogates as \uXXXX, everything else raw.
fn quote_units(units: &[u16], out: &mut String) {
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0A => out.push_str("\\n"),
            0x0C => out.push_str("\\f"),
            0x0D => out.push_str("\\r"),
            0x00..=0x1F => out.push_str(&format!("\\u{:04x}", u)),
            0xD800..=0xDBFF => {
                if i + 1 < units.len() && (0xDC00..=0xDFFF).contains(&units[i + 1]) {
                    let cp =
                        0x10000 + (((u as u32 - 0xD800) << 10) | (units[i + 1] as u32 - 0xDC00));
                    out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                    i += 1;
                } else {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            0xDC00..=0xDFFF => out.push_str(&format!("\\u{:04x}", u)),
            _ => {
                if let Ok(s) = String::from_utf16(&units[i..i + 1]) {
                    out.push_str(&s);
                }
            }
        }
        i += 1;
    }
    out.push('"');
}

fn quote_value_string(v: &Value, out: &mut String) {
    let units = js_values::js::string_units(v).unwrap_or_default();
    quote_units(&units, out);
}

/// `JSON.stringify(v)` → Result<Option<String>>: None = JS `undefined`
/// (top-level undefined/function). Integer-index keys serialize first.
fn write_json(v: &Value, out: &mut String) -> Result<(), String> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(_) => quote_value_string(v, out),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                out.push_str(&js_values::js::number_to_string(f));
            } else {
                out.push_str("null");
            }
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if is_undef(item) {
                    out.push_str("null");
                } else {
                    write_json(item, out)?;
                }
            }
            out.push(']');
        }
        Value::Object(_) => {
            if let Some(b) = marker(v, "$bigint") {
                let _ = b;
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if marker(v, "$date").is_some() {
                if marker(v, "$date").and_then(|d| d.as_str()) == Some("Invalid") {
                    out.push_str("null");
                } else {
                    out.push_str(
                        &serde_json::to_string(
                            marker(v, "$date").and_then(|d| d.as_str()).unwrap_or(""),
                        )
                        .unwrap_or_default(),
                    );
                }
                return Ok(());
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                out.push_str("{}");
                return Ok(());
            }
            if marker(v, "$bytes").is_some() {
                // Uint8Array → {"0":b,...} index-keyed object.
                let arr = marker(v, "$bytes")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                out.push('{');
                for (i, b) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{i}\":"));
                    write_json(b, out)?;
                }
                out.push('}');
                return Ok(());
            }
            if marker(v, "$buffer").is_some() {
                // Buffer.prototype.toJSON → {"type":"Buffer","data":[...]}.
                let arr = marker(v, "$buffer")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                out.push_str("{\"type\":\"Buffer\",\"data\":[");
                for (i, b) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json(b, out)?;
                }
                out.push_str("]}");
                return Ok(());
            }
            if let Some(n) = js_values::js::as_number(v) {
                if n.is_finite() {
                    out.push_str(&js_values::js::number_to_string(n));
                } else {
                    out.push_str("null");
                }
                return Ok(());
            }
            if js_values::js::string_units(v).is_some() {
                quote_value_string(v, out);
                return Ok(());
            }
            // Plain object (or $utf16obj): integer-index keys first.
            let entries = object_keys_ordered(v);
            out.push('{');
            let mut first = true;
            for (ku, val) in entries {
                if is_undef(val) {
                    continue;
                }
                // Re-check undefined-ness for stringify: functions can't
                // appear; $undefined marker drops the key entirely.
                if marker(val, "$undefined").is_some() {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                quote_units(&ku, out);
                out.push(':');
                write_json(val, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `JSON.stringify(v)` → Ok(Some(text)) / Ok(None) for JS `undefined`.
fn js_json_stringify(v: &Value) -> Result<Option<String>, String> {
    if is_undef(v) {
        return Ok(None);
    }
    let mut out = String::new();
    write_json(v, &mut out)?;
    Ok(Some(out))
}

/// `JSON.stringify(v)` for template/`+` concatenation sites — JS would embed
/// `undefined` as the literal text "undefined"? NO: `${JSON.stringify(x)}`
/// of undefined → "undefined". Our sites always pass defined values; still,
/// map None → "undefined" units for safety.
fn stringify_units(v: &Value) -> Result<Vec<u16>, String> {
    match js_json_stringify(v)? {
        Some(s) => Ok(u16s(&s)),
        None => Ok(u16s("undefined")),
    }
}

// ---- registry (wire form of buildToolRegistry's return) -------------------------

fn reg_member<'a>(reg: &'a Value, key: &str) -> Option<&'a Value> {
    member_get_str(reg, key)
}

/// `registry.toolsByName` member or the JS TypeError for a nullish receiver.
fn tools_obj<'a>(reg: &'a Value, method: &str) -> Result<&'a Value, String> {
    match reg_member(reg, "toolsByName") {
        Some(v) if !is_nullish(v) => Ok(v),
        _ => Err(format!(
            "TypeError: Cannot read properties of {} (reading '{method}')",
            if reg_member(reg, "toolsByName").is_none() {
                "undefined"
            } else {
                match reg_member(reg, "toolsByName") {
                    Some(Value::Null) => "null",
                    _ => "undefined",
                }
            }
        )),
    }
}

/// `[...toolsByName.values()]` — $map entries' values / $set members.
fn tools_values(reg: &Value) -> Result<Vec<&Value>, String> {
    let t = tools_obj(reg, "values")?;
    if let Some(entries) = marker(t, "$map").and_then(|m| m.as_array()) {
        return Ok(entries
            .iter()
            .filter_map(|p| p.as_array().and_then(|a| a.get(1)))
            .collect());
    }
    if let Some(members) = marker(t, "$set").and_then(|m| m.as_array()) {
        return Ok(members.iter().collect());
    }
    // %TypedArray%.prototype.values() iterates the elements.
    if let Some(arr) = marker(t, "$bytes")
        .or_else(|| marker(t, "$buffer"))
        .and_then(|b| b.as_array())
    {
        return Ok(arr.iter().collect());
    }
    // Array.prototype.values() iterates elements.
    if let Value::Array(items) = t {
        return Ok(items.iter().collect());
    }
    Err("TypeError: registry.toolsByName.values is not a function or its return value is not iterable".into())
}

/// `toolsByName.get(name)` — $map only.
fn tools_get<'a>(reg: &'a Value, name_units: &[u16]) -> Result<Option<&'a Value>, String> {
    let t = tools_obj(reg, "get")?;
    if let Some(entries) = marker(t, "$map").and_then(|m| m.as_array()) {
        let key = js_values::js::utf16_string(name_units);
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && svz_units_eq(&arr[0], name_units)
            {
                return Ok(Some(&arr[1]));
            }
        }
        let _ = key;
        return Ok(None);
    }
    Err("TypeError: registry.toolsByName.get is not a function".into())
}

/// `toolsByName.has(name)` — $map keys / $set members.
fn tools_has(reg: &Value, name_units: &[u16]) -> Result<bool, String> {
    let t = tools_obj(reg, "has")?;
    if let Some(entries) = marker(t, "$map").and_then(|m| m.as_array()) {
        return Ok(entries.iter().any(|p| {
            p.as_array()
                .is_some_and(|a| a.len() == 2 && svz_units_eq(&a[0], name_units))
        }));
    }
    if let Some(members) = marker(t, "$set").and_then(|m| m.as_array()) {
        return Ok(members.iter().any(|m| svz_units_eq(m, name_units)));
    }
    Err("TypeError: registry.toolsByName.has is not a function".into())
}

/// SameValueZero between a wire key and a string (units).
fn svz_units_eq(key: &Value, units: &[u16]) -> bool {
    match js_typeof(key) {
        "string" => js_values::js::string_units(key).unwrap_or_default() == units,
        "number" => {
            // String(key) === units? JS Map key equality is SameValueZero —
            // a string never equals a number, so only string keys match.
            let _ = key;
            false
        }
        _ => false,
    }
}

/// `executedToolKeys.has(key)` — $set members / $map keys (strings).
fn executed_has(reg: &Value, key_units: &[u16]) -> Result<bool, String> {
    let set = match reg_member(reg, "executedToolKeys") {
        Some(v) if !is_nullish(v) => v,
        _ => return Err("TypeError: Cannot read properties of undefined (reading 'has')".into()),
    };
    if let Some(members) = marker(set, "$set").and_then(|m| m.as_array()) {
        return Ok(members.iter().any(|m| svz_units_eq(m, key_units)));
    }
    if let Some(entries) = marker(set, "$map").and_then(|m| m.as_array()) {
        return Ok(entries.iter().any(|p| {
            p.as_array()
                .is_some_and(|a| a.len() == 2 && svz_units_eq(&a[0], key_units))
        }));
    }
    Err("TypeError: registry.executedToolKeys.has is not a function".into())
}

// ---- small JS helpers ------------------------------------------------------------

fn undef() -> Value {
    js_values::js::undefined()
}

fn str_val(units: Vec<u16>) -> Value {
    js_values::js::utf16_string(&units)
}

/// `x || ""` for member reads used in `String(msg?.role || "")`.
fn member_or_empty<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    member_get_str(v, key)
}

/// `String(x || "")`-style role read → units.
fn role_string(msg: &Value, fallback: &str) -> Result<Vec<u16>, String> {
    let v = member_or_empty(msg, "role");
    match v {
        Some(x) if js_truthy(x) => js_string(x),
        _ => Ok(u16s(fallback)),
    }
}

/// `[...].join(sep)` over arbitrary elements: ToString each, null/undefined→"".
fn join_units(items: &[Value], sep: &[u16]) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    for (i, x) in items.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(sep);
        }
        if !(x.is_null() || is_undef(x)) {
            out.extend(js_to_string_units(x)?);
        }
    }
    Ok(out)
}

/// Object.keys over a `properties`/`args`-style value → ordered key units.
fn keys_of(v: &Value) -> Vec<Vec<u16>> {
    object_keys_ordered(v).into_iter().map(|(k, _)| k).collect()
}

/// member read that returns owned Value for mutation contexts.
fn member_owned(v: &Value, key_units: &[u16]) -> Value {
    member_get(v, key_units).cloned().unwrap_or_else(undef)
}

// ---- tool classifiers -------------------------------------------------------------

fn tool_name_units(tool: &Value) -> Result<Vec<u16>, String> {
    // `tool.name.toLowerCase()` — throws for missing/non-string name.
    match member_get_str(tool, "name") {
        Some(v) if js_values::js::string_units(v).is_some() => {
            Ok(units_lower(&js_values::js::string_units(v).unwrap()))
        }
        Some(Value::Null) => {
            Err("TypeError: Cannot read properties of null (reading 'toLowerCase')".into())
        }
        Some(_) => Err("TypeError: tool.name.toLowerCase is not a function".into()),
        None => {
            Err("TypeError: Cannot read properties of undefined (reading 'toLowerCase')".into())
        }
    }
}

/// `${tool.name} ${tool.description || ""}`.toLowerCase()
fn tool_text(tool: &Value) -> Result<Vec<u16>, String> {
    let name = member_owned(tool, &u16s("name"));
    let desc = member_owned(tool, &u16s("description"));
    let desc_s = if js_truthy(&desc) {
        js_string(&desc)?
    } else {
        Vec::new()
    };
    let name_s = js_string(&name)?;
    let mut out = name_s;
    out.push(0x20);
    out.extend(desc_s);
    Ok(units_lower(&out))
}

fn schema_properties(parameters: &Value) -> Value {
    // `parameters && typeof === "object" ? parameters.properties : null`
    // then `props && typeof props === "object" ? props : {}`.
    let inner = if !is_nullish(parameters) && js_typeof(parameters) == "object" {
        member_owned(parameters, &u16s("properties"))
    } else {
        undef()
    };
    if js_truthy(&inner) && js_typeof(&inner) == "object" {
        inner
    } else {
        // `{}` empty object
        Value::Object(Map::new())
    }
}

fn schema_required(parameters: &Value) -> Vec<Value> {
    if !is_nullish(parameters)
        && js_typeof(parameters) == "object"
        && let Some(r) = member_get_str(parameters, "required")
        && let Value::Array(items) = r
    {
        return items.clone();
    }
    Vec::new()
}

fn has_any_property(tool: &Value, names: &[&str]) -> Result<bool, String> {
    let props = schema_properties(&member_owned(tool, &u16s("parameters")));
    let lower: Vec<Vec<u16>> = keys_of(&props).iter().map(|k| units_lower(k)).collect();
    Ok(names.iter().any(|n| {
        let nl = units_lower(&u16s(n));
        lower.contains(&nl)
    }))
}

fn is_meta_or_infrastructure_tool(tool: &Value) -> Result<bool, String> {
    let t = tool_text(tool)?;
    Ok(rx_test(&RE_META_INFRA, &t))
}

fn is_context_memory_tool(tool: &Value) -> Result<bool, String> {
    let t = tool_text(tool)?;
    Ok(rx_test(&RE_CTX_MEMORY, &t))
}

fn is_terminal_tool(tool: &Value) -> Result<bool, String> {
    if is_meta_or_infrastructure_tool(tool)? {
        return Ok(false);
    }
    let text = tool_text(tool)?;
    let name = tool_name_units(tool)?;
    let explicit_name = rx_test(&RE_TERMINAL_NAME, &name);
    let explicit_text = rx_test(&RE_TERMINAL_TEXT, &text);
    Ok(explicit_name || (has_any_property(tool, &["command", "cmd", "shell"])? && explicit_text))
}

fn is_file_read_tool(tool: &Value) -> Result<bool, String> {
    let text = tool_text(tool)?;
    Ok(has_any_property(tool, &["filePath", "file_path", "path"])?
        && rx_test(&RE_FILE_READ_POS, &text)
        && !rx_test(&RE_FILE_READ_NEG, &text))
}

fn is_url_fetch_tool(tool: &Value) -> Result<bool, String> {
    let text = tool_text(tool)?;
    let name = tool_name_units(tool)?;
    let explicit_name = rx_test(&RE_URL_NAME, &name);
    let explicit_url_text = rx_test(&RE_URL_TEXT, &text);
    Ok(explicit_name
        || (!is_meta_or_infrastructure_tool(tool)?
            && has_any_property(tool, &["url", "uri"])?
            && explicit_url_text))
}

fn is_web_search_tool(tool: &Value) -> Result<bool, String> {
    let text = tool_text(tool)?;
    Ok(has_any_property(tool, &["query", "search"])?
        && rx_test(&RE_WEB_POS, &text)
        && !is_meta_or_infrastructure_tool(tool)?
        && !is_context_memory_tool(tool)?)
}

fn base_tool_order_score(tool: &Value) -> Result<i64, String> {
    let text = tool_text(tool)?;
    let score = if is_url_fetch_tool(tool)? {
        90
    } else if is_web_search_tool(tool)? {
        85
    } else if is_file_read_tool(tool)? {
        75
    } else if is_terminal_tool(tool)? {
        70
    } else if rx_test(&RE_GLOB_GREP, &text) {
        60
    } else if rx_test(&RE_EDIT_WRITE, &text) {
        50
    } else if rx_test(&RE_TASK_AGENT, &text) {
        40
    } else if is_context_memory_tool(tool)? {
        20
    } else if is_meta_or_infrastructure_tool(tool)? {
        10
    } else {
        30
    };
    Ok(score)
}

// ---- message sequence access ------------------------------------------------------

/// JS `ToLength` on a `.length` value.
fn to_length(v: &Value) -> f64 {
    let n = js_to_number(v).unwrap_or(f64::NAN);
    if n.is_nan() || n <= 0.0 {
        0.0
    } else {
        n.min(9_007_199_254_740_991.0).floor()
    }
}

/// `.length` as a JS value (array/string/typed → number; object → member).
fn length_value(v: &Value) -> Value {
    match v {
        Value::Array(a) => js_values::js::number(a.len() as f64),
        _ => {
            if let Some(u) = js_values::js::string_units(v) {
                js_values::js::number(u.len() as f64)
            } else if let Some(arr) = marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(|b| b.as_array())
            {
                js_values::js::number(arr.len() as f64)
            } else if let Some(m) = member_get_str(v, "length") {
                m.clone()
            } else {
                undef()
            }
        }
    }
}

/// Element access `seq[i]` for array/string/object.
fn seq_get(seq: &Value, i: usize) -> Option<Value> {
    match seq {
        Value::Array(a) => a.get(i).cloned(),
        _ => {
            if let Some(u) = js_values::js::string_units(seq) {
                u.get(i).map(|&c| str_val(vec![c]))
            } else {
                member_get(seq, &u16s(&i.to_string())).cloned()
            }
        }
    }
}

fn seq_len(seq: &Value) -> f64 {
    to_length(&length_value(seq))
}

// ---- core helpers ------------------------------------------------------------------

/// `extractTextContent(msg)` → units.
fn extract_text_content(msg: &Value) -> Result<Vec<u16>, String> {
    let content = member_or_empty(msg, "content");
    match content {
        Some(c) if js_typeof(c) == "string" => {
            Ok(js_values::js::string_units(c).unwrap_or_default())
        }
        Some(c) if matches!(c, Value::Array(_)) => {
            let items = c.as_array().unwrap();
            let mut kept: Vec<Value> = Vec::new();
            for part in items {
                if js_typeof(part) == "string" {
                    kept.push(part.clone());
                } else {
                    // `part?.text ?? ""`
                    let t = member_or_empty(part, "text");
                    kept.push(match t {
                        Some(x) if !is_nullish(x) => x.clone(),
                        _ => str_val(Vec::new()),
                    });
                }
            }
            // `.filter(Boolean)` then `.join("\n")`
            let kept: Vec<Value> = kept.into_iter().filter(js_truthy).collect();
            join_units(&kept, &u16s("\n"))
        }
        _ => Ok(Vec::new()),
    }
}

/// `getLastUserText(messages)` over an array Value.
fn last_user_text_idx(messages: &[Value]) -> Option<usize> {
    for i in (0..messages.len()).rev() {
        if let Ok(r) = role_string(&messages[i], "")
            && r == u16s("user")
        {
            return Some(i);
        }
    }
    None
}

fn get_last_user_text(messages: &[Value]) -> Result<Vec<u16>, String> {
    match last_user_text_idx(messages) {
        Some(i) => extract_text_content(&messages[i]),
        None => Ok(Vec::new()),
    }
}

/// `semanticToolKey(name, args)` → units.
fn semantic_tool_key(name: &Value, args: &Value) -> Result<Vec<u16>, String> {
    let record = if js_truthy(args) && js_typeof(args) == "object" {
        args.clone()
    } else {
        Value::Object(Map::new())
    };
    let mut keys = keys_of(&record);
    keys.sort();
    let mut parts: Vec<Vec<u16>> = Vec::new();
    for k in keys {
        let v = member_get(&record, &k).cloned().unwrap_or_else(undef);
        let nv = normalize_like(&v);
        let ns = js_to_string_units(&nv)?;
        let mut p = k;
        p.push(b'=' as u16);
        p.extend(ns);
        parts.push(p);
    }
    let joined = join_units(
        &parts.iter().map(|p| str_val(p.clone())).collect::<Vec<_>>(),
        &u16s(","),
    )?;
    let mut out = js_to_string_units(name)?;
    out.push(b'(' as u16);
    out.extend(joined);
    out.push(b')' as u16);
    Ok(out)
}

/// `summarizeCompletedToolCall(name, args)` → units.
fn summarize_completed_tool_call(name: &Value, args: &Value) -> Result<Vec<u16>, String> {
    let record = if js_truthy(args) && js_typeof(args) == "object" {
        args.clone()
    } else {
        Value::Object(Map::new())
    };
    let mut keys = keys_of(&record);
    keys.sort();
    let mut briefs: Vec<Vec<u16>> = Vec::new();
    for k in keys {
        let v = member_get(&record, &k).cloned().unwrap_or_else(undef);
        // `String(record[key]).slice(0, 60)`
        let s = js_string(&v)?;
        briefs.push(s.into_iter().take(60).collect());
    }
    let joined = join_units(
        &briefs
            .iter()
            .map(|p| str_val(p.clone()))
            .collect::<Vec<_>>(),
        &u16s(", "),
    )?;
    let mut out = js_to_string_units(name)?;
    out.push(b'(' as u16);
    out.extend(joined);
    out.push(b')' as u16);
    Ok(out)
}

/// `getExecutedToolState(messages)` → `{keys:$set, summaries:[...]}`.
fn get_executed_tool_state(messages: &[Value]) -> Result<Value, String> {
    let mut keys: Vec<Value> = Vec::new();
    let mut summaries: Vec<Value> = Vec::new();
    for msg in messages {
        let role = role_string(msg, "")?;
        if role != u16s("assistant") {
            continue;
        }
        let tool_calls = match member_or_empty(msg, "tool_calls") {
            Some(Value::Array(a)) => a.clone(),
            _ => continue,
        };
        for call in &tool_calls {
            // `call?.function || {}`
            let fn_v = match member_or_empty(call, "function") {
                Some(f) if js_truthy(f) => f.clone(),
                _ => Value::Object(Map::new()),
            };
            // `fn.name || ""` / `fn.name || "tool"`
            let name_raw = member_or_empty(&fn_v, "name")
                .cloned()
                .unwrap_or_else(undef);
            let name_key = if js_truthy(&name_raw) {
                name_raw.clone()
            } else {
                str_val(Vec::new())
            };
            let name_sum = if js_truthy(&name_raw) {
                name_raw.clone()
            } else {
                str_val(u16s("tool"))
            };
            // `JSON.parse(fn.arguments || "{}")`
            let args_raw = member_or_empty(&fn_v, "arguments")
                .cloned()
                .unwrap_or_else(undef);
            let args = {
                let src = if js_truthy(&args_raw) {
                    args_raw
                } else {
                    str_val(u16s("{}"))
                };
                match json_parse_arg(&src) {
                    Ok(v) => v,
                    Err(()) => Value::Object(Map::new()),
                }
            };
            let key = semantic_tool_key(&name_key, &args)?;
            let key_str = str_val(key);
            if !keys.iter().any(|k| k == &key_str) {
                keys.push(key_str);
            }
            let summary = summarize_completed_tool_call(&name_sum, &args)?;
            summaries.push(str_val(summary));
        }
    }
    let mut set = Map::new();
    set.insert("$set".into(), Value::Array(keys));
    let mut out = Map::new();
    out.insert("keys".into(), Value::Object(set));
    out.insert("summaries".into(), Value::Array(summaries));
    Ok(Value::Object(out))
}

static RE_URL_SCHEME: LazyLock<regex::Regex> = rx!(r"(?-u)https?://");

/// `forcedToolChoiceName(toolChoice)` → Option<units>.
fn forced_tool_choice_name(tool_choice: &Value) -> Result<Option<Vec<u16>>, String> {
    if js_truthy(tool_choice) && js_typeof(tool_choice) == "object" {
        let f = member_or_empty(tool_choice, "function");
        if let Some(fv) = f
            && let Some(n) = member_or_empty(fv, "name")
            && js_values::js::string_units(n).is_some()
        {
            return Ok(Some(js_values::js::string_units(n).unwrap()));
        }
    }
    Ok(None)
}

/// `formatToolArgsSummary(parameters)` → units.
fn format_tool_args_summary(parameters: &Value) -> Result<Vec<u16>, String> {
    let props = schema_properties(parameters);
    let prop_names = keys_of(&props);
    let required = schema_required(parameters);
    let mut segments: Vec<Vec<u16>> = Vec::new();
    if !prop_names.is_empty() {
        // `propNames.join(",")` — keys are strings
        let joined = join_units(
            &prop_names
                .iter()
                .map(|k| str_val(k.clone()))
                .collect::<Vec<_>>(),
            &u16s(","),
        )?;
        let mut s = u16s("args=");
        s.extend(joined);
        segments.push(s);
    }
    if !required.is_empty() {
        let joined = join_units(&required, &u16s(","))?;
        let mut s = u16s("required=");
        s.extend(joined);
        segments.push(s);
    }
    if segments.is_empty() {
        return Ok(Vec::new());
    }
    let joined = join_units(
        &segments
            .iter()
            .map(|s| str_val(s.clone()))
            .collect::<Vec<_>>(),
        &u16s("; "),
    )?;
    let mut out = u16s(" (");
    out.extend(joined);
    out.push(b')' as u16);
    Ok(out)
}

// ---- registry construction ---------------------------------------------------------

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// `buildToolRegistry(body)` → registry object Value.
pub fn build_tool_registry(body: &Value) -> Result<Value, String> {
    let tools_arr: Vec<Value> = match member_or_empty(body, "tools") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let messages: Vec<Value> = match member_or_empty(body, "messages") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let tool_choice = match member_or_empty(body, "tool_choice") {
        Some(v) if !is_nullish(v) => v.clone(),
        _ => str_val(u16s("auto")),
    };
    let executed = get_executed_tool_state(&messages)?;
    let last_user = get_last_user_text(&messages)?;

    // `toolChoice === "none"`
    let is_none = js_values::js::string_units(&tool_choice)
        .map(|u| u == u16s("none"))
        .unwrap_or(false);
    if is_none {
        return Ok(registry_value(false, Vec::new(), last_user, executed));
    }

    // functionTools map
    let mut function_tools: Vec<Value> = Vec::new();
    for tool in &tools_arr {
        let t = member_or_empty(tool, "type");
        let is_function = js_values::js::string_units(t.unwrap_or(&undef()))
            .map(|u| u == u16s("function"))
            .unwrap_or(false);
        if !is_function {
            continue;
        }
        let fn_v = member_or_empty(tool, "function");
        let fn_obj = match fn_v {
            Some(f) if !is_nullish(f) && js_typeof(f) == "object" => f.clone(),
            _ => continue,
        };
        let name_v = member_or_empty(&fn_obj, "name");
        let name_units = match name_v {
            Some(n) if js_values::js::string_units(n).is_some() => {
                units_trim(&js_values::js::string_units(n).unwrap()).to_vec()
            }
            _ => continue,
        };
        if name_units.is_empty() {
            continue;
        }
        // `{name, ...(desc? {description}:{}) , parameters: fn.parameters || default}`
        let mut obj = Map::new();
        obj.insert("name".into(), str_val(name_units));
        if let Some(d) = member_or_empty(&fn_obj, "description")
            && js_values::js::string_units(d).is_some()
        {
            obj.insert("description".into(), d.clone());
        }
        let params = member_or_empty(&fn_obj, "parameters");
        let params_v = match params {
            Some(p) if js_truthy(p) => p.clone(),
            _ => {
                let mut o = Map::new();
                o.insert("type".into(), str_val(u16s("object")));
                o.insert("properties".into(), empty_object());
                Value::Object(o)
            }
        };
        obj.insert("parameters".into(), params_v);
        function_tools.push(Value::Object(obj));
    }

    // `forced ? filter : functionTools` — "" is falsy → no filter.
    let forced = forced_tool_choice_name(&tool_choice)?.filter(|n| !n.is_empty());
    let visible: Vec<Value> = match &forced {
        Some(f) => function_tools
            .into_iter()
            .filter(|t| {
                member_get_str(t, "name")
                    .and_then(js_values::js::string_units)
                    .map(|u| Some(u) == Some(f.clone()))
                    .unwrap_or(false)
            })
            .collect(),
        None => function_tools,
    };

    // `new Map(visible.map(t => [t.name, t]))` — last wins, first position.
    let mut map_entries: Vec<Value> = Vec::new();
    for t in &visible {
        let name = member_get_str(t, "name").cloned().unwrap_or_else(undef);
        if let Some(nu) = js_values::js::string_units(&name) {
            let key = str_val(nu);
            if let Some(pos) = map_entries.iter().position(|p| {
                p.as_array()
                    .and_then(|a| a.first())
                    .map(|k| k == &key)
                    .unwrap_or(false)
            }) {
                map_entries[pos] = Value::Array(vec![key, t.clone()]);
            } else {
                map_entries.push(Value::Array(vec![key, t.clone()]));
            }
        }
    }
    Ok(registry_value(
        !visible.is_empty(),
        map_entries,
        last_user,
        executed,
    ))
}

fn registry_value(
    enabled: bool,
    map_entries: Vec<Value>,
    last_user_text: Vec<u16>,
    executed: Value,
) -> Value {
    let mut tools_map = Map::new();
    tools_map.insert("$map".into(), Value::Array(map_entries));
    let mut out = Map::new();
    out.insert("enabled".into(), Value::Bool(enabled));
    out.insert("toolsByName".into(), Value::Object(tools_map));
    out.insert("lastUserText".into(), str_val(last_user_text));
    // executed = {keys:$set, summaries:[...]} → flatten into registry fields
    if let Value::Object(e) = executed {
        if let Some(k) = e.get("keys") {
            out.insert("executedToolKeys".into(), k.clone());
        }
        if let Some(s) = e.get("summaries") {
            out.insert("completedToolCalls".into(), s.clone());
        }
    }
    Value::Object(out)
}

/// `registry.enabled` truthiness — nullish registry throws (JS property read).
fn registry_enabled(reg: &Value) -> Result<bool, String> {
    if reg.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'enabled')".into());
    }
    if is_undef(reg) {
        return Err("TypeError: Cannot read properties of undefined (reading 'enabled')".into());
    }
    Ok(member_or_empty(reg, "enabled")
        .map(js_truthy)
        .unwrap_or(false))
}

/// `[...registry.toolsByName.values()]` in insertion order.
fn registry_tool_values(reg: &Value) -> Result<Vec<Value>, String> {
    tools_values(reg).map(|vs| vs.into_iter().cloned().collect())
}

/// orderedTools → Vec<tool> sorted score desc, index asc.
fn ordered_tools(reg: &Value) -> Result<Vec<Value>, String> {
    let vals = registry_tool_values(reg)?;
    let mut scored: Vec<(usize, i64, Value)> = Vec::new();
    for (i, t) in vals.into_iter().enumerate() {
        scored.push((i, base_tool_order_score(&t)?, t));
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(scored.into_iter().map(|(_, _, t)| t).collect())
}

/// `registry.completedToolCalls.map(s => `- ${s}`)` spread result — the
/// POST-map line items. Arrays map to "- <ToString>" strings; typed arrays
/// coerce each "- N" result through ToNumber → NaN → 0.
fn completed_tool_calls(reg: &Value) -> Result<Vec<Value>, String> {
    let cc = match reg_member(reg, "completedToolCalls") {
        Some(v) if !is_nullish(v) => v.clone(),
        _ => {
            return Err("TypeError: Cannot read properties of undefined (reading 'length')".into());
        }
    };
    let len_v = length_value(&cc);
    if !js_truthy(&len_v) {
        return Ok(Vec::new());
    }
    match &cc {
        Value::Array(a) => {
            let mut out = Vec::new();
            for s in a {
                let mut l = u16s("- ");
                l.extend(js_to_string_units(s)?);
                out.push(str_val(l));
            }
            Ok(out)
        }
        _ => {
            if let Some(arr) = marker(&cc, "$bytes")
                .or_else(|| marker(&cc, "$buffer"))
                .and_then(|b| b.as_array())
            {
                // TypedArray.prototype.map coerces "- <elem>" → NaN → 0.
                return Ok(arr.iter().map(|_| js_values::js::number(0.0)).collect());
            }
            Err("TypeError: registry.completedToolCalls.map is not a function or its return value is not iterable".into())
        }
    }
}

/// `buildClientToolManifest(registry, toolChoice)` → units.
pub fn build_client_tool_manifest(
    registry: &Value,
    tool_choice: &Value,
) -> Result<Vec<u16>, String> {
    if !registry_enabled(registry)? {
        return Ok(Vec::new());
    }
    let mut lines: Vec<Vec<u16>> = Vec::new();
    lines.push(u16s(
        "CLIENT_TOOLS: use this caller-runtime tool list as the tool interface for this request. To call one, respond only with <tool_call>{\"name\":\"exact_tool_name\",\"arguments\":{...}}</tool_call>. After tool results, answer normally.",
    ));
    // `tool_choice=${JSON.stringify(toolChoice ?? "auto")}`
    let tc = if is_nullish(tool_choice) {
        str_val(u16s("auto"))
    } else {
        tool_choice.clone()
    };
    let tc_json = stringify_units(&tc)?;
    let mut l = u16s("tool_choice=");
    l.extend(tc_json);
    lines.push(l);

    let completed = completed_tool_calls(registry)?;
    if !completed.is_empty() {
        lines.push(u16s("completed_tool_calls:"));
        for item in &completed {
            lines.push(js_to_string_units(item)?);
        }
        lines.push(u16s(
            "Do not repeat completed tool calls unless a different result is required; use their tool results to answer.",
        ));
    }
    lines.push(u16s("tools (priority order for this request):"));
    let ordered = ordered_tools(registry)?;
    for (index, tool) in ordered.iter().enumerate() {
        let mut l = u16s(&(index + 1).to_string());
        l.push(b'.' as u16);
        l.push(b' ' as u16);
        l.extend(u16s("name: "));
        // `${tool.name}` — ToString (undefined → "undefined")
        let name_v = member_or_empty(tool, "name").cloned().unwrap_or_else(undef);
        l.extend(js_to_string_units(&name_v)?);
        // `${formatToolArgsSummary(tool.parameters)}`
        let params = member_or_empty(tool, "parameters")
            .cloned()
            .unwrap_or_else(undef);
        l.extend(format_tool_args_summary(&params)?);
        // `${tool.description ? `\n   description: ${tool.description}` : ""}`
        let desc = member_or_empty(tool, "description")
            .cloned()
            .unwrap_or_else(undef);
        if js_truthy(&desc) {
            l.extend(u16s("\n   description: "));
            l.extend(js_to_string_units(&desc)?);
        }
        lines.push(l);
    }
    join_units(
        &lines.iter().map(|l| str_val(l.clone())).collect::<Vec<_>>(),
        &u16s("\n"),
    )
}

/// `buildGrokMessage(messages, registry, toolChoice)` → units.
pub fn build_grok_message(
    messages: &Value,
    registry: &Value,
    tool_choice: &Value,
) -> Result<Vec<u16>, String> {
    // `const manifest = buildClientToolManifest(...)` runs FIRST — its
    // errors precede the `messages.length` TypeError.
    let manifest = build_client_tool_manifest(registry, tool_choice)?;
    // `messages.length` is evaluated before anything else — nullish throws.
    if messages.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".into());
    }
    if is_undef(messages) {
        return Err("TypeError: Cannot read properties of undefined (reading 'length')".into());
    }
    let mut parts: Vec<Vec<u16>> = Vec::new();

    // lastUserSourceIdx — scan seq backwards for role === "user"
    let mlen = seq_len(messages);
    let mut last_user_source_idx: i64 = -1;
    let mut i = mlen - 1.0;
    while i >= 0.0 {
        let idx = i as usize;
        if let Some(msg) = seq_get(messages, idx) {
            // backward scan uses `String(msg?.role || "")` — NOT "user" fallback
            if let Ok(r) = role_string(&msg, "")
                && r == u16s("user")
            {
                last_user_source_idx = idx as i64;
                break;
            }
        }
        i -= 1.0;
    }

    struct Extracted {
        role: Vec<u16>,
        text: Vec<u16>,
    }
    let mut extracted: Vec<Extracted> = Vec::new();
    let mut i = 0.0;
    while i < mlen {
        let idx = i as usize;
        let msg = seq_get(messages, idx).unwrap_or_else(undef);
        let mut role = role_string(&msg, "user")?;
        if role == u16s("developer") {
            role = u16s("system");
        }
        let mut content = extract_text_content(&msg)?;
        if role == u16s("tool") {
            if (idx as i64) < last_user_source_idx {
                i += 1.0;
                continue;
            }
            // `typeof msg.name === "string" ? msg.name : "unknown_tool"`
            let name_v = member_or_empty(&msg, "name").cloned().unwrap_or_else(undef);
            let tool_name = if js_values::js::string_units(&name_v).is_some() {
                js_values::js::string_units(&name_v).unwrap()
            } else {
                u16s("unknown_tool")
            };
            // `msg.tool_call_id || "unknown_call"`
            let tcid = member_or_empty(&msg, "tool_call_id")
                .cloned()
                .unwrap_or_else(undef);
            let tcid_s = if js_truthy(&tcid) {
                js_string(&tcid)?
            } else {
                u16s("unknown_call")
            };
            let mut c = u16s("CLIENT TOOL RESULT from caller runtime for ");
            c.extend(tool_name);
            c.extend(u16s(" ("));
            c.extend(tcid_s);
            c.extend(u16s(
                "). Use this result to answer; do not call the same tool again:\n",
            ));
            c.extend(content);
            content = c;
        } else if role == u16s("assistant")
            && let Some(Value::Array(calls_arr)) = member_or_empty(&msg, "tool_calls")
        {
            if (idx as i64) < last_user_source_idx {
                i += 1.0;
                continue;
            }
            // `msg.tool_calls.map(call => ({id: call.id, function: call.function}))`
            let mut mapped: Vec<Value> = Vec::new();
            for call in calls_arr {
                // `call.id` — null/undefined call → TypeError
                match call {
                    Value::Null => {
                        return Err(
                            "TypeError: Cannot read properties of null (reading 'id')".into()
                        );
                    }
                    v if is_undef(v) => {
                        return Err(
                            "TypeError: Cannot read properties of undefined (reading 'id')".into(),
                        );
                    }
                    cv => {
                        let id_v = member_or_empty(cv, "id").cloned().unwrap_or_else(undef);
                        let fn_v = member_or_empty(cv, "function")
                            .cloned()
                            .unwrap_or_else(undef);
                        let mut o = Map::new();
                        o.insert("id".into(), id_v);
                        o.insert("function".into(), fn_v);
                        mapped.push(Value::Object(o));
                    }
                }
            }
            let calls_json = stringify_units(&Value::Array(mapped))?;
            // `[content, `Previous assistant tool calls: ${...}`].filter(Boolean).join("\n")`
            let mut second = u16s("Previous assistant tool calls: ");
            second.extend(calls_json);
            let arr = vec![str_val(content), str_val(second)];
            let kept: Vec<Value> = arr.into_iter().filter(js_truthy).collect();
            content = join_units(&kept, &u16s("\n"))?;
        }
        if units_trim(&content).is_empty() {
            i += 1.0;
            continue;
        }
        extracted.push(Extracted {
            role,
            text: content,
        });
        i += 1.0;
    }

    // lastUserIdx over extracted
    let mut last_user_idx: i64 = -1;
    for j in (0..extracted.len()).rev() {
        if extracted[j].role == u16s("user") {
            last_user_idx = j as i64;
            break;
        }
    }
    for (j, e) in extracted.iter().enumerate() {
        if j as i64 == last_user_idx {
            parts.push(e.text.clone());
        } else {
            let mut p = e.role.clone();
            p.extend(u16s(": "));
            p.extend(e.text.clone());
            parts.push(p);
        }
    }
    if !units_trim(&manifest).is_empty() {
        parts.push(units_trim(&manifest).to_vec());
    }
    join_units(
        &parts.iter().map(|p| str_val(p.clone())).collect::<Vec<_>>(),
        &u16s("\n\n"),
    )
}

// ---- adaptArguments chain ---------------------------------------------------------

/// `firstString(...values)` → Option<units> (first string with non-empty trim).
fn first_string(values: &[Value]) -> Option<Vec<u16>> {
    for v in values {
        if let Some(u) = js_values::js::string_units(v)
            && !units_trim(&u).is_empty()
        {
            return Some(u);
        }
    }
    None
}

/// `hasValue(value)` — `!== undefined && !== null && !== ""`.
fn has_value(v: &Value) -> bool {
    if is_undef(v) || v.is_null() {
        return false;
    }
    if let Some(u) = js_values::js::string_units(v) {
        return !u.is_empty();
    }
    true
}

/// Ordered key→value map mirroring a JS object's own enumerable props.
type OutMap = Vec<(Vec<u16>, Value)>;

fn out_get<'a>(out: &'a OutMap, key_units: &[u16]) -> Option<&'a Value> {
    out.iter().find(|(k, _)| k == key_units).map(|(_, v)| v)
}

fn out_get_or_undef(out: &OutMap, key_units: &[u16]) -> Value {
    out_get(out, key_units).cloned().unwrap_or_else(undef)
}

fn out_set(out: &mut OutMap, key_units: Vec<u16>, val: Value) {
    if let Some(slot) = out.iter_mut().find(|(k, _)| *k == key_units) {
        slot.1 = val;
    } else {
        out.push((key_units, val));
    }
}

/// `{ ...args }` spread → OutMap (own enumerable string keys, int-first order).
fn spread_args(args: &Value) -> Result<OutMap, String> {
    let mut out = Vec::new();
    match args {
        Value::String(_) => {
            // String spread → index keys with 1-char string values.
            if let Some(u) = js_values::js::string_units(args) {
                for (i, &c) in u.iter().enumerate() {
                    out.push((u16s(&i.to_string()), str_val(vec![c])));
                }
            }
        }
        _ => {
            for (k, v) in object_keys_ordered(args) {
                out.push((k, v.clone()));
            }
        }
    }
    Ok(out)
}

/// `defaultRequiredValue(key, args, intent)` — args is the `out` map.
fn default_required_value(
    key: &Value,
    out: &OutMap,
    intent: &[u16],
) -> Result<Option<Vec<u16>>, String> {
    // `key.toLowerCase()`
    let lower = match js_typeof(key) {
        "string" => units_lower(&js_values::js::string_units(key).unwrap_or_default()),
        "undefined" => {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'toLowerCase')".into(),
            );
        }
        _ if key.is_null() => {
            return Err("TypeError: Cannot read properties of null (reading 'toLowerCase')".into());
        }
        _ => return Err("TypeError: key.toLowerCase is not a function".into()),
    };
    let command = first_string(&[
        out_get_or_undef(out, &u16s("command")),
        out_get_or_undef(out, &u16s("cmd")),
        out_get_or_undef(out, &u16s("shell")),
        out_get_or_undef(out, &u16s("input")),
    ]);
    let path = first_string(&[
        out_get_or_undef(out, &u16s("filePath")),
        out_get_or_undef(out, &u16s("file_path")),
        out_get_or_undef(out, &u16s("path")),
        out_get_or_undef(out, &u16s("filename")),
    ]);
    let query = first_string(&[
        out_get_or_undef(out, &u16s("query")),
        out_get_or_undef(out, &u16s("search")),
        out_get_or_undef(out, &u16s("input")),
    ]);
    let url = first_string(&[
        out_get_or_undef(out, &u16s("url")),
        out_get_or_undef(out, &u16s("uri")),
    ]);
    let lower_str = units_str(&lower);
    if lower_str == "command" || lower_str == "cmd" {
        return Ok(command);
    }
    if lower_str == "filepath" || lower_str == "file_path" || lower_str == "path" {
        return Ok(path);
    }
    if lower_str == "query" || lower_str == "search" {
        return Ok(query);
    }
    if lower_str == "url" || lower_str == "uri" {
        return Ok(url);
    }
    if lower_str == "input" {
        return Ok(query.or(url).or(command).or(path));
    }
    if lower_str == "description" || lower_str == "reason" {
        if let Some(c) = command {
            let mut s = u16s("Execute shell command: ");
            s.extend(c);
            return Ok(Some(s));
        }
        if let Some(p) = path {
            let mut s = u16s("Read file: ");
            s.extend(p);
            return Ok(Some(s));
        }
        if let Some(u) = url {
            let mut s = u16s("Fetch URL: ");
            s.extend(u);
            return Ok(Some(s));
        }
        if let Some(q) = query {
            let mut s = u16s("Search: ");
            s.extend(q);
            return Ok(Some(s));
        }
        let mut s = u16s("Grok Web ");
        s.extend(intent.to_vec());
        s.extend(u16s(" tool call"));
        return Ok(Some(s));
    }
    Ok(None)
}

/// `adaptArguments(toolName, args, registry, intent)` → Value.
fn adapt_arguments(
    tool_name: &[u16],
    args: &Value,
    registry: &Value,
    intent: &[u16],
) -> Result<Value, String> {
    let tool = tools_get(registry, tool_name)?;
    let tool_v = match tool {
        Some(t) => t.clone(),
        None => return Ok(args.clone()),
    };
    let parameters = member_or_empty(&tool_v, "parameters")
        .cloned()
        .unwrap_or_else(undef);
    let properties = schema_properties(&parameters);
    let required = schema_required(&parameters);
    let mut out = spread_args(args)?;

    // The seven `"x" in properties && !hasValue(out.x)` ifs, in source order.
    // Each reads candidates from the ORIGINAL args and writes into out.
    let specs: [(&str, &[&str]); 7] = [
        ("filePath", &["filePath", "file_path", "path"]),
        ("file_path", &["file_path", "filePath", "path"]),
        ("path", &["path", "filePath", "file_path"]),
        ("query", &["query", "search", "input"]),
        ("url", &["url", "uri"]),
        ("uri", &["uri", "url"]),
        ("input", &["input", "query", "command"]),
    ];
    for (prop, srcs) in specs {
        if js_in(&properties, &u16s(prop)) {
            let cur = out_get_or_undef(&out, &u16s(prop));
            if !has_value(&cur) {
                let candidates: Vec<Value> = srcs
                    .iter()
                    .map(|s| member_or_empty(args, s).cloned().unwrap_or_else(undef))
                    .collect();
                let v = first_string(&candidates).map(str_val).unwrap_or_else(undef);
                out_set(&mut out, u16s(prop), v);
            }
        }
    }

    for key in &required {
        let key_units = js_to_string_units(key)?;
        let cur = out_get_or_undef(&out, &key_units);
        if has_value(&cur) {
            continue;
        }
        if let Some(value) = default_required_value(key, &out, intent)? {
            out_set(&mut out, key_units, str_val(value));
        }
    }

    // filtered: keep keys in `known` (prop keys ∪ required), Object.keys order
    let mut known: Vec<Vec<u16>> = keys_of(&properties);
    for r in &required {
        if let Some(u) = js_values::js::string_units(r) {
            known.push(u);
        }
    }
    let known_empty = known.is_empty();
    let mut int_keys: Vec<(u64, usize)> = Vec::new();
    let mut rest_idx: Vec<usize> = Vec::new();
    for (i, (k, _)) in out.iter().enumerate() {
        if let Some(idx) = canonical_index(k) {
            int_keys.push((idx, i));
        } else {
            rest_idx.push(i);
        }
    }
    int_keys.sort_by_key(|(i, _)| *i);
    let order: Vec<usize> = int_keys
        .into_iter()
        .map(|(_, i)| i)
        .chain(rest_idx)
        .collect();
    let mut entries: Vec<(Vec<u16>, Value)> = Vec::new();
    let mut all_utf16 = true;
    for i in order {
        let (k, v) = &out[i];
        if known_empty || known.iter().any(|kn| kn == k) {
            if String::from_utf16(k).is_err() {
                all_utf16 = false;
            }
            entries.push((k.clone(), v.clone()));
        }
    }
    if all_utf16 {
        let mut o = Map::new();
        for (k, v) in entries {
            o.insert(String::from_utf16(&k).unwrap(), v);
        }
        Ok(Value::Object(o))
    } else {
        let arr: Vec<Value> = entries
            .into_iter()
            .map(|(k, v)| Value::Array(vec![str_val(k), v]))
            .collect();
        let mut o = Map::new();
        o.insert("$utf16obj".into(), Value::Array(arr));
        Ok(Value::Object(o))
    }
}

// ---- native card mapping ----------------------------------------------------------

/// `toolScore(tool, intent, lastUserText)` → i64.
fn tool_score(tool: &Value, intent: &[u16], last_user_text: &Value) -> Result<i64, String> {
    let name = tool_name_units(tool)?;
    let desc_v = member_or_empty(tool, "description")
        .cloned()
        .unwrap_or_else(undef);
    let desc = if js_truthy(&desc_v) {
        js_string(&desc_v)?
    } else {
        Vec::new()
    };
    let mut desc_l = desc;
    desc_l = units_lower(&desc_l);
    let parameters = member_or_empty(tool, "parameters")
        .cloned()
        .unwrap_or_else(undef);
    let props = schema_properties(&parameters);
    let prop_names: Vec<Vec<u16>> = keys_of(&props).iter().map(|k| units_lower(k)).collect();
    let mut text = name.clone();
    text.push(0x20);
    text.extend(desc_l);
    let user_text = {
        let s = if js_truthy(last_user_text) {
            js_string(last_user_text)?
        } else {
            Vec::new()
        };
        units_lower(&s)
    };
    let mut score: i64 = 0;
    let intent_s = units_str(intent);
    if intent_s == "bash" {
        if !is_terminal_tool(tool)? {
            score -= 80;
        }
        if name == u16s("bash") {
            score += 100;
        }
        if [
            "shell",
            "terminal",
            "run_command",
            "execute_command",
            "exec",
            "command",
        ]
        .iter()
        .any(|n| name == u16s(n))
        {
            score += 80;
        }
        if prop_names.iter().any(|p| *p == u16s("command"))
            || prop_names.iter().any(|p| *p == u16s("cmd"))
        {
            score += 60;
        }
        if rx_test(&RE_SCORE_BASH_TXT, &text) {
            score += 25;
        }
        if rx_test(&RE_SCORE_BASH_NEG, &name) {
            score -= 50;
        }
    } else if intent_s == "readFile" {
        if !is_file_read_tool(tool)? {
            score -= 60;
        }
        if ["read", "read_file", "readfile", "file_read"]
            .iter()
            .any(|n| name == u16s(n))
        {
            score += 100;
        }
        if prop_names.iter().any(|p| *p == u16s("filepath"))
            || prop_names.iter().any(|p| *p == u16s("file_path"))
            || prop_names.iter().any(|p| *p == u16s("path"))
        {
            score += 50;
        }
        if rx_test(&RE_SCORE_READ_POS, &text) {
            score += 25;
        }
        if rx_test(&RE_SCORE_READ_NEG, &text) {
            score -= 50;
        }
    } else if intent_s == "webSearch" || intent_s == "browsePage" {
        if is_context_memory_tool(tool)? || is_meta_or_infrastructure_tool(tool)? {
            score -= 180;
        }
        if intent_s == "browsePage" || rx_test(&RE_URL_SCHEME, &user_text) {
            if !is_url_fetch_tool(tool)? {
                score -= 60;
            }
            if rx_test(&RE_SCORE_URL_NAME, &name) {
                score += 140;
            }
            if prop_names.iter().any(|p| *p == u16s("url"))
                || prop_names.iter().any(|p| *p == u16s("uri"))
            {
                score += 90;
            }
            if rx_test(&RE_SCORE_URL_TXT, &text) {
                score += 55;
            }
            if rx_test(&RE_SCORE_SEARCH_NAME, &name)
                && !(prop_names.iter().any(|p| *p == u16s("url"))
                    || prop_names.iter().any(|p| *p == u16s("uri")))
            {
                score -= 80;
            }
        }
        if intent_s == "webSearch" && !is_web_search_tool(tool)? {
            score -= 60;
        }
        if ["web_search", "websearch", "search"]
            .iter()
            .any(|n| name == u16s(n))
        {
            score += 100;
        }
        if prop_names.iter().any(|p| *p == u16s("query"))
            || prop_names.iter().any(|p| *p == u16s("search"))
        {
            score += 50;
        }
        if rx_test(&RE_SCORE_SEARCH_TXT, &text) {
            score += 25;
        }
        if rx_test(&RE_SCORE_FILE_NEG, &text) {
            score -= 50;
        }
    }
    Ok(score)
}

/// `pickDeclaredTool(intent, registry)` → Option<units> (tool name).
fn pick_declared_tool(intent: &[u16], registry: &Value) -> Result<Option<Vec<u16>>, String> {
    let last_user = member_or_empty(registry, "lastUserText")
        .cloned()
        .unwrap_or_else(undef);
    let vals = registry_tool_values(registry)?;
    let mut best: Option<(i64, Vec<u16>)> = None;
    for tool in &vals {
        let score = tool_score(tool, intent, &last_user)?;
        if score <= 0 {
            continue;
        }
        let name_v = member_or_empty(tool, "name").cloned().unwrap_or_else(undef);
        let name = js_to_string_units(&name_v)?;
        match &best {
            Some((bs, _)) if *bs >= score => {}
            _ => best = Some((score, name)),
        }
    }
    // `best?.name || null` — empty-string name → null
    Ok(best.and_then(|(_, n)| if n.is_empty() { None } else { Some(n) }))
}

fn tool_call_value(id: Value, name_units: Vec<u16>, args: &Value) -> Result<Value, String> {
    let args_json = stringify_units(args)?;
    let mut func = Map::new();
    func.insert("name".into(), str_val(name_units));
    func.insert("arguments".into(), str_val(args_json));
    let mut out = Map::new();
    out.insert("id".into(), id);
    out.insert("type".into(), str_val(u16s("function")));
    out.insert("function".into(), Value::Object(func));
    Ok(Value::Object(out))
}

/// `mapNativeToolCard(card, cardId, registry)` → Value|null.
pub fn map_native_tool_card(
    card: &Value,
    card_id: &Value,
    registry: &Value,
) -> Result<Value, String> {
    if !registry_enabled(registry)? || is_nullish(card) || js_typeof(card) != "object" {
        return Ok(Value::Null);
    }
    // `cardId || `call_${crypto.randomUUID()}``
    let id = if js_truthy(card_id) {
        card_id.clone()
    } else {
        let mut o = Map::new();
        o.insert("$randcall".into(), Value::Bool(true));
        Value::Object(o)
    };

    let try_intent = |intent: &[u16], raw_args: &Value| -> Result<Option<Value>, String> {
        if is_nullish(raw_args) || js_typeof(raw_args) != "object" {
            return Ok(None);
        }
        let name = match pick_declared_tool(intent, registry)? {
            Some(n) => n,
            None => return Ok(None),
        };
        let args = adapt_arguments(&name, raw_args, registry, intent)?;
        let key = semantic_tool_key(&str_val(name.clone()), &args)?;
        if executed_has(registry, &key)? {
            return Ok(None);
        }
        tool_call_value(id.clone(), name, &args).map(Some)
    };

    // bash
    let bash_args = member_or_empty(card, "bash")
        .and_then(|b| member_or_empty(b, "args"))
        .cloned();
    if let Some(a) = bash_args
        && js_truthy(&a)
        && let Some(r) = try_intent(&u16s("bash"), &a)?
    {
        return Ok(r);
    }
    // readFile || read_file
    let rf = member_or_empty(card, "readFile")
        .filter(|v| js_truthy(v))
        .or_else(|| member_or_empty(card, "read_file").filter(|v| js_truthy(v)));
    if let Some(rf_v) = rf
        && let Some(a) = member_or_empty(rf_v, "args")
        && js_truthy(a)
        && let Some(r) = try_intent(&u16s("readFile"), a)?
    {
        return Ok(r);
    }
    // webSearch
    let ws_args = member_or_empty(card, "webSearch")
        .and_then(|b| member_or_empty(b, "args"))
        .cloned();
    if let Some(a) = ws_args
        && js_truthy(&a)
        && let Some(r) = try_intent(&u16s("webSearch"), &a)?
    {
        return Ok(r);
    }
    // browsePage || browse_page
    let bp = member_or_empty(card, "browsePage")
        .filter(|v| js_truthy(v))
        .or_else(|| member_or_empty(card, "browse_page").filter(|v| js_truthy(v)));
    if let Some(bp_v) = bp
        && let Some(a) = member_or_empty(bp_v, "args")
        && js_truthy(a)
        && let Some(r) = try_intent(&u16s("browsePage"), a)?
    {
        return Ok(r);
    }
    Ok(Value::Null)
}

// ---- markup fallback ----------------------------------------------------------------

/// `normalizeArbitraryArgs(value)` → Value.
fn normalize_arbitrary_args(value: &Value) -> Result<Value, String> {
    if !js_truthy(value) {
        return Ok(empty_object());
    }
    if js_typeof(value) == "object" {
        return Ok(value.clone());
    }
    if js_typeof(value) == "string" {
        let units = js_values::js::string_units(value).unwrap_or_default();
        return match js_json_parse(&units) {
            Ok(parsed) => {
                if js_truthy(&parsed) && js_typeof(&parsed) == "object" {
                    Ok(parsed)
                } else {
                    Ok(empty_object())
                }
            }
            Err(()) => {
                let mut o = Map::new();
                o.insert("input".into(), value.clone());
                Ok(Value::Object(o))
            }
        };
    }
    Ok(empty_object())
}

fn find_subslice(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// `text.includes(x)` on a wire value — strings substring; arrays SVZ element;
/// others → TypeError (matching `text.includes is not a function`).
fn js_includes(text: &Value, needle_units: &[u16]) -> Result<bool, String> {
    if let Some(u) = js_values::js::string_units(text) {
        return Ok(find_subslice(&u, needle_units, 0).is_some());
    }
    if let Value::Array(items) = text {
        let needle = str_val(needle_units.to_vec());
        return Ok(items.iter().any(|x| {
            js_typeof(x) == "string"
                && js_values::js::string_units(x).unwrap_or_default() == needle_units
                || x == &needle
        }));
    }
    // %TypedArray%.prototype.includes exists — a string needle ToNumbers to
    // NaN, which never SameValueZero-matches a byte element.
    if marker(text, "$bytes").is_some() || marker(text, "$buffer").is_some() {
        return Ok(false);
    }
    match js_typeof(text) {
        "undefined" => {
            Err("TypeError: Cannot read properties of undefined (reading 'includes')".into())
        }
        _ if text.is_null() => {
            Err("TypeError: Cannot read properties of null (reading 'includes')".into())
        }
        _ => Err("TypeError: text.includes is not a function".into()),
    }
}

/// `parseClientToolCallMarkup(text, registry)` → Value (array|null).
pub fn parse_client_tool_call_markup(text: &Value, registry: &Value) -> Result<Value, String> {
    if !registry_enabled(registry)? {
        return Ok(Value::Null);
    }
    if !js_includes(text, &u16s("<tool_call>"))? {
        return Ok(Value::Null);
    }
    // `String(text)` for findTagBlocks
    let full = js_string(text)?;
    let open_needle = u16s("<tool_call>");
    let close_needle = u16s("</tool_call>");
    let mut calls: Vec<Value> = Vec::new();
    let mut pos = 0usize;
    while let Some(open) = find_subslice(&full, &open_needle, pos) {
        let inner_start = open + open_needle.len();
        let close = match find_subslice(&full, &close_needle, inner_start) {
            Some(i) => i,
            None => break,
        };
        let inner = &full[inner_start..close];
        pos = close + close_needle.len();
        // `JSON.parse(block.inner.trim())`
        let trimmed = units_trim(inner);
        let parsed = match js_json_parse(trimmed) {
            Ok(p) => p,
            Err(()) => continue,
        };
        if is_nullish(&parsed) || js_typeof(&parsed) != "object" {
            continue;
        }
        let name_v = member_or_empty(&parsed, "name")
            .cloned()
            .unwrap_or_else(undef);
        let name = if let Some(u) = js_values::js::string_units(&name_v) {
            units_trim(&u).to_vec()
        } else {
            Vec::new()
        };
        if name.is_empty() || !tools_has(registry, &name)? {
            continue;
        }
        let args_raw = member_or_empty(&parsed, "arguments")
            .cloned()
            .unwrap_or_else(undef);
        let norm = normalize_arbitrary_args(&args_raw)?;
        let args = adapt_arguments(&name, &norm, registry, &u16s("clientTool"))?;
        let key = semantic_tool_key(&str_val(name.clone()), &args)?;
        if executed_has(registry, &key)? {
            continue;
        }
        // id: `typeof parsed.id === "string" && parsed.id.trim() ? trim : uuid`
        let id_v = member_or_empty(&parsed, "id")
            .cloned()
            .unwrap_or_else(undef);
        let id = if let Some(u) = js_values::js::string_units(&id_v) {
            let t = units_trim(&u);
            if !t.is_empty() {
                str_val(t.to_vec())
            } else {
                let mut o = Map::new();
                o.insert("$randcall".into(), Value::Bool(true));
                Value::Object(o)
            }
        } else {
            let mut o = Map::new();
            o.insert("$randcall".into(), Value::Bool(true));
            Value::Object(o)
        };
        calls.push(tool_call_value(id, name, &args)?);
    }
    if calls.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(Value::Array(calls))
    }
}

/// `hasOpenToolCallMarkup(text)` → bool (or TypeError).
/// `hasOpenToolCallMarkup(text)` → bool (or TypeError).
pub fn has_open_tool_call_markup_value(text: &Value) -> Result<bool, String> {
    // `/<tool(?:_call)?$|<tool_call[^>]*$/.test(text)` — ToString coercion
    let s = js_to_string_units(text)?;
    if rx_test(&RE_OPEN_MARKUP_ENGINE, &s) {
        return Ok(true);
    }
    // `(text.includes("<tool_call>") && !text.includes("</tool_call>"))`
    let has_open = js_includes(text, &u16s("<tool_call>"))?;
    if !has_open {
        return Ok(false);
    }
    Ok(!js_includes(text, &u16s("</tool_call>"))?)
}

/// `stripClientToolManifest(text)` → units.
pub fn strip_client_tool_manifest_value(text: &Value) -> Result<Vec<u16>, String> {
    let s = if js_truthy(text) {
        js_string(text)?
    } else {
        Vec::new()
    };
    // `/CLIENT_TOOLS: [\s\S]*?(?=\n\n|$)/` — first match only; lazy body stops
    // at the first `\n\n` (or end of string when none exists).
    let prefix = u16s("CLIENT_TOOLS: ");
    let mut out: Vec<u16> = Vec::new();
    if let Some(start) = find_subslice(&s, &prefix, 0) {
        let content_start = start + prefix.len();
        let mut cut = s.len();
        let mut j = content_start;
        while j + 1 < s.len() {
            if s[j] == 0x0A && s[j + 1] == 0x0A {
                cut = j;
                break;
            }
            j += 1;
        }
        out.extend_from_slice(&s[..start]);
        out.extend_from_slice(&s[cut..]);
    } else {
        out = s;
    }
    Ok(units_trim(&out).to_vec())
}
