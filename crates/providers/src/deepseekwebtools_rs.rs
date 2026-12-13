#![forbid(unsafe_code)]

use crate::webtools_engine::Entropy;
use js_values::js::{is_undefined, string_units, undefined as js_undefined};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Typed API
// ---------------------------------------------------------------------------

/// Decode a JS string-ish value (plain string or `$utf16` marker) to a Rust
/// `String`, lossy on lone surrogates.
fn js_string(v: &Value) -> String {
    string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

fn opt_string(v: Option<&Value>) -> Option<String> {
    v.filter(|v| !v.is_null() && !is_undefined(v))
        .map(js_string)
}

/// `serializeDeepSeekToolPrompt(tools, nonce)` — renders the DeepSeek Web
/// `<tool>` protocol prompt (schema spread + `_nonce` binding + required
/// dedup). Returns `""` for empty/non-array `tools` or an empty nonce.
///
/// `tools` stays `Value` (arbitrary tool-spec JSON); the nonce comes through
/// [`Entropy::nonce`] — `None` models the JS `undefined`/empty-nonce path.
pub fn serialize_deep_seek_tool_prompt(
    tools: &Value,
    entropy: Option<&Entropy>,
) -> Result<String, String> {
    let out = serialize_deep_seek_tool_prompt_value(
        tools.clone(),
        entropy
            .and_then(|e| e.to_value())
            .unwrap_or_else(js_undefined),
    )?;
    Ok(js_string(&out))
}

/// `buildToolConversationPrompt(messages, toolSystemPrompt)` — folds chat
/// messages plus the serialized tool system prompt into the single prompt
/// string DeepSeek Web expects (roles `system`/`user`/`assistant`/`tool`,
/// image-markdown stripping, tool-call name resolution).
///
/// Both parameters stay `Value`: message arrays carry provider-specific
/// fields (`tool_call_id`, `name`, content parts) that pass through.
pub fn build_tool_conversation_prompt(
    messages: &Value,
    tool_system_prompt: &Value,
) -> Result<String, String> {
    let out = build_tool_conversation_prompt_value(messages.clone(), tool_system_prompt.clone())?;
    Ok(js_string(&out))
}

/// Which stage of the staged pipeline produced the result — mirrors the
/// `oracle.mjs` contract consumed by the JS adapter
/// (`deepseekWebToolBinding.js` applies the real finalize/bind step).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepSeekStage {
    /// No tool calls claimed — `content` passthrough, `tool_calls` null.
    None,
    /// Calls parsed but not Ajv-bound — JS runs `finalizeParsedToolCalls`.
    Parsed,
    /// Fully bound — JS runs `finalizeBoundCalls`.
    Bound,
}

impl DeepSeekStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Parsed => "parsed",
            Self::Bound => "bound",
        }
    }
}

/// Staged result of [`parse_deep_seek_tool_calls`].
///
/// - `raw_text`: the normalized reply text; absent (`None`) for
///   [`DeepSeekStage::None`], matching the oracle contract (no `rawText`
///   key on stage `"none"`).
/// - `content` / `tool_calls`: verbatim Values (`tool_calls` is `null` or
///   an array of provider-shaped call objects — kept `Value` because the
///   binding layer, not this crate, owns their final shape).
/// - `recognized`: passthrough of the DSML/native-recognition flag when the
///   JS original emits it.
#[derive(Clone, Debug)]
pub struct DeepSeekToolParse {
    pub stage: DeepSeekStage,
    pub raw_text: Option<String>,
    pub content: Value,
    pub tool_calls: Value,
    pub recognized: Option<Value>,
}

/// `parseDeepSeekToolCalls(text, idSeed = "call", requestedTools, entropy,
/// forkDsml)` — staged DeepSeek tool-call parser.
///
/// - `text`: model reply (`&str`; non-string JS input is unrepresentable —
///   documented divergence).
/// - `id_seed`: `None` models JS `undefined` → `"call"`.
/// - `requested_tools`: the request's `tools` array (arbitrary JSON).
/// - `entropy`: nonce side channel ([`Entropy::nonce`]); `None` → empty.
/// - `fork_dsml`: the verbatim JS-side `parseFullWidthDsmlCalls` result —
///   `{content, toolCalls, recognized}` or any other value the JS original
///   tolerates (`$undefined`/`null`/non-object all read as "not recognized").
///   `None` models JS `undefined`.
pub fn parse_deep_seek_tool_calls(
    text: &str,
    id_seed: Option<&str>,
    requested_tools: &Value,
    entropy: Option<&Entropy>,
    fork_dsml: Option<&Value>,
) -> Result<DeepSeekToolParse, String> {
    let id_seed_v = id_seed.map_or_else(js_undefined, |s| Value::String(s.to_string()));
    let fork_v = fork_dsml.cloned().unwrap_or_else(js_undefined);
    let ent_v = entropy
        .and_then(|e| e.to_value())
        .unwrap_or_else(js_undefined);
    let out = parse_deep_seek_tool_calls_value(
        Value::String(text.to_string()),
        id_seed_v,
        requested_tools.clone(),
        ent_v,
        fork_v,
    )?;
    let o = out.as_object().cloned().unwrap_or_default();
    let stage = match o.get("stage").and_then(Value::as_str) {
        Some("parsed") => DeepSeekStage::Parsed,
        Some("bound") => DeepSeekStage::Bound,
        _ => DeepSeekStage::None,
    };
    Ok(DeepSeekToolParse {
        stage,
        raw_text: opt_string(o.get("rawText")),
        content: o.get("content").cloned().unwrap_or_else(js_undefined),
        tool_calls: o.get("toolCalls").cloned().unwrap_or(Value::Null),
        recognized: o
            .get("recognized")
            .filter(|r| !is_undefined(r) && !r.is_null())
            .cloned(),
    })
}

//
// The typed API above is the supported surface. Sunset: delete this module,

// ---- ported engine section ----
use crate::webtools_engine as wt;
use serde_json::Map;

/// (start, end, closing, suffix, attrs) — one scanned tool tag.
type TagTokTuple = (usize, usize, bool, Vec<u16>, Vec<u16>);
/// (name, string-attr, start, end) — one <parameter> tag.
type ParamTagTuple = (Vec<u16>, Option<Vec<u16>>, usize, usize);
/// (calls, strip-ranges) — DSML block parse result.
type DsmlBlocks = (Vec<DsmlCall>, Vec<(usize, usize)>);

// deepseek-web-tools port

// ============================ JS value helpers ==============================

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
            } else if is_undef(v) {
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

/// `obj.key` on plain objects only; primitives/arrays read as `undefined`
/// for every property this module touches (`.function`, `.name`, `.role`, …).
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if !is_undef(v) => o.get(key),
        _ => None,
    }
}

// ------------------------------ strings (UTF-16) ----------------------------

const JS_WS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_space(u: u16) -> bool {
    JS_WS.contains(&u)
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn str_of(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn val_of(units: &[u16]) -> Value {
    js_values::js::utf16_string(units)
}

fn js_trim_units(u: &[u16]) -> Vec<u16> {
    let start = u.iter().position(|c| !is_js_space(*c)).unwrap_or(u.len());
    let end = u
        .iter()
        .rposition(|c| !is_js_space(*c))
        .map(|i| i + 1)
        .unwrap_or(start);
    u[start..end.max(start)].to_vec()
}

fn find_subslice(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(hay.len()));
    }
    let from = from.min(hay.len());
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

fn units_eq(a: &[u16], b: &[u16]) -> bool {
    a == b
}

fn units_contains(hay: &[u16], needle: &[u16]) -> bool {
    find_subslice(hay, needle, 0).is_some()
}

fn ascii_lower_u16(u: u16) -> u16 {
    if (0x41..=0x5a).contains(&u) {
        u + 32
    } else {
        u
    }
}

fn is_ascii_alpha_u16(u: u16) -> bool {
    (0x41..=0x5a).contains(&u) || (0x61..=0x7a).contains(&u)
}

fn is_ascii_alnum_u16(u: u16) -> bool {
    is_ascii_alpha_u16(u) || (0x30..=0x39).contains(&u)
}

fn match_literal_units_at(u: &[u16], i: usize, lit: &str) -> bool {
    let lu = units(lit);
    i + lu.len() <= u.len() && &u[i..i + lu.len()] == lu.as_slice()
}

// --------------------------- ToNumber / ToInteger ----------------------------

// ------------------------------ JSON (UTF-16) -------------------------------

/// `JSON.parse` over UTF-16 units. Fast path: well-formed UTF-16 → UTF-8 →
/// serde_json; falls back to a hand-rolled parser that accepts what JS
/// accepts but serde rejects (`1e999` → Infinity, lone-surrogate escapes).
fn js_json_parse_units(text: &[u16]) -> Result<Value, ()> {
    // Depth cap before either parser (serde_json rejects deep input,
    // then the hand parser below would recurse to its old 10_000 cap):
    // upstream
    // tool-call text nested past MAX_JSON_DEPTH is a parse error,
    // like V8's JSON.parse RangeError, not a stack-overflow abort.
    if openproxy_core::json_depth::json_depth_exceeds_utf16(
        text,
        openproxy_core::json_depth::MAX_JSON_DEPTH,
    ) {
        return Err(());
    }
    if let Ok(s) = String::from_utf16(text)
        && let Ok(v) = serde_json::from_str::<Value>(&s)
    {
        return Ok(v);
    }
    JsonParser::new(text.to_vec()).parse().map_err(|_| ())
}

struct JsonParser {
    u: Vec<u16>,
    i: usize,
}

impl JsonParser {
    fn new(u: Vec<u16>) -> Self {
        Self { u, i: 0 }
    }

    fn unit(&self) -> Option<u16> {
        self.u.get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.unit(), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.i += 1;
        }
    }

    fn parse(mut self) -> Result<Value, ()> {
        self.ws();
        let v = self.value(0)?;
        self.ws();
        if self.i == self.u.len() {
            Ok(v)
        } else {
            Err(())
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, ()> {
        self.ws();
        // `depth` counts enclosing containers; a new container past
        // MAX_JSON_DEPTH is rejected (defense in depth behind the
        // pre-scan in js_json_parse_units).
        if depth >= openproxy_core::json_depth::MAX_JSON_DEPTH
            && matches!(self.unit(), Some(0x7b | 0x5b))
        {
            return Err(());
        }
        match self.unit().ok_or(())? {
            0x7b => self.object(depth),
            0x5b => self.array(depth),
            0x22 => Ok(val_of(&self.string_units()?)),
            0x74 => self.lit("true", Value::Bool(true)),
            0x66 => self.lit("false", Value::Bool(false)),
            0x6e => self.lit("null", Value::Null),
            0x2d | 0x30..=0x39 => self.number(),
            _ => Err(()),
        }
    }

    fn lit(&mut self, word: &str, v: Value) -> Result<Value, ()> {
        let wu = units(word);
        if self.u.len() >= self.i + wu.len() && self.u[self.i..self.i + wu.len()] == wu[..] {
            self.i += wu.len();
            Ok(v)
        } else {
            Err(())
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, ()> {
        self.i += 1;
        let mut map = Map::new();
        self.ws();
        if self.unit() == Some(0x7d) {
            self.i += 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.ws();
            if self.unit() != Some(0x22) {
                return Err(());
            }
            let key_units = self.string_units()?;
            let key = str_of(&key_units);
            self.ws();
            if self.unit() != Some(0x3a) {
                return Err(());
            }
            self.i += 1;
            let val = self.value(depth + 1)?;
            map.insert(key, val);
            self.ws();
            match self.unit() {
                Some(0x2c) => self.i += 1,
                Some(0x7d) => {
                    self.i += 1;
                    return Ok(Value::Object(map));
                }
                _ => return Err(()),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, ()> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.unit() == Some(0x5d) {
            self.i += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.ws();
            match self.unit() {
                Some(0x2c) => self.i += 1,
                Some(0x5d) => {
                    self.i += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn string_units(&mut self) -> Result<Vec<u16>, ()> {
        if self.unit() != Some(0x22) {
            return Err(());
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let c = self.unit().ok_or(())?;
            self.i += 1;
            match c {
                0x22 => return Ok(out),
                0x5c => {
                    let e = self.unit().ok_or(())?;
                    self.i += 1;
                    match e {
                        0x22 => out.push(0x22),
                        0x5c => out.push(0x5c),
                        0x2f => out.push(0x2f),
                        0x62 => out.push(0x08),
                        0x66 => out.push(0x0c),
                        0x6e => out.push(0x0a),
                        0x72 => out.push(0x0d),
                        0x74 => out.push(0x09),
                        0x75 => {
                            let h1 = self.hex4()?;
                            if (0xd800..0xdc00).contains(&h1) {
                                let save = self.i;
                                if self.unit() == Some(0x5c) {
                                    self.i += 1;
                                    if self.unit() == Some(0x75) {
                                        self.i += 1;
                                        let h2 = self.hex4()?;
                                        if (0xdc00..0xe000).contains(&h2) {
                                            out.push(h1);
                                            out.push(h2);
                                            continue;
                                        }
                                    }
                                }
                                self.i = save;
                                out.push(h1);
                            } else {
                                out.push(h1);
                            }
                        }
                        _ => return Err(()),
                    }
                }
                c if c < 0x20 => return Err(()),
                c => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, ()> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let c = self.unit().ok_or(())?;
            self.i += 1;
            let d = char::from_u32(c as u32)
                .and_then(|ch| ch.to_digit(16))
                .ok_or(())?;
            v = v * 16 + d as u16;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Value, ()> {
        let start = self.i;
        if self.unit() == Some(0x2d) {
            self.i += 1;
        }
        match self.unit() {
            Some(0x30) => self.i += 1,
            Some(0x31..=0x39) => {
                while matches!(self.unit(), Some(0x30..=0x39)) {
                    self.i += 1;
                }
            }
            _ => return Err(()),
        }
        if self.unit() == Some(0x2e) {
            self.i += 1;
            let ds = self.i;
            while matches!(self.unit(), Some(0x30..=0x39)) {
                self.i += 1;
            }
            if self.i == ds {
                return Err(());
            }
        }
        if matches!(self.unit(), Some(0x65 | 0x45)) {
            self.i += 1;
            if matches!(self.unit(), Some(0x2b | 0x2d)) {
                self.i += 1;
            }
            let ds = self.i;
            while matches!(self.unit(), Some(0x30..=0x39)) {
                self.i += 1;
            }
            if self.i == ds {
                return Err(());
            }
        }
        let text = str_of(&self.u[start..self.i]);
        let n: f64 = text.parse().map_err(|_| ())?;
        if n.is_finite() {
            serde_json::Number::from_f64(n).map(Value::Number).ok_or(())
        } else {
            Ok(js_values::js::number(n))
        }
    }
}

// ------------------------------ JSON.stringify ------------------------------

fn is_array_index_key(k: &str) -> Option<u32> {
    // Canonical array index: ToString(ToUint32(k)) === k && k !== "4294967295".
    if k.is_empty() || !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if k.len() > 1 && k.starts_with('0') {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    if n >= u32::MAX as u64 {
        return None;
    }
    if n.to_string() == k {
        Some(n as u32)
    } else {
        None
    }
}

fn js_json_write(v: &Value, out: &mut String) -> Result<(), String> {
    match js_typeof(v) {
        "undefined" => Err("__undefined__".into()),
        "object" => {
            if v.is_null() {
                out.push_str("null");
                return Ok(());
            }
            if let Some(u) = js_values::js::string_units(v) {
                js_json_escape_into(out, &u);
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
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if marker(v, "$date").is_some() {
                let s = marker(v, "$date").and_then(|d| d.as_str()).unwrap_or("");
                if s == "Invalid" || s.is_empty() {
                    out.push_str("null");
                } else {
                    js_json_write(&Value::String(s.to_string()), out)?;
                }
                return Ok(());
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                out.push_str("{}");
                return Ok(());
            }
            // Uint8Array → {"0":b,...}; Buffer → Buffer#toJSON shape.
            if let Some(bytes) = marker(v, "$bytes").and_then(|m| m.as_array()) {
                out.push('{');
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{i}\":"));
                    out.push_str(&js_values::js::number_to_string(
                        b.as_f64().unwrap_or(f64::NAN),
                    ));
                }
                out.push('}');
                return Ok(());
            }
            if let Some(bytes) = marker(v, "$buffer").and_then(|m| m.as_array()) {
                out.push_str("{\"type\":\"Buffer\",\"data\":[");
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&js_values::js::number_to_string(
                        b.as_f64().unwrap_or(f64::NAN),
                    ));
                }
                out.push_str("]}");
                return Ok(());
            }
            match v {
                Value::Array(items) => {
                    out.push('[');
                    for (i, x) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        match js_json_write(x, out) {
                            Ok(()) => {}
                            Err(e) if e == "__undefined__" => out.push_str("null"),
                            Err(e) => return Err(e),
                        }
                    }
                    out.push(']');
                    Ok(())
                }
                Value::Object(o) => {
                    // JS own-key order: canonical array indices ascending,
                    // then remaining string keys in insertion order.
                    let mut idx: Vec<(&String, &Value)> = Vec::new();
                    let mut rest: Vec<(&String, &Value)> = Vec::new();
                    for (k, x) in o.iter() {
                        if is_undef(x) {
                            continue;
                        }
                        if is_array_index_key(k).is_some() {
                            idx.push((k, x));
                        } else {
                            rest.push((k, x));
                        }
                    }
                    idx.sort_by_key(|(k, _)| is_array_index_key(k).unwrap());
                    out.push('{');
                    let mut first = true;
                    for (k, x) in idx.into_iter().chain(rest) {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        js_json_escape_into(out, &units(k));
                        out.push(':');
                        js_json_write(x, out)?;
                    }
                    out.push('}');
                    Ok(())
                }
                _ => unreachable!("js_typeof object covers all remaining values"),
            }
        }
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            if n.is_finite() {
                out.push_str(&js_values::js::number_to_string(n));
            } else {
                out.push_str("null");
            }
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
        "string" => {
            js_json_escape_into(out, &js_values::js::string_units(v).unwrap_or_default());
            Ok(())
        }
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        _ => Ok(()),
    }
}

fn js_json_stringify(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    js_json_write(v, &mut out)?;
    Ok(out)
}

fn js_json_escape_into(out: &mut String, units: &[u16]) {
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
                        0x10000 + (((u as u32) - 0xd800) << 10) + (units[i + 1] as u32 - 0xdc00);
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

// ------------------------- loose JSON normalization -------------------------

fn js_strict_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => {
            js_values::js::string_units(a).unwrap_or_default()
                == js_values::js::string_units(b).unwrap_or_default()
        }
        ("number", "number") => js_values::js::as_number(a) == js_values::js::as_number(b),
        ("boolean", "boolean") => matches!((a, b), (Value::Bool(x), Value::Bool(y)) if x == y),
        ("undefined", "undefined") => true,
        ("object", "object") => a.is_null() && b.is_null(),
        ("bigint", "bigint") => {
            marker(a, "$bigint").and_then(|v| v.as_str())
                == marker(b, "$bigint").and_then(|v| v.as_str())
        }
        _ => false,
    }
}

/// `scoreToolName(emitted, requested)`.
/// `for (const x of v)` — arrays, strings (code points), $set/$map/$bytes/
/// $buffer markers iterate like their JS counterparts.
fn js_for_of(v: &Value, ctx: &str) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(_) | Value::Object(_) if js_values::js::string_units(v).is_some() => {
            let u = js_values::js::string_units(v).unwrap_or_default();
            let mut out = Vec::new();
            let mut i = 0;
            while i < u.len() {
                if (0xd800..0xdc00).contains(&u[i])
                    && i + 1 < u.len()
                    && (0xdc00..0xdfff).contains(&u[i + 1])
                {
                    out.push(val_of(&u[i..i + 2]));
                    i += 2;
                } else {
                    out.push(val_of(&u[i..i + 1]));
                    i += 1;
                }
            }
            Ok(out)
        }
        Value::Object(o) if marker(v, "$set").is_some() => o
            .get("$set")
            .and_then(|s| s.as_array())
            .cloned()
            .ok_or_else(|| format!("TypeError: {ctx} is not iterable")),
        Value::Object(o) if marker(v, "$map").is_some() => o
            .get("$map")
            .and_then(|s| s.as_array())
            .cloned()
            .ok_or_else(|| format!("TypeError: {ctx} is not iterable")),
        Value::Object(o) if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() => {
            let key = if marker(v, "$bytes").is_some() {
                "$bytes"
            } else {
                "$buffer"
            };
            o.get(key)
                .and_then(|s| s.as_array())
                .map(|items| {
                    items
                        .iter()
                        .map(|b| js_values::js::number(b.as_u64().unwrap_or(0) as f64))
                        .collect()
                })
                .ok_or_else(|| format!("TypeError: {ctx} is not iterable"))
        }
        _ => Err(format!("TypeError: {ctx} is not iterable")),
    }
}

// ============================ domain helpers ===============================

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// JS ToString (template-literal / String() semantics) as UTF-16 units.
fn js_to_string_units(v: &Value) -> Result<Vec<u16>, String> {
    Ok(match js_typeof(v) {
        "string" => js_values::js::string_units(v).unwrap_or_default(),
        "number" => js_values::js::as_number(v)
            .map(|n| u16s(&js_values::js::number_to_string(n)))
            .unwrap_or_default(),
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
            } else if let Some(u) = js_values::js::string_units(v) {
                // $utf16 lone-surrogate string marker
                u
            } else if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ-bound — cannot cross the wire;
                // emit the ISO form (documented divergence, unreachable by
                // real callers which pass plain JSON).
                marker(v, "$date")
                    .and_then(|d| d.as_str())
                    .map(u16s)
                    .unwrap_or_default()
            } else if let Value::Array(a) = v {
                // Array.prototype.join(",") via ToString per element.
                let mut parts = Vec::new();
                for item in a {
                    if item.is_null() || is_undef(item) {
                        parts.push(Vec::new());
                    } else {
                        parts.push(js_to_string_units(item)?);
                    }
                }
                let mut out = Vec::new();
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    out.extend(p.iter().copied());
                }
                out
            } else {
                u16s("[object Object]")
            }
        }
        _ => return Err("TypeError: Cannot convert a Symbol value to a string".into()),
    })
}

/// `x == null` loose check used by `??`/`== null` sites.
fn loose_null(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

fn as_record(v: &Value) -> Option<&Map<String, Value>> {
    match v {
        Value::Object(m) if !marker(v, "$map").is_some() => Some(m),
        _ => None,
    }
}

/// `value && typeof value === "object" && !Array.isArray(value)` (asRecord JS).
fn as_record_js(v: &Value) -> Option<&Map<String, Value>> {
    if js_truthy(v) && js_typeof(v) == "object" && !matches!(v, Value::Array(_)) {
        as_record(v)
    } else {
        None
    }
}

fn as_string(v: &Value) -> Option<Vec<u16>> {
    if js_typeof(v) == "string" && {
        let u = js_values::js::string_units(v).unwrap_or_default();
        !u.is_empty()
    } {
        js_values::js::string_units(v)
    } else {
        None
    }
}

/// Object.keys order: JS puts canonical integer indices first (ascending),
/// then remaining string keys in insertion order.
fn js_object_keys(map: &Map<String, Value>) -> Vec<String> {
    let mut ints: Vec<(u32, String)> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for k in map.keys() {
        if let Some(n) = is_array_index_key(k) {
            ints.push((n, k.clone()));
        } else {
            rest.push(k.clone());
        }
    }
    ints.sort_by_key(|(n, _)| *n);
    ints.into_iter().map(|(_, k)| k).chain(rest).collect()
}

/// `{...a, k: v}` — spread keeps a's key order; existing keys keep position.
fn js_set_prop(map: &mut Map<String, Value>, key: &str, v: Value) {
    // JS integer-index keys reorder to front on insertion — emulate by
    // rebuilding when needed is overkill; serde preserve_order keeps
    // insertion order which matches for non-index keys (the common case).
    map.insert(key.to_string(), v);
}

fn js_values(map: &Map<String, Value>) -> Vec<Value> {
    js_object_keys(map)
        .into_iter()
        .map(|k| {
            map.get(&k)
                .cloned()
                .unwrap_or_else(js_values::js::undefined)
        })
        .collect()
}

/// `JSON.stringify(v)` with JS semantics (throws on BigInt/circular).
fn js_stringify(v: &Value) -> Result<String, String> {
    js_json_stringify(v)
}

/// `JSON.parse(raw)` → Option (null on parse failure), Err never (parseJsonOrNull).
fn js_parse_or_null(units: &[u16]) -> Option<Value> {
    js_json_parse_units(units).ok()
}

/// `String.prototype.trim` on units → Vec<u16>.
fn trim_u(u: &[u16]) -> Vec<u16> {
    js_trim_units(u)
}

fn units_str(u: &[u16]) -> String {
    str_of(u)
}

/// Case-insensitive ASCII-ish compare for tag names (JS /i on ASCII letters;
/// full-width chars compare by exact unit — JS /i does simple case folding
/// which for non-ASCII is identity for our purposes).
fn units_eq_icase(a: &[u16], b: &[u16]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| ascii_lower_u16(*x) == ascii_lower_u16(*y) || *x == *y)
}

/// find_subslice case-insensitive.
fn find_subslice_icase(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(hay.len()));
    }
    let mut i = from;
    while i + needle.len() <= hay.len() {
        if units_eq_icase(&hay[i..i + needle.len()], needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// ASCII word-boundary check at position i in units: \b = transition between
/// [A-Za-z0-9_] and non-word (JS \b is ASCII-only even with /u).
fn is_word_u16(u: u16) -> bool {
    is_ascii_alnum_u16(u) || u == b'_' as u16
}
fn word_boundary_before(u: &[u16], i: usize) -> bool {
    let left = i > 0 && is_word_u16(u[i - 1]);
    let right = i < u.len() && is_word_u16(u[i]);
    left != right
}

/// Match literal ASCII string at position (exact units).
fn lit_at(u: &[u16], i: usize, s: &str) -> bool {
    match_literal_units_at(u, i, s)
}
fn lit_at_icase(u: &[u16], i: usize, s: &str) -> bool {
    let n = u16s(s);
    i + n.len() <= u.len() && units_eq_icase(&u[i..i + n.len()], &n)
}

/// `\s` JS set membership for one unit.
fn is_js_ws(u: u16) -> bool {
    is_js_space(u)
}

/// skip JS `\s*` (whitespace run) from i.
fn skip_ws(u: &[u16], mut i: usize) -> usize {
    while i < u.len() && is_js_ws(u[i]) {
        i += 1;
    }
    i
}

/// skip `\s+` — returns None if no whitespace.
fn skip_ws1(u: &[u16], i: usize) -> Option<usize> {
    if i < u.len() && is_js_ws(u[i]) {
        Some(skip_ws(u, i))
    } else {
        None
    }
}

// ======================= hand-rolled JS-regex matchers =====================
// All operate on UTF-16 units, leftmost-first, mirroring the JS regexes in
// deepseekWebTools.js. `i` = case-insensitive where the JS regex had /i.

/// TAG_TOKEN_RE: /<(\/?)(?:tool_call|tool)(:[A-Za-z0-9_.+-]+)?((?:\s[^>]*)?)\/?>/g
/// Returns (start, end, closing, suffix, attrs).
fn tag_token_re_next(u: &[u16], from: usize) -> Option<TagTokTuple> {
    let mut i = from;
    while i < u.len() {
        if u[i] == b'<' as u16
            && let Some(t) = tag_token_at(u, i)
        {
            return Some(t);
        }
        i += 1;
    }
    None
}
fn tag_token_at(u: &[u16], i: usize) -> Option<TagTokTuple> {
    let mut j = i + 1;
    let closing = if j < u.len() && u[j] == b'/' as u16 {
        j += 1;
        true
    } else {
        false
    };
    // alternation tool_call|tool — tool_call tried first
    let mut matched = false;
    for cand in ["tool_call", "tool"] {
        let n = u16s(cand);
        if j + n.len() <= u.len() && units_eq(&u[j..j + n.len()], &n) {
            j += n.len();
            matched = true;
            break;
        }
    }
    if !matched {
        return None;
    }
    // optional :suffix [A-Za-z0-9_.+-]+
    let mut suffix = Vec::new();
    if j < u.len() && u[j] == b':' as u16 {
        let s0 = j + 1;
        let mut k = s0;
        while k < u.len()
            && (is_ascii_alnum_u16(u[k])
                || matches!(u[k], c if c == b'.' as u16 || c == b'_' as u16 || c == b'+' as u16 || c == b'-' as u16))
        {
            k += 1;
        }
        if k == s0 {
            return None;
        } // ':' with no suffix chars → whole match fails at this alt; regex would try 'tool' path already consumed — actually suffix group optional: ':' alone means group fails → backtrack: no suffix, then attrs must start — ':' is not \s/'/'/'>' → fail. Return None.
        suffix = u[s0..k].to_vec();
        j = k;
    }
    // optional attrs ((?:\s[^>]*)?) then \/?>
    let mut attrs = Vec::new();
    if j < u.len() && is_js_ws(u[j]) {
        // \s then [^>]* greedy up to '>'
        let a0 = j;
        j += 1;
        while j < u.len() && u[j] != b'>' as u16 {
            j += 1;
        }
        attrs = u[a0..j].to_vec();
        // note: [^>]* may have consumed a '/' that belonged to \/? — JS regex
        // backtracks: [^>]* gives back one '/' if present so \/? can match.
        if attrs.last() == Some(&(b'/' as u16)) {
            attrs.pop();
            // j stays at '>' — the '/' was at j-1
        }
    }
    // \/?>
    if j < u.len() && u[j] == b'/' as u16 {
        j += 1;
    }
    if j >= u.len() || u[j] != b'>' as u16 {
        return None;
    }
    j += 1;
    Some((i, j, closing, suffix, attrs))
}

fn tokenize_tool_tags(u: &[u16]) -> Vec<TagTokTuple> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(t) = tag_token_re_next(u, pos) {
        pos = t.1;
        out.push(t);
    }
    out
}

/// getAttr(attrs, name): /\bname\s*=\s*("|')/ then quoted value with \-escapes.
fn get_attr(attrs: &[u16], name: &str) -> Option<Vec<u16>> {
    let n = u16s(name);
    let mut i = 0;
    while i + n.len() < attrs.len() {
        // \b before name: position i must be a boundary
        if word_boundary_before(attrs, i) && units_eq(&attrs[i..i + n.len()], &n) {
            let mut j = i + n.len();
            // \s*=\s*
            j = skip_ws(attrs, j);
            if j >= attrs.len() || attrs[j] != b'=' as u16 {
                i += 1;
                continue;
            }
            j = skip_ws(attrs, j + 1);
            if j >= attrs.len() || (attrs[j] != b'"' as u16 && attrs[j] != b'\'' as u16) {
                i += 1;
                continue;
            }
            let quote = attrs[j];
            j += 1;
            let mut outv = Vec::new();
            while j < attrs.len() {
                let ch = attrs[j];
                if ch == b'\\' as u16 {
                    if j + 1 < attrs.len() {
                        outv.push(attrs[j + 1]);
                    }
                    j += 2;
                    continue;
                }
                if ch == quote {
                    break;
                }
                outv.push(ch);
                j += 1;
            }
            return Some(outv);
        }
        i += 1;
    }
    None
}

/// getXmlChild(inner, tag): /<tag\b[^>]*>([\s\S]*?)<\/tag>/i → trimmed capture.
fn get_xml_child(inner: &[u16], tag: &str) -> Option<Vec<u16>> {
    let t = u16s(tag);
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == b'<' as u16 && lit_at_icase(inner, i + 1, tag) {
            let after = i + 1 + t.len();
            // \b after tag name
            if after < inner.len() && is_word_u16(inner[after]) {
                i += 1;
                continue;
            }
            // [^>]* then '>'
            let mut j = after;
            while j < inner.len() && inner[j] != b'>' as u16 {
                j += 1;
            }
            if j >= inner.len() {
                return None;
            }
            j += 1;
            // lazy body to </tag> ci
            let _close = u16s(&format!("</{}>", tag.to_lowercase()));
            // find </tag> case-insensitively: match '<' '/' tag letters '>'
            let k = j;
            {
                // search for "</" then tag ci then '>'
                let mut found: Option<usize> = None;
                let mut p = k;
                while p + 2 + t.len() < inner.len() {
                    if inner[p] == b'<' as u16
                        && inner[p + 1] == b'/' as u16
                        && lit_at_icase(inner, p + 2, tag)
                        && inner[p + 2 + t.len()] == b'>' as u16
                    {
                        found = Some(p);
                        break;
                    }
                    p += 1;
                }
                let c = found?;
                // lazy: first close wins — but regex backtracks if needed;
                // lazy takes earliest close, period.
                let body = &inner[j..c];
                return Some(trim_u(body));
            }
        }
        i += 1;
    }
    None
}

/// PARAM_TAG_RE: /<parameter\b([^>]*?)\/?(?:>((?:(?!<parameter\b)[\s\S])*?)<\/parameter>)?/gi
/// Iterate matches: returns (attrs, body_opt, match_start, match_end).
fn param_tag_re_next(u: &[u16], from: usize) -> Option<ParamTagTuple> {
    let mut i = from;
    while i < u.len() {
        if u[i] == b'<' as u16 && lit_at_icase(u, i + 1, "parameter") {
            let after = i + 1 + "parameter".len();
            if after < u.len() && is_word_u16(u[after]) {
                i += 1;
                continue;
            }
            // \b satisfied. attrs = [^>]*? up to \/?> — first '>' ends it.
            let mut g = after;
            while g < u.len() && u[g] != b'>' as u16 {
                g += 1;
            }
            if g >= u.len() {
                return None;
            }
            let mut attrs = u[after..g].to_vec();
            if attrs.last() == Some(&(b'/' as u16)) {
                attrs.pop();
            }
            let open_end = g + 1;
            // optional body+close: earliest </parameter> before any <parameter\b
            let body = match param_body_scan(u, open_end) {
                Some((b, e)) => {
                    let _ = e;
                    Some(b)
                }
                None => None,
            };
            // match end: if body matched, through </parameter>; else open_end
            let mend = match &body {
                Some(_) => param_close_end(u, open_end).unwrap_or(open_end),
                None => open_end,
            };
            return Some((attrs, body, i, mend));
        }
        i += 1;
    }
    None
}
/// Scan body: find earliest "</parameter>" ci; valid only if no "<parameter\b" ci before it.
fn param_body_scan(u: &[u16], pos: usize) -> Option<(Vec<u16>, usize)> {
    let close = find_param_close(u, pos)?;
    // check no <parameter\b ci in u[pos..close]
    let mut p = pos;
    while p + 9 <= close {
        if u[p] == b'<' as u16 && lit_at_icase(u, p + 1, "parameter") {
            let after = p + 1 + 9;
            if after >= u.len() || !is_word_u16(u[after]) {
                return None; // inner <parameter\b blocks the body
            }
        }
        p += 1;
    }
    Some((u[pos..close].to_vec(), close))
}
fn find_param_close(u: &[u16], pos: usize) -> Option<usize> {
    let mut p = pos;
    while p + 12 <= u.len() {
        if u[p] == b'<' as u16
            && u[p + 1] == b'/' as u16
            && lit_at_icase(u, p + 2, "parameter")
            && u[p + 2 + 9] == b'>' as u16
        {
            return Some(p);
        }
        p += 1;
    }
    None
}
fn param_close_end(u: &[u16], pos: usize) -> Option<usize> {
    find_param_close(u, pos).map(|c| c + 12)
}

fn build_args_from_parameters(inner: &[u16]) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    let mut found = false;
    let mut pos = 0;
    while let Some((attrs, body, _s, e)) = param_tag_re_next(inner, pos) {
        pos = e.max(pos + 1);
        let Some(name) = get_attr(&attrs, "name") else {
            continue;
        };
        let name_s = units_str(&name);
        let value = match get_attr(&attrs, "content") {
            Some(c) => c,
            None => match &body {
                Some(b) => trim_u(b),
                None => Vec::new(),
            },
        };
        js_set_prop(&mut out, &name_s, val_of(&value));
        found = true;
    }
    if found { Some(out) } else { None }
}

/// salvageLeadingJsonObject: first balanced {...} slice, quote/escape aware.
fn salvage_leading_json_object(text: &[u16]) -> Option<Vec<u16>> {
    let start = text.iter().position(|&c| c == b'{' as u16)?;
    let mut depth = 0i32;
    let mut quote: Option<u16> = None;
    let mut escaped = false;
    for i in start..text.len() {
        let ch = text[i];
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == b'\\' as u16 {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == b'"' as u16 || ch == b'\'' as u16 {
            quote = Some(ch);
            continue;
        }
        if ch == b'{' as u16 {
            depth += 1;
            continue;
        }
        if ch == b'}' as u16 {
            depth -= 1;
            if depth == 0 {
                return Some(text[start..=i].to_vec());
            }
        }
    }
    None
}

/// extractCall(tagName, innerRaw, requested, schemaMap) → {name, arguments} | null.
/// requested = getRequestedToolNames output (array of {original,normalized}).
/// schemaMap = Vec<(name_units, BTreeSet<key>)> insertion-ordered.
fn extract_call(
    tag_name: &[u16],
    inner_raw: &[u16],
    requested: &Value,
    schema_map: &[(Vec<u16>, std::collections::BTreeSet<String>)],
) -> Result<Option<(Vec<u16>, Value)>, String> {
    let inner = trim_u(inner_raw);

    let name_child = get_xml_child(&inner, "name");
    let args_child =
        get_xml_child(&inner, "arguments").or_else(|| get_xml_child(&inner, "parameters"));
    let param_obj = if args_child.is_none() {
        build_args_from_parameters(&inner)
    } else {
        None
    };
    let has_xml_children = name_child.is_some() || args_child.is_some() || param_obj.is_some();

    // json = hasXmlChildren ? null : parseLooseJsonObject(inner)
    let mut json: Option<Value> = None;
    if !has_xml_children {
        let inner_str = val_of(&inner);
        match wt::parse_loose_json_object(inner_str)? {
            Value::Null => {}
            v => json = Some(v),
        }
        if json.is_none()
            && let Some(salvaged) = salvage_leading_json_object(&inner)
        {
            match wt::parse_loose_json_object(val_of(&salvaged))? {
                Value::Null => {}
                v => json = Some(v),
            }
        }
    }
    let json_name = json.as_ref().and_then(|j| {
        as_string(safe_prop(j, "name").unwrap_or(&Value::Null))
            .or_else(|| as_string(safe_prop(j, "type").unwrap_or(&Value::Null)))
    });

    // resolveRequestedToolName returns the .original string Value or the emitted.
    let resolve = |cand: &Value| -> Result<Option<Vec<u16>>, String> {
        let r = wt::resolve_requested_tool_name(cand.clone(), requested.clone())?;
        // result is a string (original name) — take units
        Ok(js_values::js::string_units(&r))
    };
    let child_resolved = match &name_child {
        Some(nc) => resolve(&val_of(nc))?,
        None => None,
    };
    let json_resolved = match &json_name {
        Some(n) => resolve(&val_of(n))?,
        None => None,
    };
    let tag_resolved = if !tag_name.is_empty() {
        resolve(&val_of(tag_name))?
    } else {
        None
    };

    // pick order: childResolved, jsonResolved, tagResolved(fromTag),
    //             nameChild, jsonName, tagName(fromTag)
    let mut name: Option<Vec<u16>> = None;
    let mut name_from_tag = false;
    let pick =
        |val: Option<Vec<u16>>, from_tag: bool, name: &mut Option<Vec<u16>>, nft: &mut bool| {
            if name.is_none()
                && let Some(v) = val
                && !v.is_empty()
            {
                *name = Some(v);
                *nft = from_tag;
            }
        };
    pick(child_resolved, false, &mut name, &mut name_from_tag);
    pick(json_resolved, false, &mut name, &mut name_from_tag);
    pick(tag_resolved, true, &mut name, &mut name_from_tag);
    pick(name_child.clone(), false, &mut name, &mut name_from_tag);
    pick(json_name.clone(), false, &mut name, &mut name_from_tag);
    pick(
        if tag_name.is_empty() {
            None
        } else {
            Some(tag_name.to_vec())
        },
        true,
        &mut name,
        &mut name_from_tag,
    );

    // command fallback
    if name.is_none()
        && tag_name.is_empty()
        && let Some(j) = &json
        && let Some(cmd) = as_string(safe_prop(j, "command").unwrap_or(&Value::Null))
        && let Some(r) = resolve(&val_of(&cmd))?
    {
        name = Some(r);
        name_from_tag = false;
    }

    // nameless-block schema fallback
    if name.is_none()
        && let Some(po) = &param_obj
        && !schema_map.is_empty()
    {
        let extracted: Vec<String> = po.keys().cloned().collect();
        if !extracted.is_empty() {
            let mut candidates: Vec<Vec<u16>> = Vec::new();
            for (tname, keys) in schema_map {
                if !keys.is_empty() && extracted.iter().all(|k| keys.contains(k)) {
                    candidates.push(tname.clone());
                }
            }
            if candidates.len() == 1 {
                name = Some(candidates.remove(0));
                name_from_tag = false;
            }
        }
    }

    let Some(name_v) = name else { return Ok(None) };

    // argsValue
    let args_value: Value = if let Some(ac) = &args_child {
        let ac_str = val_of(ac);
        match wt::parse_loose_json_object(ac_str)? {
            Value::Null => val_of(ac),
            v => v,
        }
    } else if let Some(po) = &param_obj {
        Value::Object(po.clone())
    } else if let Some(j) = &json {
        let args_p = safe_prop(j, "arguments");
        let params_p = safe_prop(j, "params");
        if let Some(a) = args_p {
            if !is_undef(a) {
                a.clone()
            } else if let Some(p) = params_p {
                if !is_undef(p) {
                    p.clone()
                } else {
                    rest_args(j)
                }
            } else {
                rest_args(j)
            }
        } else if let Some(p) = params_p {
            if !is_undef(p) {
                p.clone()
            } else {
                rest_args(j)
            }
        } else if name_from_tag {
            j.clone()
        } else {
            rest_args(j)
        }
    } else {
        Value::Object(Map::new())
    };

    let args_str = wt::to_arguments_string(args_value)?;
    Ok(Some((name_v, args_str)))
}

/// `{ name, type, id, command, arguments, params, ...rest } = json` destructure.
fn rest_args(j: &Value) -> Value {
    let mut out = Map::new();
    if let Value::Object(m) = j {
        for (k, v) in m {
            if !matches!(
                k.as_str(),
                "name" | "type" | "id" | "command" | "arguments" | "params"
            ) {
                js_set_prop(&mut out, k, v.clone());
            }
        }
    }
    Value::Object(out)
}

// ==================== DSML double-pipe (｜｜/|) dialect ======================
// DSML_MARK = [｜|]{2}DSML[｜|]{2} — exactly 2 pipe chars each side.
const PIPE1: u16 = 0xFF5C; // ｜
const PIPE2: u16 = b'|' as u16;

fn is_pipe(u: u16) -> bool {
    u == PIPE1 || u == PIPE2
}

/// match MARK at position i → end index (8 units: pp D S M L pp)
fn dsml_mark_at(u: &[u16], i: usize) -> Option<usize> {
    // [｜|]{2}DSML[｜|]{2}
    if i + 8 > u.len() {
        return None;
    }
    if !(is_pipe(u[i]) && is_pipe(u[i + 1])) {
        return None;
    }
    let d = u16s("DSML");
    if !units_eq(&u[i + 2..i + 6], &d) {
        return None;
    }
    if !(is_pipe(u[i + 6]) && is_pipe(u[i + 7])) {
        return None;
    }
    Some(i + 8)
}

/// hasDsmlTags: /<\/?MARK\s*(?:calls|invoke|parameter)\b/i
fn has_dsml_tags(u: &[u16]) -> bool {
    for kind in ["calls", "invoke", "parameter"] {
        if dsml_kind_search(u, kind).is_some() {
            return true;
        }
    }
    false
}
/// find any </?MARK\s*kind\b occurrence → Some(pos)
fn dsml_kind_search(u: &[u16], kind: &str) -> Option<usize> {
    let mut i = 0;
    while i + 1 < u.len() {
        if u[i] == b'<' as u16 {
            let mut j = i + 1;
            if j < u.len() && u[j] == b'/' as u16 {
                j += 1;
            }
            if let Some(me) = dsml_mark_at(u, j) {
                let k = skip_ws(u, me);
                let kn = u16s(kind);
                if k + kn.len() <= u.len() && lit_at_icase(u, k, kind) {
                    let after = k + kn.len();
                    if after >= u.len() || !is_word_u16(u[after]) {
                        return Some(i);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// dsmlTagSource(kind): (?:<\/?MARK\s*kind\b([^>]*)>|<MARK\s*\/\s*kind\s*>)
/// Returns (start, end, attrs).
fn dsml_tag_next(u: &[u16], kind: &str, from: usize) -> Option<(usize, usize, Vec<u16>)> {
    let kn = u16s(kind);
    let mut i = from;
    while i + 1 < u.len() {
        if u[i] == b'<' as u16 {
            // alt A: </?MARK\s*kind\b([^>]*)>
            {
                let mut j = i + 1;
                let _sl = if j < u.len() && u[j] == b'/' as u16 {
                    j += 1;
                    true
                } else {
                    false
                };
                if let Some(me) = dsml_mark_at(u, j) {
                    let k = skip_ws(u, me);
                    if k + kn.len() <= u.len() && lit_at_icase(u, k, kind) {
                        let after = k + kn.len();
                        if after < u.len() && is_word_u16(u[after]) {
                            // \b fails — but alt B may still match? alt B has no \b issue;
                            // fall through to try alt B at same i? JS regex alternation:
                            // alt A fails → try alt B at same position.
                        } else {
                            // attrs [^>]* to '>'
                            let mut g = after;
                            while g < u.len() && u[g] != b'>' as u16 {
                                g += 1;
                            }
                            if g < u.len() {
                                return Some((i, g + 1, u[after..g].to_vec()));
                            }
                        }
                    }
                }
            }
            // alt B: <MARK\s*\/\s*kind\s*>
            {
                if let Some(me) = dsml_mark_at(u, i + 1) {
                    let mut k = skip_ws(u, me);
                    if k < u.len() && u[k] == b'/' as u16 {
                        k = skip_ws(u, k + 1);
                        if k + kn.len() <= u.len() && lit_at_icase(u, k, kind) {
                            let after = k + kn.len();
                            if after < u.len() && is_word_u16(u[after]) {
                                // \s*> required — 'x' after kind → alt B fails
                            } else {
                                let e = skip_ws(u, after);
                                if e < u.len() && u[e] == b'>' as u16 {
                                    return Some((i, e + 1, Vec::new()));
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn collect_dsml_tags(u: &[u16], kind: &str, base: usize) -> Vec<(usize, usize, Vec<u16>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some((s, e, a)) = dsml_tag_next(u, kind, pos) {
        out.push((base + s, base + e, a));
        pos = e;
    }
    out
}

/// DsmlCall {start,end,name(không units? name resolved string),args Map}
struct DsmlCall {
    start: usize,
    end: usize,
    name: Vec<u16>,
    args: Map<String, Value>,
}
struct DsmlTag {
    start: usize,
    end: usize,
    attrs: Vec<u16>,
}

/// buildDsmlCall(open, close, text, textEnd, requested)
fn build_dsml_call(
    open: &DsmlTag,
    close: Option<&DsmlTag>,
    text: &[u16],
    text_end: usize,
    requested: &Value,
) -> Result<Option<DsmlCall>, String> {
    let Some(raw_name) = get_attr(&open.attrs, "name") else {
        return Ok(None);
    };
    let inner_end = close.map(|c| c.start).unwrap_or(text_end);
    let inner = &text[open.end.min(text.len())..inner_end.min(text.len())];
    let ptags = collect_dsml_tags(inner, "parameter", open.end);
    // NOTE: JS buildDsmlCall iterates ptags with index k and reads ptags[k+1]
    // as the closer WITHOUT consuming it — every tag is both potential open
    // and closer.
    let mut args = Map::new();
    let mut consumed_end = open.end;
    for k in 0..ptags.len() {
        let p_open = &ptags[k];
        let Some(p_name) = get_attr(&p_open.2, "name") else {
            continue;
        };
        let p_close = ptags.get(k + 1);
        let raw_body_end = p_close.map(|c| c.0).unwrap_or(inner_end);
        let raw_body = trim_u(&text[p_open.1.min(text.len())..raw_body_end.min(text.len())]);
        let val = if !raw_body.is_empty() {
            raw_body
        } else {
            get_attr(&p_open.2, "content").unwrap_or_default()
        };
        js_set_prop(&mut args, &units_str(&p_name), val_of(&val));
        consumed_end = p_close.map(|c| c.1).unwrap_or(inner_end);
    }
    // fail-safe: at least one non-empty arg value
    let any_nonempty = js_values(&args).iter().any(|v| {
        js_typeof(v) == "string"
            && !js_values::js::string_units(v)
                .unwrap_or_default()
                .is_empty()
    });
    if !any_nonempty {
        return Ok(None);
    }
    let name = match wt::resolve_requested_tool_name(val_of(&raw_name), requested.clone())? {
        v if js_typeof(&v) == "string" => js_values::js::string_units(&v).unwrap_or_default(),
        _ => raw_name.clone(),
    };
    let end = close.map(|c| c.end).unwrap_or(consumed_end);
    Ok(Some(DsmlCall {
        start: open.start,
        end,
        name,
        args,
    }))
}

/// parseDsmlBlocks(text, requested) → {calls sorted by start, strip ranges}
fn parse_dsml_blocks(u: &[u16], requested: &Value) -> Result<DsmlBlocks, String> {
    let mut out: Vec<DsmlCall> = Vec::new();
    let mut strip: Vec<(usize, usize)> = Vec::new();
    // callsRe: /<MARK\s*calls\s*>([\s\S]*?)(?:<\/MARK\s*calls\s*>|<MARK\s*\/\s*calls\s*>)/gi
    let mut envelopes: Vec<(usize, usize, usize, usize)> = Vec::new(); // start,end,bodyStart,bodyEnd
    {
        let mut pos = 0;
        while let Some((s, body_s, body_e, e)) = dsml_calls_open_at(u, pos) {
            envelopes.push((s, e, body_s, body_e));
            pos = e;
        }
    }
    for &(s, e, body_s, body_e) in &envelopes {
        // bodyBase = cm.index + cm[0].indexOf(body)
        let whole = &u[s..e];
        let body = &u[body_s..body_e];
        let idx = find_subslice(whole, body, 0).unwrap_or(0);
        let body_base = s + idx;
        // closeM = closeRe.exec(cm[0]) — closer at end + \s*$
        let close_start = dsml_calls_close_pos(whole).map(|c| s + c);
        strip.push((s, body_base));
        strip.push((close_start.unwrap_or(e - trailing_ws_len(&u[s..e])), e));
        // invokes inside body
        let tags = collect_dsml_tags(&u[body_s..body_e], "invoke", body_s);
        let mut i = 0;
        while i < tags.len() {
            let t = &tags[i];
            let td = DsmlTag {
                start: t.0,
                end: t.1,
                attrs: t.2.clone(),
            };
            if get_attr(&td.attrs, "name").is_none() {
                i += 1;
                continue;
            }
            let nxt = tags.get(i + 1).map(|n| DsmlTag {
                start: n.0,
                end: n.1,
                attrs: n.2.clone(),
            });
            if let Some(call) = build_dsml_call(&td, nxt.as_ref(), u, body_e, requested)? {
                out.push(call);
            }
            if nxt.is_some() {
                i += 2;
            } else {
                i += 1;
            }
        }
    }
    // bare root-level invokes outside envelopes
    let env_ranges: Vec<(usize, usize)> = envelopes.iter().map(|&(s, e, _, _)| (s, e)).collect();
    let root_tags: Vec<DsmlTag> = collect_dsml_tags(u, "invoke", 0)
        .into_iter()
        .filter(|t| !env_ranges.iter().any(|&(rs, re)| t.0 >= rs && t.1 <= re))
        .map(|t| DsmlTag {
            start: t.0,
            end: t.1,
            attrs: t.2,
        })
        .collect();
    let mut i = 0;
    while i < root_tags.len() {
        let t = &root_tags[i];
        if get_attr(&t.attrs, "name").is_none() {
            i += 1;
            continue;
        }
        let nxt = root_tags.get(i + 1);
        if let Some(call) = build_dsml_call(t, nxt, u, u.len(), requested)? {
            out.push(call);
        }
        if nxt.is_some() {
            i += 2;
        } else {
            i += 1;
        }
    }
    out.sort_by_key(|c| c.start);
    Ok((out, strip))
}

fn trailing_ws_len(u: &[u16]) -> usize {
    let mut n = 0;
    for &c in u.iter().rev() {
        if is_js_ws(c) {
            n += 1;
        } else {
            break;
        }
    }
    n
}

/// callsRe open+body+close scanner: <MARK\s*calls\s*>([\s\S]*?)(close alternatives)
/// returns (match_start, body_start, body_end, match_end)
fn dsml_calls_open_at(u: &[u16], from: usize) -> Option<(usize, usize, usize, usize)> {
    let mut i = from;
    while i < u.len() {
        if u[i] == b'<' as u16
            && let Some(me) = dsml_mark_at(u, i + 1)
        {
            let k = skip_ws(u, me);
            if lit_at_icase(u, k, "calls") {
                let after = k + 5;
                // \s* then '>'
                let gt = skip_ws(u, after);
                if gt < u.len() && u[gt] == b'>' as u16 {
                    let body_s = gt + 1;
                    // lazy body to first calls-closer
                    if let Some((be, e)) = dsml_calls_close_at(u, body_s) {
                        return Some((i, body_s, be, e));
                    }
                    return None; // no closer → regex fails entirely? JS: whole match fails, engine continues from i+1
                }
            }
        }
        i += 1;
    }
    None
}

/// find calls-closer: </MARK\s*calls\s*> or <MARK\s*/\s*calls\s*> (ci)
/// returns (body_end_pos, match_end)
fn dsml_calls_close_at(u: &[u16], from: usize) -> Option<(usize, usize)> {
    let mut p = from;
    while p + 1 < u.len() {
        if u[p] == b'<' as u16 {
            // alt1: </MARK\s*calls\s*>
            {
                let mut j = p + 1;
                if j < u.len() && u[j] == b'/' as u16 {
                    j += 1;
                    if let Some(me) = dsml_mark_at(u, j) {
                        let k = skip_ws(u, me);
                        if lit_at_icase(u, k, "calls") {
                            let gt = skip_ws(u, k + 5);
                            if gt < u.len() && u[gt] == b'>' as u16 {
                                return Some((p, gt + 1));
                            }
                        }
                    }
                }
            }
            // alt2: <MARK\s*/\s*calls\s*>
            if let Some(me) = dsml_mark_at(u, p + 1) {
                let mut k = skip_ws(u, me);
                if k < u.len() && u[k] == b'/' as u16 {
                    k = skip_ws(u, k + 1);
                    if lit_at_icase(u, k, "calls") {
                        let gt = skip_ws(u, k + 5);
                        if gt < u.len() && u[gt] == b'>' as u16 {
                            return Some((p, gt + 1));
                        }
                    }
                }
            }
        }
        p += 1;
    }
    None
}

/// closeRe on cm[0]: (?:closer)\s*$ — position of closer within whole
fn dsml_calls_close_pos(whole: &[u16]) -> Option<usize> {
    // find LAST closer such that only \s follows to end
    let _end = whole.len();
    // scan closers from end
    let mut p = 0;
    let mut found = None;
    while p + 1 < whole.len() {
        if whole[p] == b'<' as u16
            && let Some((_be, e)) = dsml_calls_close_at(whole, p)
        {
            // check \s*$ after e
            let mut q = e;
            while q < whole.len() && is_js_ws(whole[q]) {
                q += 1;
            }
            if q == whole.len() {
                found = Some(p);
            }
            p = e;
            continue;
        }
        p += 1;
    }
    found
}

// ==================== markup normalization ================================

/// DSML_INVOKE_OPEN_RE: /<[｜|]{1,2}DSML[｜|]{1,2}\s+(calls|invoke|parameter)([^>]*)>/gi
/// → "" for calls, `<tool name="..">` for invoke, `<parameter name="..">` for parameter
fn normalize_dsml_invoke_markup(u: &[u16]) -> Vec<u16> {
    // quick check
    if !units_contains(u, &u16s("DSML")) {
        return u.to_vec();
    }
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    while i < u.len() {
        if u[i] == b'<' as u16
            && let Some((word, attrs, end)) = dsml_invoke_open_at(u, i)
        {
            let tag = units_str(&word).to_lowercase();
            if tag == "calls" {
                i = end;
                continue;
            }
            let name = get_attr(&attrs, "name");
            let name_attr = name
                .map(|n| {
                    let mut v = u16s(" name=\"");
                    v.extend(n.iter().copied());
                    v.push(b'"' as u16);
                    v
                })
                .unwrap_or_default();
            if tag == "invoke" {
                out.extend(u16s("<tool").iter().copied());
            } else {
                out.extend(u16s("<parameter").iter().copied());
            }
            out.extend(name_attr);
            out.push(b'>' as u16);
            i = end;
            continue;
        }
        out.push(u[i]);
        i += 1;
    }
    // close pass: DSML_INVOKE_CLOSE_RE
    let mut out2 = Vec::with_capacity(out.len());
    let mut i = 0;
    while i < out.len() {
        if out[i] == b'<' as u16
            && let Some((word, end)) = dsml_invoke_close_at(&out, i)
        {
            let tag = units_str(&word).to_lowercase();
            if tag == "calls" {
                i = end;
                continue;
            }
            if tag == "invoke" {
                out2.extend(u16s("</tool").iter().copied());
            } else {
                out2.extend(u16s("</parameter").iter().copied());
            }
            out2.push(b'>' as u16);
            i = end;
            continue;
        }
        out2.push(out[i]);
        i += 1;
    }
    out2
}

/// <[｜|]{1,2}DSML[｜|]{1,2}\s+(calls|invoke|parameter)([^>]*)>  — {1,2} pipes!
fn dsml_invoke_open_at(u: &[u16], i: usize) -> Option<(Vec<u16>, Vec<u16>, usize)> {
    let mut j = i + 1;
    // [｜|]{1,2}
    let p0 = j;
    while j < u.len() && is_pipe(u[j]) && j - p0 < 2 {
        j += 1;
    }
    if j == p0 {
        return None;
    }
    if !lit_at_icase(u, j, "DSML") {
        return None;
    }
    j += 4;
    let p1 = j;
    while j < u.len() && is_pipe(u[j]) && j - p1 < 2 {
        j += 1;
    }
    if j == p1 {
        return None;
    }
    // \s+ (required)
    let k = skip_ws1(u, j)?;
    for word in ["calls", "invoke", "parameter"] {
        if lit_at_icase(u, k, word) {
            let after = k + word.len();
            // ([^>]*) then '>'
            let mut g = after;
            while g < u.len() && u[g] != b'>' as u16 {
                g += 1;
            }
            if g < u.len() {
                return Some((u[k..after].to_vec(), u[after..g].to_vec(), g + 1));
            }
        }
    }
    None
}

/// <\/[｜|]{1,2}DSML[｜|]{1,2}\s+(calls|invoke|parameter)\s*>
fn dsml_invoke_close_at(u: &[u16], i: usize) -> Option<(Vec<u16>, usize)> {
    let mut j = i + 1;
    if j >= u.len() || u[j] != b'/' as u16 {
        return None;
    }
    j += 1;
    let p0 = j;
    while j < u.len() && is_pipe(u[j]) && j - p0 < 2 {
        j += 1;
    }
    if j == p0 || !lit_at_icase(u, j, "DSML") {
        return None;
    }
    j += 4;
    let p1 = j;
    while j < u.len() && is_pipe(u[j]) && j - p1 < 2 {
        j += 1;
    }
    if j == p1 {
        return None;
    }
    let k = skip_ws1(u, j)?;
    for word in ["calls", "invoke", "parameter"] {
        if lit_at_icase(u, k, word) {
            let gt = skip_ws(u, k + word.len());
            if gt < u.len() && u[gt] == b'>' as u16 {
                return Some((u[k..k + word.len()].to_vec(), gt + 1));
            }
        }
    }
    None
}

/// normalizeDeepSeekMarkup(text)
fn normalize_deep_seek_markup(u: &[u16]) -> Vec<u16> {
    let mut t = normalize_dsml_invoke_markup(u);
    // gate: /[｜|]{1,2}DSML[｜|]{1,2}/i || /<parameter\b/i ||
    //       /<\/(?:parameter|invoke|arguments|calls|tool_calls|function_calls)>/i ||
    //       includes(disclaimer)
    let has_dsml_mark = {
        let mut found = false;
        let mut i = 0;
        while i + 1 < t.len() && !found {
            let p0 = i;
            while i < t.len() && is_pipe(t[i]) && i - p0 < 2 {
                i += 1;
            }
            if i > p0 && i + 4 <= t.len() && lit_at_icase(&t, i, "DSML") {
                let mut j = i + 4;
                let p1 = j;
                while j < t.len() && is_pipe(t[j]) && j - p1 < 2 {
                    j += 1;
                }
                if j > p1 {
                    found = true;
                }
            }
            i += 1;
        }
        found
    };
    let has_param = param_open_exists(&t);
    let has_closer = closer_tag_exists(&t);
    let has_disclaimer = units_contains_icase(
        &t,
        &u16s("This response is AI-generated, for reference only."),
    );
    if !(has_dsml_mark || has_param || has_closer || has_disclaimer) {
        return t;
    }
    // disclaimer strip
    t = strip_trailing_disclaimer(&t);
    t = strip_dsml_envelope_tags(&t);
    t = replace_invoke_parameter_tags(&t);
    t = replace_close_after_brace(&t);
    // bare <parameter> wrap
    if param_open_exists(&t) && !tag_open_exists(&t, "tool") {
        t = wrap_bare_parameters(&t);
    }
    t
}

fn units_contains_icase(hay: &[u16], needle: &[u16]) -> bool {
    find_subslice_icase(hay, needle, 0).is_some()
}

/// /<parameter\b/i
fn param_open_exists(u: &[u16]) -> bool {
    let mut i = 0;
    while i + 10 <= u.len() {
        if u[i] == b'<' as u16 && lit_at_icase(u, i + 1, "parameter") {
            let after = i + 1 + 9;
            if after >= u.len() || !is_word_u16(u[after]) {
                return true;
            }
        }
        i += 1;
    }
    false
}
/// /<tool\b/i
fn tag_open_exists(u: &[u16], tag: &str) -> bool {
    let t = u16s(tag);
    let mut i = 0;
    while i + 1 + t.len() <= u.len() {
        if u[i] == b'<' as u16 && lit_at_icase(u, i + 1, tag) {
            let after = i + 1 + t.len();
            if after >= u.len() || !is_word_u16(u[after]) {
                return true;
            }
        }
        i += 1;
    }
    false
}
/// /<\/(?:parameter|invoke|arguments|calls|tool_calls|function_calls)>/i
fn closer_tag_exists(u: &[u16]) -> bool {
    for tag in [
        "parameter",
        "invoke",
        "arguments",
        "calls",
        "tool_calls",
        "function_calls",
    ] {
        let t = u16s(tag);
        let mut i = 0;
        while i + 2 + t.len() < u.len() {
            if u[i] == b'<' as u16
                && u[i + 1] == b'/' as u16
                && lit_at_icase(u, i + 2, tag)
                && u[i + 2 + t.len()] == b'>' as u16
            {
                return true;
            }
            i += 1;
        }
    }
    false
}

/// /\s*This response is AI-generated, for reference only\.\s*$/i
fn strip_trailing_disclaimer(u: &[u16]) -> Vec<u16> {
    let needle = u16s("This response is AI-generated, for reference only.");
    // case-insensitive search from end: find last occurrence ending at len
    // pattern: \s* NEEDLE \s* $ — i.e. suffix = ws* + needle-ci + ws*
    // find needle position: try each occurrence, check prefix ws and suffix ws
    let mut i = 0;
    let mut best: Option<usize> = None;
    while i + needle.len() <= u.len() {
        if units_eq_icase(&u[i..i + needle.len()], &needle) {
            // check \s* before i back to start-of-run and \s* after
            let mut a = i;
            while a > 0 && is_js_ws(u[a - 1]) {
                a -= 1;
            }
            let mut b = i + needle.len();
            while b < u.len() && is_js_ws(u[b]) {
                b += 1;
            }
            if b == u.len() {
                best = Some(a);
                break;
            }
        }
        i += 1;
    }
    match best {
        Some(a) => u[..a].to_vec(),
        None => u.to_vec(),
    }
}

/// /<\/?(?:[｜|]{1,2})DSML(?:[｜|]{1,2})\s*(?:calls|tool_calls|function_calls)>/gi → ""
fn strip_dsml_envelope_tags(u: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    while i < u.len() {
        if u[i] == b'<' as u16
            && let Some(e) = dsml_envelope_tag_at(u, i)
        {
            i = e;
            continue;
        }
        out.push(u[i]);
        i += 1;
    }
    out
}
/// match <\/?pp?DSMLpp?\s*(calls|tool_calls|function_calls)> — 1-2 pipes each side
fn dsml_envelope_tag_at(u: &[u16], i: usize) -> Option<usize> {
    let mut j = i + 1;
    if j < u.len() && u[j] == b'/' as u16 {
        j += 1;
    }
    // [｜|]{1,2}
    let p0 = j;
    while j < u.len() && is_pipe(u[j]) && j - p0 < 2 {
        j += 1;
    }
    if j == p0 {
        return None;
    }
    if !lit_at_icase(u, j, "DSML") {
        return None;
    }
    j += 4;
    let p1 = j;
    while j < u.len() && is_pipe(u[j]) && j - p1 < 2 {
        j += 1;
    }
    if j == p1 {
        return None;
    }
    let k = skip_ws(u, j);
    for w in ["calls", "tool_calls", "function_calls"] {
        // alternation order: calls|tool_calls|function_calls — 'calls' is a
        // prefix of nothing here; tool_calls distinct. BUT 'calls' could
        // match inside 'tool_calls'? pattern is \s*(?:calls|...)? — no !
        // Actually source: \s*(?:calls|tool_calls|function_calls)> — literal '>'
        // follows the group, so 'tool_calls' can't be matched by 'calls'
        // alternative because after 'calls' in 'tool_calls' comes '_'.
        if lit_at_icase(u, k, w) {
            let gt = skip_ws(u, k + w.len());
            if gt < u.len() && u[gt] == b'>' as u16 {
                return Some(gt + 1);
            }
        }
    }
    None
}

/// /(}\s*)<\/(?:parameter|invoke|calls|tool_calls|function_calls)>/gi → "$1"
fn replace_close_after_brace(u: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    'outer: while i < u.len() {
        if u[i] == b'}' as u16 {
            let mut j = i + 1;
            while j < u.len() && is_js_ws(u[j]) {
                j += 1;
            }
            if j + 1 < u.len() && u[j] == b'<' as u16 && u[j + 1] == b'/' as u16 {
                for tag in [
                    "parameter",
                    "invoke",
                    "calls",
                    "tool_calls",
                    "function_calls",
                ] {
                    let t = u16s(tag);
                    if lit_at_icase(u, j + 2, tag) {
                        let gt = j + 2 + t.len();
                        if gt < u.len() && u[gt] == b'>' as u16 {
                            out.push(b'}' as u16);
                            out.extend(u[i + 1..j].iter().copied());
                            i = gt + 1;
                            continue 'outer;
                        }
                    }
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    out
}

/// /<(\/?)invoke\b/gi → "<$1tool" then same for parameter.
fn replace_invoke_parameter_tags(u: &[u16]) -> Vec<u16> {
    let mut t = replace_tag_prefix(u, "invoke", "tool");
    t = replace_tag_prefix(&t, "parameter", "parameter");
    t
}
fn replace_tag_prefix(u: &[u16], from: &str, to: &str) -> Vec<u16> {
    // /<(\/?)(?:(?:[｜|]{1,2})DSML(?:[｜|]{1,2})\s*)?from/gi → "<" + $1 + to
    let f = u16s(from);
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    'outer: while i < u.len() {
        if u[i] == b'<' as u16 {
            let mut j = i + 1;
            let mut slash = Vec::new();
            if j < u.len() && u[j] == b'/' as u16 {
                slash.push(u[j]);
                j += 1;
            }
            // optional DSML mark: [｜|]{1,2}DSML[｜|]{1,2}\s*
            let mut k = j;
            {
                let p0 = k;
                while k < u.len() && is_pipe(u[k]) && k - p0 < 2 {
                    k += 1;
                }
                if k > p0 && k + 4 <= u.len() && lit_at_icase(u, k, "DSML") {
                    k += 4;
                    let p1 = k;
                    while k < u.len() && is_pipe(u[k]) && k - p1 < 2 {
                        k += 1;
                    }
                    if k > p1 {
                        k = skip_ws(u, k);
                    } else {
                        k = j;
                    }
                } else {
                    k = j;
                }
            }
            if lit_at_icase(u, k, from) {
                let after = k + f.len();
                if after >= u.len() || !is_word_u16(u[after]) {
                    out.push(b'<' as u16);
                    out.extend(slash);
                    out.extend(u16s(to).iter().copied());
                    i = after;
                    continue 'outer;
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    out
}

/// /((?:<parameter\b[\s\S]*?<\/parameter>\s*)+)/gi → "<tool>$1</tool>"
fn wrap_bare_parameters(u: &[u16]) -> Vec<u16> {
    // scan for runs of <parameter...>...</parameter>\s* blocks
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    while i < u.len() {
        // try to match a run starting at i
        let mut j = i;
        let mut run_end = i;
        let mut any = false;
        loop {
            // <parameter\b
            if j + 10 > u.len() || u[j] != b'<' as u16 || !lit_at_icase(u, j + 1, "parameter") {
                break;
            }
            let after = j + 1 + 9;
            if after < u.len() && is_word_u16(u[after]) {
                break;
            }
            // [\s\S]*? lazy to first </parameter> ci
            let close = find_param_close(u, after);
            let Some(c) = close else { break };
            let mut e = c + 12;
            while e < u.len() && is_js_ws(u[e]) {
                e += 1;
            }
            run_end = e;
            j = e;
            any = true;
        }
        if any {
            out.extend(u16s("<tool>").iter().copied());
            out.extend(u[i..run_end].iter().copied());
            out.extend(u16s("</tool>").iter().copied());
            i = run_end;
        } else {
            out.push(u[i]);
            i += 1;
        }
    }
    out
}

// ==================== native dialect (single-pipe DSML) ===================
// Markers: |DSML| or ｜｜DSML｜｜ (1-2 pipes each side, either pipe char).

fn is_dsml_marker_end(u: &[u16], j: usize) -> Option<usize> {
    // Native dialect markers are exactly two literals (case-insensitive):
    //   |DSML|  (single ASCII pipes)  or  ｜｜DSML｜｜  (double full-width pipes)
    // NOT the loose 1-2-pipe form — that is the normalize markup dialect.
    let a = u16s("|DSML|");
    let f = u16s("｜｜DSML｜｜");
    if j + a.len() <= u.len() && units_eq_icase(&u[j..j + a.len()], &a) {
        return Some(j + a.len());
    }
    if j + f.len() <= u.len() && units_eq_icase(&u[j..j + f.len()], &f) {
        return Some(j + f.len());
    }
    None
}

/// NATIVE_TOOL_CALL_TOKEN_RE — two literal token spellings (ascii + fullwidth).
/// <\|tool_call_begin\|> or <｜tool▁call▁begin｜> ... argument_begin/end ... end
const ASCII_BEGIN: &str = "<|tool_call_begin|>";
const FW_BEGIN: &str = "<｜tool▁call▁begin｜>";
const ASCII_ARG_B: &str = "<|tool_call_argument_begin|>";
const FW_ARG_B: &str = "<｜tool▁call▁argument▁begin｜>";
const ASCII_ARG_E: &str = "<|tool_call_argument_end|>";
const FW_ARG_E: &str = "<｜tool▁call▁argument▁end｜>";
const ASCII_END: &str = "<|tool_call_end|>";
const FW_END: &str = "<｜tool▁call▁end｜>";

fn match_token(u: &[u16], i: usize, ascii: &str, fw: &str) -> Option<usize> {
    let a = u16s(ascii);
    let f = u16s(fw);
    if units_eq(&u[i.min(u.len())..(i + a.len()).min(u.len())], &a) && i + a.len() <= u.len() {
        return Some(i + a.len());
    }
    if units_eq(&u[i.min(u.len())..(i + f.len()).min(u.len())], &f) && i + f.len() <= u.len() {
        return Some(i + f.len());
    }
    None
}
/// [\s\n]* — JS \s already includes \n
fn skip_ws_nl(u: &[u16], i: usize) -> usize {
    skip_ws(u, i)
}

/// returns (name_end→argStart..) — scan for begin token then fields
fn native_token_at(u: &[u16], from: usize) -> Option<(usize, usize, usize, usize, usize, usize)> {
    // returns (match_start, name_start, name_end, args_body_start, args_body_end, match_end)
    let mut i = from;
    while i < u.len() {
        if u[i] == b'<' as u16 {
            let b_end = match_token(u, i, ASCII_BEGIN, FW_BEGIN);
            if let Some(be) = b_end {
                // [\s\n]* then name [^<\s]+ then [\s\n]* then arg_begin
                let ns = skip_ws_nl(u, be);
                let mut ne = ns;
                while ne < u.len() && u[ne] != b'<' as u16 && !is_js_ws(u[ne]) {
                    ne += 1;
                }
                if ne > ns {
                    let ab = skip_ws_nl(u, ne);
                    if let Some(abe) = match_token(u, ab, ASCII_ARG_B, FW_ARG_B) {
                        // lazy args to arg_end
                        if let Some(ae) = find_token_fwd(u, abe, ASCII_ARG_E, FW_ARG_E) {
                            let Some(ae_end) = match_token(u, ae, ASCII_ARG_E, FW_ARG_E) else {
                                i += 1;
                                continue;
                            };
                            let ee = skip_ws_nl(u, ae_end);
                            if let Some(ene) = match_token(u, ee, ASCII_END, FW_END) {
                                return Some((i, ns, ne, abe, ae, ene));
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}
fn find_token_fwd(u: &[u16], from: usize, ascii: &str, fw: &str) -> Option<usize> {
    let mut i = from;
    let a = u16s(ascii);
    let f = u16s(fw);
    while i + a.len().min(f.len()) <= u.len().max(a.len()).max(f.len()) && i < u.len() {
        if i + a.len() <= u.len() && units_eq(&u[i..i + a.len()], &a) {
            return Some(i);
        }
        if i + f.len() <= u.len() && units_eq(&u[i..i + f.len()], &f) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// DSML_INVOKE_RE: <marker>invoke\b(attrs)>(body)</marker>invoke\s*>
/// marker = |DSML| or ｜｜DSML｜｜ — is_dsml_marker_end handles both.
fn dsml_invoke_at(u: &[u16], from: usize) -> Option<(usize, Vec<u16>, usize, usize, usize)> {
    // returns (start, attrs, body_start, body_end, end)
    let mut i = from;
    while i + 1 < u.len() {
        if u[i] == b'<' as u16
            && let Some(me) = is_dsml_marker_end(u, i + 1)
            && lit_at_icase(u, me, "invoke")
        {
            let after = me + 6;
            if after >= u.len() || !is_word_u16(u[after]) {
                // \b ok → attrs [^>]* to '>'
                let mut g = after;
                while g < u.len() && u[g] != b'>' as u16 {
                    g += 1;
                }
                if g < u.len() {
                    let attrs = u[after..g].to_vec();
                    let bs = g + 1;
                    // lazy body to </marker>invoke\s*>
                    if let Some((be, e)) = native_invoke_close_at(u, bs) {
                        return Some((i, attrs, bs, be, e));
                    }
                    // no close → whole regex fails; JS continues scan at i+1
                }
            }
        }
        i += 1;
    }
    None
}
fn native_invoke_close_at(u: &[u16], from: usize) -> Option<(usize, usize)> {
    let mut p = from;
    while p + 1 < u.len() {
        if u[p] == b'<' as u16
            && p + 1 < u.len()
            && u[p + 1] == b'/' as u16
            && let Some(me) = is_dsml_marker_end(u, p + 2)
            && lit_at_icase(u, me, "invoke")
        {
            let gt = skip_ws(u, me + 6);
            if gt < u.len() && u[gt] == b'>' as u16 {
                return Some((p, gt + 1));
            }
        }
        p += 1;
    }
    None
}

/// DSML_PARAMETER_RE over body: <marker>parameter\b(attrs)>(body)
///   (?:</marker>parameter\s*>|<marker>parameter\s*>)
fn dsml_parameter_next(u: &[u16], from: usize) -> Option<(usize, Vec<u16>, usize, usize, usize)> {
    let mut i = from;
    while i + 1 < u.len() {
        if u[i] == b'<' as u16
            && let Some(me) = is_dsml_marker_end(u, i + 1)
            && lit_at_icase(u, me, "parameter")
        {
            let after = me + 9;
            if after >= u.len() || !is_word_u16(u[after]) {
                let mut g = after;
                while g < u.len() && u[g] != b'>' as u16 {
                    g += 1;
                }
                if g < u.len() {
                    let attrs = u[after..g].to_vec();
                    let bs = g + 1;
                    // body lazy to first terminator:
                    //   </marker>parameter\s*>  OR  <marker>parameter\s*>
                    if let Some((be, e)) = dsml_parameter_close_at(u, bs) {
                        return Some((i, attrs, bs, be, e));
                    }
                }
            }
        }
        i += 1;
    }
    None
}
fn dsml_parameter_close_at(u: &[u16], from: usize) -> Option<(usize, usize)> {
    let mut p = from;
    while p + 1 < u.len() {
        if u[p] == b'<' as u16 {
            // alt1: </marker>parameter\s*>
            if p + 1 < u.len()
                && u[p + 1] == b'/' as u16
                && let Some(me) = is_dsml_marker_end(u, p + 2)
                && lit_at_icase(u, me, "parameter")
            {
                let gt = skip_ws(u, me + 9);
                if gt < u.len() && u[gt] == b'>' as u16 {
                    return Some((p, gt + 1));
                }
            }
            // alt2: <marker>parameter\s*>
            if let Some(me) = is_dsml_marker_end(u, p + 1)
                && lit_at_icase(u, me, "parameter")
            {
                let gt = skip_ws(u, me + 9);
                if gt < u.len() && u[gt] == b'>' as u16 {
                    return Some((p, gt + 1));
                }
            }
        }
        p += 1;
    }
    None
}

/// DSML_TOKEN_RE.test — full pattern: open <MARK kind[^>]*> ... </MARK kind\s*>
fn dsml_token_test(u: &[u16]) -> bool {
    let kinds = ["calls", "call", "invoke", "parameter"];
    let mut i = 0;
    while i + 1 < u.len() {
        if u[i] == b'<' as u16
            && let Some(me) = is_dsml_marker_end(u, i + 1)
        {
            for w in kinds {
                if lit_at_icase(u, me, w) {
                    let after = me + w.len();
                    if after < u.len() && is_word_u16(u[after]) {
                        continue;
                    }
                    // [^>]* then '>'
                    let mut g = after;
                    while g < u.len() && u[g] != b'>' as u16 {
                        g += 1;
                    }
                    if g >= u.len() {
                        continue;
                    }
                    // need a later close: </MARK kind\s*>
                    if dsml_token_close_exists(u, g + 1) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}
fn dsml_token_close_exists(u: &[u16], from: usize) -> bool {
    let mut p = from;
    while p + 1 < u.len() {
        if u[p] == b'<' as u16
            && u[p + 1] == b'/' as u16
            && let Some(me) = is_dsml_marker_end(u, p + 2)
        {
            for w in ["calls", "call", "invoke", "parameter"] {
                if lit_at_icase(u, me, w) {
                    let gt = skip_ws(u, me + w.len());
                    if gt < u.len() && u[gt] == b'>' as u16 {
                        return true;
                    }
                }
            }
        }
        p += 1;
    }
    false
}

/// /<(?:(?:\|tool_call_)|(?:｜tool▁call▁))/ — ascii or fw tool_call token
fn tool_call_token_test(u: &[u16]) -> bool {
    let a = u16s("<|tool_call_");
    let f = u16s("<｜tool▁call▁");
    find_subslice(u, &a, 0).is_some() || find_subslice(u, &f, 0).is_some()
}

/// wrapperRe: <marker>calls\s*>[\s\S]*?</marker>calls\s*>
fn dsml_wrapper_at(u: &[u16], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 1 < u.len() {
        if u[i] == b'<' as u16
            && let Some(me) = is_dsml_marker_end(u, i + 1)
            && lit_at_icase(u, me, "calls")
        {
            let gt = skip_ws(u, me + 5);
            if gt < u.len() && u[gt] == b'>' as u16 {
                let bs = gt + 1;
                // lazy to </marker>calls\s*>
                let mut p = bs;
                while p + 1 < u.len() {
                    if u[p] == b'<' as u16
                        && u[p + 1] == b'/' as u16
                        && let Some(me2) = is_dsml_marker_end(u, p + 2)
                        && lit_at_icase(u, me2, "calls")
                    {
                        let gt2 = skip_ws(u, me2 + 5);
                        if gt2 < u.len() && u[gt2] == b'>' as u16 {
                            return Some((i, gt2 + 1));
                        }
                    }
                    p += 1;
                }
                return None;
            }
        }
        i += 1;
    }
    None
}

// ---- native collectors ----

fn trim_units(u: &[u16]) -> Vec<u16> {
    js_trim_units(u)
}

/// JSON.stringify(normalized) for arguments — js_json_stringify.
fn call_obj(id_seed: &[u16], n: usize, name: &[u16], args_json: &str) -> Value {
    // {id: `${idSeed}_${n}`, type:"function", function:{name, arguments}}
    let mut f = Map::new();
    js_set_prop(&mut f, "name", val_of(name));
    js_set_prop(&mut f, "arguments", Value::String(args_json.to_string()));
    let mut o = Map::new();
    let mut idu = id_seed.to_vec();
    idu.push(b'_' as u16);
    idu.extend(js_values::js::number_to_string(n as f64).encode_utf16());
    js_set_prop(&mut o, "id", val_of(&idu));
    js_set_prop(&mut o, "type", Value::String("function".into()));
    js_set_prop(&mut o, "function", Value::Object(f));
    Value::Object(o)
}

fn collect_native_tool_call_tokens(
    u: &[u16],
    id_seed: &[u16],
    requested: &Value,
    tools: &Value,
    calls: &mut Vec<Value>,
    ranges: &mut Vec<(usize, usize)>,
) -> Result<(), String> {
    let mut pos = 0;
    while let Some((s, ns, ne, abs, ae, e)) = native_token_at(u, pos) {
        pos = e;
        let name_raw = &u[ns..ne];
        // resolveRequestedToolName(name, requested) — returns falsy→skip
        let resolved_v = wt::resolve_requested_tool_name(val_of(name_raw), requested.clone())?;
        if !js_truthy(&resolved_v) {
            continue;
        }
        let resolved = js_values::js::string_units(&resolved_v).unwrap_or_default();
        let args_u = trim_units(&u[abs..ae]);
        let _args_str = units_str(&args_u);
        let parsed = js_parse_or_null(&args_u);
        let parsed = match parsed {
            Some(v)
                if js_typeof(&v) == "object" && !matches!(v, Value::Array(_)) && !v.is_null() =>
            {
                v
            }
            _ => continue,
        };
        let normalized = normalize_deep_seek_native_arguments(parsed, &resolved, tools)?;
        let args_json = js_stringify(&normalized)?;
        calls.push(call_obj(id_seed, calls.len(), &resolved, &args_json));
        ranges.push((s, e));
    }
    Ok(())
}

fn collect_dsml_invoke_parameters(body: &[u16]) -> Result<(Map<String, Value>, bool), String> {
    let mut args = Map::new();
    let mut found = false;
    let mut pos = 0;
    while let Some((_s, attrs, bs, be, e)) = dsml_parameter_next(body, pos) {
        pos = e;
        let Some(name) = get_attr(&attrs, "name") else {
            continue;
        };
        let name_s = units_str(&name);
        let raw = trim_units(&body[bs..be]);
        let val = match js_parse_or_null(&raw) {
            Some(v) => v,
            None => val_of(&raw),
        };
        js_set_prop(&mut args, &name_s, val);
        found = true;
    }
    Ok((args, found))
}

fn collect_dsml_invoke_calls(
    u: &[u16],
    id_seed: &[u16],
    requested: &Value,
    tools: &Value,
    calls: &mut Vec<Value>,
    ranges: &mut Vec<(usize, usize)>,
) -> Result<(), String> {
    let mut pos = 0;
    while let Some((s, attrs, bs, be, e)) = dsml_invoke_at(u, pos) {
        pos = e;
        let name = get_attr(&attrs, "name");
        let resolved = match &name {
            Some(n) => {
                let r = wt::resolve_requested_tool_name(val_of(n), requested.clone())?;
                if js_truthy(&r) {
                    js_values::js::string_units(&r)
                } else {
                    None
                }
            }
            None => None,
        };
        let Some(resolved) = resolved else { continue };
        let body = &u[bs..be];
        let (args_map, found) = collect_dsml_invoke_parameters(body)?;
        if !found && !trim_units(body).is_empty() {
            continue;
        }
        let normalized =
            normalize_deep_seek_native_arguments(Value::Object(args_map), &resolved, tools)?;
        let args_json = js_stringify(&normalized)?;
        calls.push(call_obj(id_seed, calls.len(), &resolved, &args_json));
        ranges.push((s, e));
    }
    Ok(())
}

fn extend_ranges_for_dsml_wrapper(u: &[u16], ranges: &mut Vec<(usize, usize)>) {
    let mut pos = 0;
    while let Some((s, e)) = dsml_wrapper_at(u, pos) {
        pos = e;
        if ranges.iter().any(|&(rs, re)| rs >= s && re <= e) {
            ranges.push((s, e));
        }
    }
}

/// normalizeDeepSeekNativeArguments — schema-guided string coercion.
fn normalize_deep_seek_native_arguments(
    mut args: Value,
    name: &[u16],
    tools: &Value,
) -> Result<Value, String> {
    // tool = tools.find(t => t?.function?.name === name)
    let mut props: Option<&Map<String, Value>> = None;
    if let Value::Array(ts) = tools {
        for t in ts {
            let f = safe_prop(t, "function");
            let fname = f.and_then(|fv| safe_prop(fv, "name"));
            if let Some(n) = fname
                && js_typeof(n) == "string"
                && js_values::js::string_units(n).unwrap_or_default() == name
            {
                if let Some(fv) = f
                    && let Some(p) = safe_prop(fv, "parameters")
                    && let Some(pr) = safe_prop(p, "properties")
                    && let Value::Object(m) = pr
                {
                    props = Some(m);
                }
                break;
            }
        }
    }
    let Some(props) = props else { return Ok(args) };
    if let Value::Object(am) = &mut args {
        // Object.entries(args) — JS key order; mutate values
        for (k, v) in am.iter_mut() {
            let pt = props.get(k);
            // properties[key]?.type === "string" && typeof value !== "string"
            let is_str_type = pt
                .and_then(|p| safe_prop(p, "type"))
                .map(|t| {
                    js_typeof(t) == "string"
                        && js_values::js::string_units(t).unwrap_or_default() == u16s("string")
                })
                .unwrap_or(false);
            if is_str_type && js_typeof(v) != "string" {
                *v = Value::String(js_stringify(v)?);
            }
        }
    }
    Ok(args)
}

// ---- block pairing + schema map ----

#[derive(Clone)]
struct ToolTok {
    start: usize,
    end: usize,
    closing: bool,
    suffix: Vec<u16>,
    attrs: Vec<u16>,
}
struct ToolBlock {
    open: ToolTok,
    close: ToolTok,
    inner_start: usize,
    inner_end: usize,
}

fn pair_tool_blocks(tokens: &[ToolTok], text_len: usize) -> Vec<ToolBlock> {
    let mut blocks = Vec::new();
    let mut stack: Vec<ToolTok> = Vec::new();
    for tok in tokens {
        if !tok.closing {
            stack.push(tok.clone());
            continue;
        }
        if let Some(open) = stack.pop() {
            let is_ = open.end;
            blocks.push(ToolBlock {
                open,
                close: tok.clone(),
                inner_start: is_,
                inner_end: tok.start,
            });
        }
    }
    for open in stack {
        let synthetic = ToolTok {
            start: text_len,
            end: text_len,
            closing: true,
            suffix: vec![],
            attrs: vec![],
        };
        blocks.push(ToolBlock {
            open: open.clone(),
            close: synthetic,
            inner_start: open.end,
            inner_end: text_len,
        });
    }
    blocks
}

/// schemaMap: Vec<(name_units, BTreeSet<String>)> — JS Map preserves insertion;
/// keys are fn.name values (strings in practice).
fn build_schema_param_map(tools: &Value) -> Vec<(Vec<u16>, std::collections::BTreeSet<String>)> {
    let mut out: Vec<(Vec<u16>, std::collections::BTreeSet<String>)> = Vec::new();
    if let Value::Array(ts) = tools {
        for t in ts {
            let Some(f) = safe_prop(t, "function") else {
                continue;
            };
            let Some(n) = safe_prop(f, "name") else {
                continue;
            };
            if !js_truthy(n) {
                continue;
            }
            if js_typeof(n) != "string" {
                continue;
            } // fn.name non-string edge: JS Map key would be number — unreachable via wire JSON names; documented
            let name_u = js_values::js::string_units(n).unwrap_or_default();
            let mut keys = std::collections::BTreeSet::new();
            if let Some(p) = safe_prop(f, "parameters")
                && let Some(pr) = safe_prop(p, "properties")
                && let Value::Object(m) = pr
            {
                for k in js_object_keys(m) {
                    keys.insert(k);
                }
            }
            // JS Map.set overwrites same-name entries keeping FIRST position
            if let Some(e) = out.iter_mut().find(|(nm, _)| *nm == name_u) {
                e.1 = keys;
            } else {
                out.push((name_u, keys));
            }
        }
    }
    out
}

// ---- DSML_ANY_TAG_RE strip (inside <tool> inner) ----
/// </?MARK\s*(calls|invoke|parameter)\b[^>]*>|<MARK\s*/\s*(calls|invoke|parameter)\s*>
fn strip_dsml_any_tag(u: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    'outer: while i < u.len() {
        if u[i] == b'<' as u16 {
            // alt1: </?MARK\s*(kinds)\b[^>]*>
            {
                let j = i + 1;
                let _ = j;
                let mut jj = i + 1;
                if jj < u.len() && u[jj] == b'/' as u16 {
                    jj += 1;
                }
                if let Some(me) = dsml_mark_at(u, jj) {
                    let k = skip_ws(u, me);
                    let mut matched = false;
                    for kind in ["calls", "invoke", "parameter"] {
                        if lit_at_icase(u, k, kind) {
                            let after = k + kind.len();
                            if after < u.len() && !is_word_u16(u[after]) {
                                matched = true;
                                break;
                            }
                            if after >= u.len() {
                                matched = true;
                                break;
                            }
                        }
                    }
                    if matched {
                        // [^>]* then '>'
                        let mut g = k;
                        while g < u.len() && u[g] != b'>' as u16 {
                            g += 1;
                        }
                        if g < u.len() {
                            i = g + 1;
                            continue;
                        }
                    }
                }
            }
            // alt2: <MARK\s*/\s*(kinds)\s*>
            {
                if let Some(me) = dsml_mark_at(u, i + 1) {
                    let mut k = skip_ws(u, me);
                    if k < u.len() && u[k] == b'/' as u16 {
                        k = skip_ws(u, k + 1);
                        for kind in ["calls", "invoke", "parameter"] {
                            if lit_at_icase(u, k, kind) {
                                let gt = skip_ws(u, k + kind.len());
                                if gt < u.len() && u[gt] == b'>' as u16 {
                                    i = gt + 1;
                                    continue 'outer;
                                }
                            }
                        }
                    }
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    out
}

// ---- native orchestration + content cleanup ----

struct NativeResult {
    content: Vec<u16>,
    tool_calls: Option<Vec<Value>>,
    recognized: bool,
}

fn parse_native_deep_seek_calls(
    u: &[u16],
    id_seed: &[u16],
    tools: &Value,
) -> Result<NativeResult, String> {
    let requested = wt::get_requested_tool_names(tools.clone())?;
    let mut calls: Vec<Value> = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    collect_native_tool_call_tokens(u, id_seed, &requested, tools, &mut calls, &mut ranges)?;
    collect_dsml_invoke_calls(u, id_seed, &requested, tools, &mut calls, &mut ranges)?;
    if !calls.is_empty() {
        extend_ranges_for_dsml_wrapper(u, &mut ranges);
    }
    let recognized = dsml_token_test(u) || tool_call_token_test(u);
    if calls.is_empty() {
        return Ok(NativeResult {
            content: u.to_vec(),
            tool_calls: None,
            recognized,
        });
    }
    let content = wt::strip_ranges(
        val_of(u),
        Value::Array(
            ranges
                .iter()
                .map(|&(s, e)| {
                    let mut m = Map::new();
                    js_set_prop(&mut m, "start", js_values::js::number(s as f64));
                    js_set_prop(&mut m, "end", js_values::js::number(e as f64));
                    Value::Object(m)
                })
                .collect(),
        ),
    )?;
    // strip_ranges returns Value (string) — convert back to units
    let content_u = js_values::js::string_units(&content).unwrap_or_default();
    Ok(NativeResult {
        content: content_u,
        tool_calls: Some(calls),
        recognized,
    })
}

/// content cleanup replaces (lines 937-941)
fn content_cleanup(u: &[u16]) -> Vec<u16> {
    // /<parameter\b[^>]*>[\s\S]*?(?:<\/parameter>|$)/gi → ""
    let mut t = strip_parameter_blocks(u);
    // /<\/?(?:parameter|invoke|tool|calls|tool_calls|function_calls)\b[^>]*>/gi → ""
    t = strip_toolish_tags(&t);
    // /\n{3,}/g → "\n\n"
    t = collapse_newlines(&t);
    trim_u(&t)
}

fn strip_parameter_blocks(u: &[u16]) -> Vec<u16> {
    // find <parameter\b ... > then lazy to </parameter> or END
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    'outer: while i < u.len() {
        if u[i] == b'<' as u16 && lit_at_icase(u, i + 1, "parameter") {
            let after = i + 1 + 9;
            if after >= u.len() || !is_word_u16(u[after]) {
                // find '>' then optional </parameter>
                let mut g = after;
                while g < u.len() && u[g] != b'>' as u16 {
                    g += 1;
                }
                if g < u.len() {
                    let mut e = g + 1;
                    if let Some(c) = find_param_close(u, e) {
                        e = c + 12;
                    } else {
                        e = u.len();
                    }
                    i = e;
                    continue 'outer;
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    out
}

fn strip_toolish_tags(u: &[u16]) -> Vec<u16> {
    // <\/?(parameter|invoke|tool|calls|tool_calls|function_calls)\b[^>]*>
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    'outer: while i < u.len() {
        if u[i] == b'<' as u16 {
            let mut j = i + 1;
            if j < u.len() && u[j] == b'/' as u16 {
                j += 1;
            }
            for tag in [
                "parameter",
                "invoke",
                "tool",
                "calls",
                "tool_calls",
                "function_calls",
            ] {
                let t = u16s(tag);
                // 'tool' is prefix of 'tool_calls' — regex alternation order
                // tries parameter|invoke|tool|calls|tool_calls|function_calls;
                // 'tool' before 'tool_calls' BUT \b after group? No \b in pattern
                // — it's \b right after the group: (?:...)\b[^>]*> — wait source:
                // /<\/?(?:parameter|invoke|tool|calls|tool_calls|function_calls)\b[^>]*>/gi
                // 'tool' would match 'tool_calls'? After 'tool' comes '_', \b fails
                // (both word chars) → backtrack tries 'tool_calls' → matches.
                if lit_at_icase(u, j, tag) {
                    let after = j + t.len();
                    if after < u.len() && is_word_u16(u[after]) {
                        continue;
                    }
                    // [^>]* then '>'
                    let mut g = after;
                    while g < u.len() && u[g] != b'>' as u16 {
                        g += 1;
                    }
                    if g < u.len() {
                        i = g + 1;
                        continue 'outer;
                    }
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    out
}

fn collapse_newlines(u: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    while i < u.len() {
        if u[i] == b'\n' as u16 {
            let mut j = i;
            while j < u.len() && u[j] == b'\n' as u16 {
                j += 1;
            }
            if j - i >= 3 {
                out.push(b'\n' as u16);
                out.push(b'\n' as u16);
            } else {
                out.extend(u[i..j].iter().copied());
            }
            i = j;
        } else {
            out.push(u[i]);
            i += 1;
        }
    }
    out
}

// ============================ public functions ============================

/// serializeDeepSeekToolPrompt(tools, nonce) — nonce via entropy arg.
pub fn serialize_deep_seek_tool_prompt_value(
    tools: Value,
    entropy: Value,
) -> Result<Value, String> {
    // !Array.isArray(tools) || tools.length === 0 → ""
    match &tools {
        Value::Array(a) if !a.is_empty() => {}
        _ => return Ok(Value::String(String::new())),
    }
    // const nonce = entropy?.nonce ?? ""; if (!nonce) return ""
    let nonce_v = if loose_null(&entropy) {
        Value::String(String::new())
    } else {
        match safe_prop(&entropy, "nonce") {
            Some(v) => v.clone(),
            None => Value::Null,
        }
    };
    let nonce_v = if loose_null(&nonce_v) {
        Value::String(String::new())
    } else {
        nonce_v
    };
    if !js_truthy(&nonce_v) {
        return Ok(Value::String(String::new()));
    }
    let nonce_u = js_to_string_units(&nonce_v)?;
    let mut lines: Vec<Vec<u16>> = Vec::new();
    if let Value::Array(ts) = &tools {
        for t in ts {
            let Some(f) = safe_prop(t, "function") else {
                continue;
            };
            let Some(name) = safe_prop(f, "name") else {
                continue;
            };
            if !js_truthy(name) {
                continue;
            }
            let name_s = js_to_string_units(name)?;
            let desc = match safe_prop(f, "description") {
                Some(d)
                    if js_typeof(d) == "string"
                        && !js_values::js::string_units(d)
                            .unwrap_or_default()
                            .is_empty() =>
                {
                    js_values::js::string_units(d).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            // params JSON — try/catch → ""
            let params = (|| -> Result<Vec<u16>, String> {
                let schema_v = safe_prop(f, "parameters")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let schema = as_record_js(&schema_v);
                let properties = schema
                    .and_then(|s| s.get("properties"))
                    .and_then(as_record_js);
                let mut required: Vec<Vec<u16>> = Vec::new();
                if let Some(s) = schema
                    && let Some(Value::Array(r)) = s.get("required")
                {
                    for v in r {
                        if js_typeof(v) == "string" {
                            required.push(js_values::js::string_units(v).unwrap_or_default());
                        }
                    }
                }
                // nonceBoundSchema = schema ? {...schema, properties:{...props,_nonce:{...}}, required:[...new Set([...req,"_nonce"])]} : fn.parameters
                let bound = if let Some(sc) = schema {
                    let mut b = sc.clone();
                    // properties spread
                    let mut props_map = Map::new();
                    if let Some(p) = properties {
                        for (k, v) in p {
                            js_set_prop(&mut props_map, k, v.clone());
                        }
                    }
                    let mut nonce_prop = Map::new();
                    js_set_prop(&mut nonce_prop, "type", Value::String("string".into()));
                    js_set_prop(&mut nonce_prop, "const", nonce_v.clone());
                    js_set_prop(&mut props_map, "_nonce", Value::Object(nonce_prop));
                    js_set_prop(&mut b, "properties", Value::Object(props_map));
                    // required dedup (SameValueZero on strings) + _nonce
                    let mut seen: Vec<Vec<u16>> = Vec::new();
                    let mut req_vals: Vec<Value> = Vec::new();
                    for r in required {
                        if !seen.contains(&r) {
                            seen.push(r.clone());
                            req_vals.push(val_of(&r));
                        }
                    }
                    if !seen.iter().any(|s| *s == u16s("_nonce")) {
                        req_vals.push(Value::String("_nonce".into()));
                    }
                    js_set_prop(&mut b, "required", Value::Array(req_vals));
                    Value::Object(b)
                } else {
                    schema_v.clone()
                };
                if js_truthy(&bound) {
                    let s = js_stringify(&bound)?;
                    Ok(s.encode_utf16().collect())
                } else {
                    Ok(Vec::new())
                }
            })();
            let params_u = params.unwrap_or_default();
            let mut line = u16s("- ");
            line.extend(name_s.iter().copied());
            if !desc.is_empty() {
                line.extend(u16s(": ").iter().copied());
                line.extend(desc.iter().copied());
            }
            if !params_u.is_empty() {
                line.extend(u16s("\n  parameters: ").iter().copied());
                line.extend(params_u.iter().copied());
            }
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return Ok(Value::String(String::new()));
    }
    // join template — build full prompt as units
    let mut out: Vec<u16> = Vec::new();
    let push = |out: &mut Vec<u16>, s: &str| out.extend(u16s(s).iter().copied());
    push(
        &mut out,
        "You can call tools. To call a tool, output ONLY this exact block (no markdown fence):\n<tool>{\"name\": \"<tool_name>\", \"arguments\": { ... }, \"_nonce\": \"",
    );
    out.extend(nonce_u.iter().copied());
    push(
        &mut out,
        "\"}</tool>\nRules:\n- Use exactly <tool>...</tool>. Do NOT use <tool:name>, <tool_call>, <name>, <parameter>, id=/name= attributes, <｜｜DSML｜｜> markers, or code fences.\n- Include the secret binding \"_nonce\": \"",
    );
    out.extend(nonce_u.iter().copied());
    push(
        &mut out,
        "\" exactly as shown.\n- \"name\" must be one of the tools below; \"arguments\" must be a JSON object.\n- When a tool is needed, emit the <tool> block instead of only describing the plan.\n- Emit one <tool> block per call; you may put several blocks back to back.\n- If your runtime forces DSML instead, every DSML invoke MUST include this exact binding:\n<｜｜DSML｜｜ parameter name=\"_nonce\" string=\"true\">",
    );
    out.extend(nonce_u.iter().copied());
    push(
        &mut out,
        "</｜｜DSML｜｜ parameter>\n  A DSML invoke without that binding is invalid and will be rejected.\n- If no tool is needed, just answer normally without any <tool> block.\n\nAvailable tools:",
    );
    for l in &lines {
        out.push(b'\n' as u16);
        out.extend(l.iter().copied());
    }
    // JS join("\n") — each array element separated by \n; my pushes replicate
    Ok(js_values::js::utf16_string(&out))
}

/// extractText(content)
fn extract_text(content: &Value) -> Result<Vec<u16>, String> {
    if let Value::Array(items) = content {
        let mut parts: Vec<Vec<u16>> = Vec::new();
        for item in items {
            // item?.type === "text"
            let is_text = safe_prop(item, "type")
                .map(|t| {
                    js_typeof(t) == "string"
                        && js_values::js::string_units(t).unwrap_or_default() == u16s("text")
                })
                .unwrap_or(false);
            if !is_text {
                continue;
            }
            // item?.text ?? "" — then join does ToString on each element
            let t = safe_prop(item, "text")
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if loose_null(&t) {
                parts.push(Vec::new());
            } else {
                parts.push(js_to_string_units(&t)?);
            }
        }
        // join("\n")
        let mut out = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                out.push(b'\n' as u16);
            }
            out.extend(p.iter().copied());
        }
        return Ok(out);
    }
    if loose_null(content) {
        return Ok(Vec::new());
    }
    js_to_string_units(content)
}

/// /!\[.*?\]\(.*?\)/g — '.' excludes \n \r \u2028 \u2029
fn strip_image_md(u: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(u.len());
    let mut i = 0;
    'outer: while i < u.len() {
        if u[i] == b'!' as u16 && i + 1 < u.len() && u[i + 1] == b'[' as u16 {
            // lazy .*? to '](' ... ')' — implement: find ']' then '(' lazily
            // regex: !\[ .*? \] \( .*? \) — first ']' then first '(' then lazy to ')'
            // Actually pattern is sequential: ! \[ (.*?) \] \( (.*?) \)
            // lazy group1 = minimal chars (no \n etc) until ']('
            let mut j = i + 2;
            // find "](" — but group1 lazy stops at first ']' followed by '('
            loop {
                // scan for ']' not crossing line terminators
                while j < u.len() && u[j] != b']' as u16 {
                    if matches!(u[j], 0x0A | 0x0D | 0x2028 | 0x2029) {
                        break;
                    }
                    j += 1;
                }
                if j >= u.len() || matches!(u[j], 0x0A | 0x0D | 0x2028 | 0x2029) {
                    break;
                }
                if j + 1 < u.len() && u[j + 1] == b'(' as u16 {
                    break;
                }
                j += 1;
            }
            if j + 1 < u.len() && u[j] == b']' as u16 && u[j + 1] == b'(' as u16 {
                // group2 lazy to first ')' (no line terminators)
                let mut k = j + 2;
                while k < u.len() && u[k] != b')' as u16 {
                    if matches!(u[k], 0x0A | 0x0D | 0x2028 | 0x2029) {
                        break;
                    }
                    k += 1;
                }
                if k < u.len() && u[k] == b')' as u16 {
                    i = k + 1;
                    continue 'outer;
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    out
}

/// buildToolConversationPrompt(messages, toolSystemPrompt)
pub fn build_tool_conversation_prompt_value(
    messages: Value,
    tool_system_prompt: Value,
) -> Result<Value, String> {
    let mut system_parts: Vec<Vec<u16>> = Vec::new();
    if js_truthy(&tool_system_prompt) {
        system_parts.push(js_to_string_units(&tool_system_prompt)?);
    }
    let mut lines: Vec<Vec<u16>> = Vec::new();
    // callNameById: Vec<(Value key, Vec<u16> name)> — SameValueZero on primitives
    let mut call_name_by_id: Vec<(Value, Vec<u16>)> = Vec::new();
    let mut saw_tool_activity = false;
    let empty_arr = Value::Array(vec![]);
    let msgs: Vec<Value> = match &messages {
        Value::Array(a) => a.clone(),
        _ => js_for_of(&messages, "messages")?,
    };
    for m in &msgs {
        let role = safe_prop(m, "role");
        let role_s = role.and_then(|r| {
            if js_typeof(r) == "string" {
                js_values::js::string_units(r)
            } else {
                None
            }
        });
        match role_s.as_deref().map(units_str).as_deref() {
            Some("system") => {
                let t = trim_u(&extract_text(
                    safe_prop(m, "content").unwrap_or(&Value::Null),
                )?);
                if !t.is_empty() {
                    system_parts.push(t);
                }
            }
            Some("user") => {
                let t = trim_u(&extract_text(
                    safe_prop(m, "content").unwrap_or(&Value::Null),
                )?);
                if !t.is_empty() {
                    let mut l = u16s("User: ");
                    l.extend(t.iter().copied());
                    lines.push(l);
                }
            }
            Some("assistant") => {
                let t = trim_u(&extract_text(
                    safe_prop(m, "content").unwrap_or(&Value::Null),
                )?);
                let calls = safe_prop(m, "tool_calls");
                let call_list: &[Value] = match calls {
                    Some(Value::Array(a)) => a,
                    _ => &[],
                };
                let _ = &empty_arr;
                let mut parts: Vec<Vec<u16>> = Vec::new();
                if !t.is_empty() {
                    parts.push(t);
                }
                for c in call_list {
                    // c?.function?.name
                    let fname = safe_prop(c, "function")
                        .and_then(|f| safe_prop(f, "name"))
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let name: Vec<u16> = if js_typeof(&fname) == "string" {
                        js_values::js::string_units(&fname).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let raw_args = safe_prop(c, "function")
                        .and_then(|f| safe_prop(f, "arguments"))
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let args_u: Vec<u16> = if js_typeof(&raw_args) == "string"
                        && !js_values::js::string_units(&raw_args)
                            .unwrap_or_default()
                            .is_empty()
                    {
                        js_values::js::string_units(&raw_args).unwrap_or_default()
                    } else {
                        let v = if loose_null(&raw_args) {
                            Value::Object(Map::new())
                        } else {
                            raw_args
                        };
                        js_stringify(&v)?.encode_utf16().collect()
                    };
                    // if (c?.id) callNameById.set(c.id, name)
                    if let Some(cid) = safe_prop(c, "id")
                        && js_truthy(cid)
                    {
                        // SameValueZero replace-or-append
                        if let Some(e) = call_name_by_id.iter_mut().find(|(k, _)| {
                            js_strict_eq(k, cid)
                                || (js_typeof(k) == "number"
                                    && js_typeof(cid) == "number"
                                    && js_values::js::as_number(k) == js_values::js::as_number(cid))
                        }) {
                            e.1 = name.clone();
                        } else {
                            call_name_by_id.push((cid.clone(), name.clone()));
                        }
                    }
                    // `<tool>{"name": ${JSON.stringify(name)}, "arguments": ${args}}</tool>`
                    let name_json = js_stringify(&val_of(&name))?;
                    let mut p = u16s("<tool>{\"name\": ");
                    p.extend(name_json.encode_utf16());
                    p.extend(u16s(", \"arguments\": ").iter().copied());
                    p.extend(args_u.iter().copied());
                    p.extend(u16s("}</tool>").iter().copied());
                    parts.push(p);
                    saw_tool_activity = true;
                }
                if !parts.is_empty() {
                    // parts.join("\n")
                    let mut joined = Vec::new();
                    for (i, p) in parts.iter().enumerate() {
                        if i > 0 {
                            joined.push(b'\n' as u16);
                        }
                        joined.extend(p.iter().copied());
                    }
                    let mut l = u16s("Assistant: ");
                    l.extend(joined.iter().copied());
                    lines.push(l);
                }
            }
            Some("tool") => {
                let t = trim_u(&extract_text(
                    safe_prop(m, "content").unwrap_or(&Value::Null),
                )?);
                let tcid = safe_prop(m, "tool_call_id")
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let mut name_v: Option<Vec<u16>> = None;
                if js_truthy(&tcid)
                    && let Some((_, n)) =
                        call_name_by_id.iter().find(|(k, _)| js_strict_eq(k, &tcid))
                {
                    name_v = Some(n.clone());
                }
                if name_v.is_none()
                    && let Some(mn) = safe_prop(m, "name")
                    && js_truthy(mn)
                {
                    name_v = js_values::js::string_units(mn).filter(|u| !u.is_empty());
                }
                let name_u = name_v.unwrap_or_else(|| u16s("tool"));
                let mut l = u16s("Tool result (");
                l.extend(name_u.iter().copied());
                l.extend(u16s("): ").iter().copied());
                if !t.is_empty() {
                    l.extend(t.iter().copied());
                } else {
                    l.extend(u16s("(no output)").iter().copied());
                }
                lines.push(l);
                saw_tool_activity = true;
            }
            _ => {}
        }
    }
    let mut parts: Vec<Vec<u16>> = Vec::new();
    if !system_parts.is_empty() {
        parts.push(join_units(&system_parts, &u16s("\n\n")));
    }
    if !lines.is_empty() {
        parts.push(join_units(&lines, &u16s("\n\n")));
    }
    if saw_tool_activity {
        parts.push(u16s("Continue the task using the tool results above. Do NOT repeat tool calls that already succeeded; perform the next step or give the final answer."));
    }
    let mut joined = join_units(&parts, &u16s("\n\n"));
    joined = strip_image_md(&joined);
    Ok(js_values::js::utf16_string(&joined))
}

fn join_units(parts: &[Vec<u16>], sep: &[u16]) -> Vec<u16> {
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend(sep.iter().copied());
        }
        out.extend(p.iter().copied());
    }
    out
}

/// parseDeepSeekToolCalls staged version.
/// Args: text, id_seed, requested_tools, entropy{nonce}, fork_dsml($undefined|{content,toolCalls,recognized})
/// Returns staged object per oracle.mjs contract.
pub fn parse_deep_seek_tool_calls_value(
    text: Value,
    id_seed: Value,
    requested_tools: Value,
    entropy: Value,
    fork_dsml: Value,
) -> Result<Value, String> {
    let nonce_u = js_values::js::string_units(
        &entropy
            .get("nonce")
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
    )
    .unwrap_or_default();
    let nonce_v = js_values::js::utf16_string(&nonce_u);
    let id_seed_u = if is_undef(&id_seed) {
        units("call")
    } else {
        js_to_string_units(&id_seed)?
    };

    // typeof text !== "string" || text.length === 0 → {content: text ?? "", toolCalls: null}
    if js_typeof(&text) != "string" {
        // `content: text ?? ""` — the ORIGINAL value passes through unstringified.
        let content_v = if loose_null(&text) {
            Value::String(String::new())
        } else {
            text.clone()
        };
        return Ok(staged_none(content_v));
    }
    let mut u = js_values::js::string_units(&text).unwrap_or_default();
    if u.is_empty() {
        return Ok(staged_none(val_of(&u)));
    }
    // text = text.replace(disclaimer, "")
    u = strip_trailing_disclaimer(&u);

    let requested = wt::get_requested_tool_names(requested_tools.clone())?;

    // dsml double-pipe
    let mut dsml_calls: Vec<DsmlCall> = Vec::new();
    let mut dsml_strip: Vec<(usize, usize)> = Vec::new();
    if has_dsml_tags(&u) {
        let (calls, strip) = parse_dsml_blocks(&u, &requested)?;
        if !calls.is_empty() {
            dsml_calls = calls;
            dsml_strip = strip;
        }
    }
    let dsml_active = !dsml_calls.is_empty();

    let fork_result: Option<(Vec<u16>, Vec<Value>, bool)> = None;
    if !dsml_active {
        // claims check
        let has_tag_block = tag_open_exists(&u, "tool") || {
            // /<tool:/ — '<tool' + ':'
            let mut found = false;
            let mut i = 0;
            while i + 6 <= u.len() && !found {
                if u[i] == b'<' as u16 && lit_at(&u, i + 1, "tool") {
                    let after = i + 5;
                    if after < u.len() && u[after] == b':' as u16 {
                        found = true;
                    }
                }
                i += 1;
            }
            found
        };
        // forkDsml staged input: $undefined → recognized=false
        let fork_recognized = marker(&fork_dsml, "recognized")
            .map(js_truthy)
            .unwrap_or(false)
            || (as_record_js(&fork_dsml)
                .map(|r| r.contains_key("recognized"))
                .unwrap_or(false)
                && js_truthy(safe_prop(&fork_dsml, "recognized").unwrap_or(&Value::Null)));
        let fork_calls_len = match safe_prop(&fork_dsml, "toolCalls") {
            Some(Value::Array(a)) => a.len(),
            _ => 0,
        };
        let claims = fork_calls_len > 0 || !has_tag_block;
        if fork_recognized && claims {
            // finalizeParsedToolCalls(text, forkDsml): {stage:"parsed", rawText:text,
            // content/toolCalls/recognized copied verbatim (recognized only if defined).
            let fc = safe_prop(&fork_dsml, "content")
                .cloned()
                .unwrap_or_else(|| val_of(&u));
            let ftc = safe_prop(&fork_dsml, "toolCalls")
                .cloned()
                .unwrap_or(Value::Null);
            let rec = safe_prop(&fork_dsml, "recognized")
                .filter(|r| !is_undef(r))
                .cloned();
            return Ok(staged_parsed(&u, fc, ftc, rec));
        }
        let _ = fork_result;
        // native
        let native = parse_native_deep_seek_calls(&u, &id_seed_u, &requested_tools)?;
        let native_claims = match &native.tool_calls {
            Some(c) => !c.is_empty() || !has_tag_block,
            None => !has_tag_block,
        };
        if native.recognized && native_claims {
            let tc = match native.tool_calls {
                Some(ca) => Value::Array(ca),
                None => Value::Null,
            };
            return Ok(staged_parsed(
                &u,
                val_of(&native.content),
                tc,
                Some(Value::Bool(native.recognized)),
            ));
        }
        u = normalize_deep_seek_markup(&u);
    }

    // tokenize + pair
    let tokens = tokenize_tool_tags(&u);
    let dsml_empty = !dsml_active;
    if tokens.is_empty() && dsml_empty {
        // No DeepSeek-specific tags — defer to the canonical webTools parser.
        let parsed = wt::parse_tool_calls_from_text(
            val_of(&u),
            val_of(&id_seed_u),
            requested_tools.clone(),
            None,
        )?;
        let content_v = safe_prop(&parsed, "content")
            .cloned()
            .unwrap_or(Value::Null);
        let tc_v = safe_prop(&parsed, "toolCalls")
            .cloned()
            .unwrap_or(Value::Null);
        // parsed.recognized is undefined for the canonical parser → omit.
        return Ok(staged_parsed(&u, content_v, tc_v, None));
    }

    let schema_map = build_schema_param_map(&requested_tools);
    let toks: Vec<ToolTok> = tokens
        .iter()
        .map(|t| ToolTok {
            start: t.0,
            end: t.1,
            closing: t.2,
            suffix: if t.3.is_empty() {
                Vec::new()
            } else {
                t.3.clone()
            },
            attrs: t.4.clone(),
        })
        .collect();
    let blocks = pair_tool_blocks(&toks, u.len());
    // isLeaf filter
    let mut leaf_idx: Vec<usize> = (0..blocks.len()).collect();
    leaf_idx.retain(|&bi| {
        let b = &blocks[bi];
        !blocks
            .iter()
            .enumerate()
            .any(|(oi, o)| oi != bi && o.open.start >= b.inner_start && o.close.end <= b.inner_end)
    });
    leaf_idx.sort_by_key(|&bi| blocks[bi].open.start);

    struct Found {
        start: usize,
        end: usize,
        name: Vec<u16>,
        args: Value,
    }
    let mut found: Vec<Found> = Vec::new();

    for &bi in &leaf_idx {
        let b = &blocks[bi];
        // tagName = open.suffix || getAttr(attrs,"name") || getAttr(attrs,"id") || ""
        let mut tag_name: Vec<u16> = Vec::new();
        if !b.open.suffix.is_empty() {
            tag_name = b.open.suffix.clone();
        } else if let Some(n) = get_attr(&b.open.attrs, "name") {
            tag_name = n;
        } else if let Some(i) = get_attr(&b.open.attrs, "id") {
            tag_name = i;
        }
        let inner_full = &u[b.inner_start.min(u.len())..b.inner_end.min(u.len())];
        let inner = strip_dsml_any_tag(inner_full);
        let Some((name_u, args_str)) = extract_call(&tag_name, &inner, &requested, &schema_map)?
        else {
            continue;
        };
        // nonce check
        if !nonce_u.is_empty() {
            let inner_str_v = val_of(&inner);
            if let Ok(v) = wt::parse_loose_json_object(inner_str_v)
                && js_typeof(&v) == "object"
                && let Some(nm) = safe_prop(&v, "name")
                && js_typeof(nm) == "string"
                && let Some(nonce_p) = safe_prop(&v, "_nonce")
                && !is_undef(nonce_p)
            {
                let eq = js_strict_eq(nonce_p, &nonce_v);
                if !eq {
                    continue;
                }
            }
        }
        // args_str is a Value (string) from to_arguments_string
        let args_v = if js_typeof(&args_str) == "string" {
            args_str.clone()
        } else {
            Value::String(units_str(
                &js_values::js::string_units(&args_str).unwrap_or_default(),
            ))
        };
        found.push(Found {
            start: b.open.start,
            end: b.close.end,
            name: name_u,
            args: args_v,
        });
    }

    // dsml calls → found
    if dsml_active {
        for d in &dsml_calls {
            let args_str = wt::to_arguments_string(Value::Object(d.args.clone()))?;
            found.push(Found {
                start: d.start,
                end: d.end,
                name: d.name.clone(),
                args: args_str,
            });
        }
    }

    if found.is_empty() {
        return Ok(staged_none(val_of(&u)));
    }
    found.sort_by_key(|f| f.start);
    // build toolCalls + acceptedRanges
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut accepted: Vec<(usize, usize)> = Vec::new();
    for f in &found {
        tool_calls.push(call_obj(
            &id_seed_u,
            tool_calls.len(),
            &f.name,
            &units_str(&js_values::js::string_units(&f.args).unwrap_or_default()),
        ));
        accepted.push((f.start, f.end));
    }
    let mut ranges: Vec<(usize, usize)> = accepted.clone();
    ranges.extend(dsml_strip.iter().copied());
    for t in &toks {
        let within = accepted
            .iter()
            .any(|&(rs, re)| t.start >= rs && t.end <= re);
        if !within {
            ranges.push((t.start, t.end));
        }
    }
    let content_v = wt::strip_ranges(
        val_of(&u),
        Value::Array(
            ranges
                .iter()
                .map(|&(s, e)| {
                    let mut m = Map::new();
                    js_set_prop(&mut m, "start", js_values::js::number(s as f64));
                    js_set_prop(&mut m, "end", js_values::js::number(e as f64));
                    Value::Object(m)
                })
                .collect(),
        ),
    )?;
    let mut content_u = js_values::js::string_units(&content_v).unwrap_or_default();
    content_u = content_cleanup(&content_u);
    // finalizeBoundCalls(text, {content, toolCalls}): {stage:"bound", rawText:text, ...}
    let mut m = Map::new();
    js_set_prop(&mut m, "stage", Value::String("bound".into()));
    js_set_prop(&mut m, "rawText", val_of(&u));
    js_set_prop(&mut m, "content", val_of(&content_u));
    js_set_prop(&mut m, "toolCalls", Value::Array(tool_calls));
    Ok(Value::Object(m))
}

/// {stage:"none", content, toolCalls:null} — no rawText/recognized (oracle contract).
fn staged_none(content_v: Value) -> Value {
    let mut m = Map::new();
    js_set_prop(&mut m, "stage", Value::String("none".into()));
    js_set_prop(&mut m, "content", content_v);
    js_set_prop(&mut m, "toolCalls", Value::Null);
    Value::Object(m)
}

/// finalizeParsedToolCalls(text, parsed): {stage:"parsed", rawText:text, content,
/// toolCalls, recognized?} — content/toolCalls/recognized verbatim.
fn staged_parsed(
    raw: &[u16],
    content_v: Value,
    tool_calls: Value,
    recognized: Option<Value>,
) -> Value {
    let mut m = Map::new();
    js_set_prop(&mut m, "stage", Value::String("parsed".into()));
    js_set_prop(&mut m, "rawText", val_of(raw));
    js_set_prop(&mut m, "content", content_v);
    js_set_prop(&mut m, "toolCalls", tool_calls);
    if let Some(r) = recognized {
        js_set_prop(&mut m, "recognized", r);
    }
    Value::Object(m)
}
