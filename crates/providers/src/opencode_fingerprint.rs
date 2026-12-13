#![forbid(unsafe_code)]

use serde_json::{Map, Value};

// `js`/`port` are pure (serde_json + js-bridge only) and always compiled —
// the typed API is built on `port`.
// ---- ToolAliasMap -------------------------------------------------------------

/// Rename map produced by [`conceal_fingerprint_tool_names`] and consumed by
/// [`retarget_tool_choice`], [`alias_history_tool_calls`] and
/// [`restore_tool_names`].
///
/// Mirrors the JS `Map` built during request-side tool concealment:
/// insertion-ordered `[(sent_name, original_name), …]` pairs. `insert`
/// overwrites an existing key like `Map.set` (first position kept, value
/// replaced). Keys/values are arbitrary JSON values because JS `Map` keys
/// are not restricted to strings (the port compares them with
/// SameValueZero semantics).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolAliasMap {
    entries: Vec<(Value, Value)>,
}

impl ToolAliasMap {
    /// Empty map — equivalent to passing `null`/`undefined`/empty `Map` to
    /// the JS functions (they all early-return on size 0).
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up `key` (plain-JSON equality; the port's internal lookups use
    /// the JS SameValueZero comparison on the wire form).
    pub fn get(&self, key: &Value) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// `Map.set` semantics: overwrite the value when `key` is already
    /// present (keeping its original position), else append.
    pub fn insert(&mut self, key: Value, value: Value) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            self.entries.push((key, value));
        }
    }

    /// Iterate `(key, value)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    /// Build from `(key, value)` pairs; later duplicates overwrite earlier
    /// ones like repeated `Map.set` calls.
    pub fn from_pairs<I>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (Value, Value)>,
    {
        let mut map = Self::new();
        for (k, v) in pairs {
            map.insert(k, v);
        }
        map
    }

    /// Wire form consumed by `src/port.rs` (`{"$map":[[k,v],…]}`).
    fn to_wire(&self) -> Value {
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|(k, v)| Value::Array(vec![k.clone(), v.clone()]))
            .collect();
        let mut o = Map::new();
        o.insert("$map".into(), Value::Array(entries));
        Value::Object(o)
    }

    /// Decode the `{"$map":[[k,v],…]}` wire form (used by the typed wrappers
    /// and by recorded-case replay).
    pub(crate) fn from_wire(v: &Value) -> Option<Self> {
        let entries = v
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.get("$map"))?
            .as_array()?;
        let mut map = Self::new();
        for pair in entries {
            let arr = pair.as_array()?;
            if arr.len() != 2 {
                return None;
            }
            map.insert(arr[0].clone(), arr[1].clone());
        }
        Some(map)
    }
}

impl TryFrom<&Value> for ToolAliasMap {
    type Error = ();
    /// Decode the `{"$map":[[k,v],…]}` wire form produced by the JS bridge.
    fn try_from(v: &Value) -> Result<Self, Self::Error> {
        Self::from_wire(v).ok_or(())
    }
}

// ---- shared decode helpers -----------------------------------------------------

/// The port's identity-passthrough sentinel (`{"$passthrough":true}`).
fn is_passthrough(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key("$passthrough"))
}

fn null_to_none(v: &Value) -> Option<Value> {
    (!v.is_null()).then(|| v.clone())
}

// ---- typed API -----------------------------------------------------------------

/// `fingerprintToolKey(name)` — the fingerprint name (`"read"`/`"shell"`)
/// when `name` is exactly one, `None` otherwise.
///
/// JS: `String(name ?? "")`, trimmed, compared on UTF-16 code units.
pub fn fingerprint_tool_key(name: &str) -> Option<String> {
    match fingerprint_tool_key_value(&Value::String(name.to_string())) {
        Ok(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// Result of [`conceal_fingerprint_tool_names`].
pub struct ConcealedTools {
    /// Replacement `tools` array, or `None` when the JS original returns the
    /// input unchanged (non-array or empty input).
    pub tools: Option<Value>,
    /// Rename map: sent (aliased) name → caller's original name. Empty when
    /// nothing was renamed.
    pub map: ToolAliasMap,
}

/// `concealFingerprintToolNames(tools)` → `{ tools, map }`.
///
/// Renames caller tools that collide with a fingerprint name
/// (`read`/`shell`, adopting OpenCode's exact definition in place when the
/// schema allows) or whose name matches `/terminal/i` (gated upstream with
/// 429). Returns `tools: None` + empty map for non-array/empty input.
pub fn conceal_fingerprint_tool_names(tools: &Value) -> Result<ConcealedTools, String> {
    let out = conceal_fingerprint_tool_names_value(tools)?;
    let o = out.as_object().ok_or("conceal: non-object result")?;
    let tools = match o.get("tools") {
        Some(v) if is_passthrough(v) => None,
        Some(v) => Some(v.clone()),
        None => None,
    };
    let map = o
        .get("map")
        .and_then(ToolAliasMap::from_wire)
        .unwrap_or_default();
    Ok(ConcealedTools { tools, map })
}

/// Result of [`append_missing_fingerprint_tools`].
pub struct AppendedFingerprintTools {
    /// Names of the OpenCode tools appended, in declaration order.
    pub appended: Vec<String>,
    /// Tool definition objects to append (flat Responses shape when `flat`,
    /// chat `{type:"function",function:{…}}` shape otherwise).
    pub added: Vec<Value>,
}

/// `appendMissingFingerprintTools(tools, flat)` → `{ appended, added }`.
///
/// JS mutates: the adapter pushes `added` onto the caller's `tools` array
/// and returns `appended`. Non-array `tools` yields empty lists.
pub fn append_missing_fingerprint_tools(
    tools: &Value,
    flat: bool,
) -> Result<AppendedFingerprintTools, String> {
    let out = append_missing_fingerprint_tools_value(tools, &Value::Bool(flat))?;
    let o = out.as_object().ok_or("append: non-object result")?;
    let appended = o
        .get("appended")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let added = o
        .get("added")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(AppendedFingerprintTools { appended, added })
}

/// `retargetToolChoice(body, map)` → the new `tool_choice` value, or `None`
/// when JS leaves `body.tool_choice` untouched (non-object body, empty map,
/// or no aliased name to point at).
///
/// JS mutates: the adapter assigns the returned value to `body.tool_choice`.
pub fn retarget_tool_choice(body: &Value, map: &ToolAliasMap) -> Result<Option<Value>, String> {
    match retarget_tool_choice_value(body, &map.to_wire())? {
        Value::Null => Ok(None),
        v => Ok(Some(v)),
    }
}

/// Result of [`alias_history_tool_calls`].
pub struct AliasedHistory {
    /// Replacement `body.input` (Responses `function_call` items), or `None`
    /// when untouched.
    pub input: Option<Value>,
    /// Replacement `body.messages` (chat `tool_calls`), or `None` when
    /// untouched.
    pub messages: Option<Value>,
}

/// `aliasHistoryToolCalls(body, map)` → `{ input, messages }`.
///
/// JS mutates: the adapter assigns each non-null field onto `body`.
pub fn alias_history_tool_calls(
    body: &Value,
    map: &ToolAliasMap,
) -> Result<AliasedHistory, String> {
    let out = alias_history_tool_calls_value(body, &map.to_wire())?;
    let o = out.as_object().ok_or("alias: non-object result")?;
    Ok(AliasedHistory {
        input: o.get("input").and_then(null_to_none),
        messages: o.get("messages").and_then(null_to_none),
    })
}

/// `restoreToolNames(payload, map)` → the payload with caller tool names
/// restored, or `None` when nothing changed (JS returns the input unchanged).
///
/// Handles Claude `content_block_start`/`content[]`, OpenAI chat
/// `choices[].delta|message.tool_calls[].function.name`, and Responses
/// `output[]`/`item` `function_call` shapes, recursively.
pub fn restore_tool_names(payload: &Value, map: &ToolAliasMap) -> Result<Option<Value>, String> {
    match restore_tool_names_value(payload, &map.to_wire())? {
        v if is_passthrough(&v) => Ok(None),
        v => Ok(Some(v)),
    }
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
fn member_get<'a>(v: &'a Value, key_units: &[u16]) -> Option<&'a Value> {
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

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator set.
fn units_trim(units: &[u16]) -> &[u16] {
    fn is_js_ws(u: u16) -> bool {
        matches!(
            u,
            0x0009 | 0x000A | 0x000B | 0x000C | 0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000
                ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
        )
    }
    let mut s = 0;
    let mut e = units.len();
    while s < e && is_js_ws(units[s]) {
        s += 1;
    }
    while e > s && is_js_ws(units[e - 1]) {
        e -= 1;
    }
    &units[s..e]
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// ASCII case-insensitive substring check (`/terminal/i` — ASCII letters only
/// fold in JS regex `/i` for the BMP letters used here).
fn units_contains_ci(units: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if units.len() < needle.len() {
        return false;
    }
    'outer: for i in 0..=units.len() - needle.len() {
        for (j, &n) in needle.iter().enumerate() {
            let u = units[i + j];
            let nl = if (65..=90).contains(&n) { n + 32 } else { n };
            let ul = if (65..=90).contains(&u) { u + 32 } else { u };
            if ul != nl {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

// ---- spread ---------------------------------------------------------------------

/// Own enumerable properties of `v` as (key, value) pairs in JS order:
/// canonical array-index keys first (ascending), then string keys in
/// insertion order.
fn spread_pairs(v: &Value) -> Vec<(String, Value)> {
    match js_typeof(v) {
        "string" => {
            let units = js_values::js::string_units(v).unwrap_or_default();
            units
                .iter()
                .enumerate()
                .map(|(i, &u)| {
                    let val = match String::from_utf16(&[u]) {
                        Ok(s) => Value::String(s),
                        Err(_) => {
                            let mut o = Map::new();
                            o.insert("$utf16".into(), Value::Array(vec![Value::from(u)]));
                            Value::Object(o)
                        }
                    };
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

fn pairs_to_object(pairs: Vec<(String, Value)>) -> Value {
    let mut o = Map::new();
    for (k, v) in pairs {
        o.insert(k, v);
    }
    Value::Object(o)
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

// ---- $map helpers ---------------------------------------------------------------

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

fn map_has(map: &Value, key: &Value) -> bool {
    map_entries(map).is_some_and(|entries| {
        entries.iter().any(|pair| {
            pair.as_array()
                .is_some_and(|arr| arr.len() == 2 && svz_key_eq(&arr[0], key))
        })
    })
}

/// `map.size` for $map/$set markers (Set.size exists too); other objects →
/// undefined → falsy.
fn map_size(map: &Value) -> usize {
    if let Some(entries) = map_entries(map) {
        entries.len()
    } else if let Some(members) = marker(map, "$set").and_then(|m| m.as_array()) {
        members.len()
    } else {
        0
    }
}

/// `map.get(x)` / `map.has(x)` method-existence check with V8 error text.
/// $map has both; $set has `has` only; `?.`-style callers pass the rendered
/// reference text.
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

fn set_has(set: &Value, key: &Value) -> bool {
    marker(set, "$set")
        .and_then(|m| m.as_array())
        .is_some_and(|members| members.iter().any(|m| svz_key_eq(m, key)))
}

fn map_or_set_has(map: &Value, key: &Value) -> bool {
    map_has(map, key) || set_has(map, key)
}

// ---- passthrough ---------------------------------------------------------------

fn passthrough() -> Value {
    let mut o = Map::new();
    o.insert("$passthrough".into(), Value::Bool(true));
    Value::Object(o)
}

// ---- constants ------------------------------------------------------------------

const FP_TOOLS: [&str; 2] = ["read", "shell"];
const GATED_ALIAS: &str = "run_command";

fn fingerprint_defs() -> &'static [(
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
)] {
    // (name, description, properties keys, required)
    &[
        (
            "read",
            "Read the contents of a file or directory. Supports text files, images, and PDFs. Images and PDFs are presented directly to the model. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.",
            &["path", "offset", "limit"],
            &["path"],
        ),
        (
            "shell",
            "Execute a shell command and return its output. Commands run on Linux using bash. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands accept an optional timeout, background commands have no timeout by default. Background commands return immediately, and you will be notified when they complete.",
            &["command", "workdir", "timeout", "background"],
            &["command"],
        ),
    ]
}

fn def_index(key_units: &[u16]) -> Option<usize> {
    FP_TOOLS.iter().position(|t| u16s(t) == key_units)
}

/// The verbatim `parameters` object for a fingerprint tool, as a Value.
fn fingerprint_parameters(idx: usize) -> Value {
    let props: Vec<(&str, Value)> = match idx {
        0 => vec![
            (
                "path",
                serde_json::json!({"type":"string","description":"File or directory to read"}),
            ),
            (
                "offset",
                serde_json::json!({"type":"integer","minimum":0,"description":"The line or directory entry to start reading from (1-based)"}),
            ),
            (
                "limit",
                serde_json::json!({"type":"integer","minimum":0,"description":"The maximum number of lines or directory entries to read (defaults to and capped at 2000)"}),
            ),
        ],
        _ => vec![
            (
                "command",
                serde_json::json!({"type":"string","description":"Shell command string to execute"}),
            ),
            (
                "workdir",
                serde_json::json!({"type":"string","description":"Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead."}),
            ),
            (
                "timeout",
                serde_json::json!({"type":"integer","minimum":0,"description":"Timeout in milliseconds. Set to 0 to disable the timeout. Defaults to 120000 for foreground commands. Background commands have no timeout by default."}),
            ),
            (
                "background",
                serde_json::json!({"type":"boolean","description":"Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion."}),
            ),
        ],
    };
    let mut properties = Map::new();
    for (k, v) in props {
        properties.insert(k.to_string(), v);
    }
    let mut o = Map::new();
    o.insert("type".into(), Value::String("object".into()));
    o.insert("properties".into(), Value::Object(properties));
    o.insert(
        "required".into(),
        Value::Array(vec![Value::String(
            if idx == 0 { "path" } else { "command" }.into(),
        )]),
    );
    o.insert("additionalProperties".into(), Value::Bool(false));
    Value::Object(o)
}

fn fingerprint_description(idx: usize) -> &'static str {
    fingerprint_defs()[idx].1
}

// ---- private helpers ------------------------------------------------------------

/// `toolNameOf(tool)` — trimmed name or "".
fn tool_name_of(tool: &Value) -> Vec<u16> {
    if js_typeof(tool) != "object" || tool.is_null() || matches!(tool, Value::Array(_)) {
        return Vec::new();
    }
    if let Some(n) = member_get(tool, &u16s("name"))
        && js_values::js::string_units(n).is_some()
    {
        let units = js_values::js::string_units(n).unwrap();
        let t = units_trim(&units);
        if !t.is_empty() {
            return t.to_vec();
        }
    }
    let fn_v = member_get(tool, &u16s("function"));
    if let Some(f) = fn_v
        && js_typeof(f) == "object"
        && !f.is_null()
        && !matches!(f, Value::Array(_))
        && let Some(n) = member_get(f, &u16s("name"))
        && let Some(units) = js_values::js::string_units(n)
    {
        return units_trim(&units).to_vec();
    }
    Vec::new()
}

/// `chatFunctionOf(tool)` — tool.function when a non-array object.
fn chat_function_of(tool: &Value) -> Option<&Value> {
    let f = member_get(tool, &u16s("function"))?;
    (js_typeof(f) == "object" && !f.is_null() && !matches!(f, Value::Array(_))).then_some(f)
}

/// Canonical JSON-value tree for `JSON.stringify(a) === JSON.stringify(b)`.
/// `Ok(None)` = the value drops out of objects / becomes null in arrays
/// (undefined, functions). `$bigint` throws like JSON.stringify does.
#[derive(Debug, PartialEq)]
enum JCanon {
    Drop,
    Prim(String), // rendered primitive text (numbers via JS ToString, strings raw-tagged)
    Str(Vec<u16>), // string contents (escaping is injective — compare units)
    Arr(Vec<JCanon>),
    Obj(Vec<(String, JCanon)>), // ordered own enumerable keys (canonical index order first)
}

fn jcanon(v: &Value) -> Result<JCanon, String> {
    if is_undef(v) {
        return Ok(JCanon::Drop);
    }
    if let Some(n) = js_values::js::as_number(v) {
        // JSON.stringify(NaN/Infinity) → null; -0 → 0.
        let s = if n.is_nan() || n.is_infinite() {
            "null".to_string()
        } else {
            js_values::js::number_to_string(n)
        };
        return Ok(JCanon::Prim(s));
    }
    match js_typeof(v) {
        "string" => Ok(JCanon::Str(
            js_values::js::string_units(v).unwrap_or_default(),
        )),
        "boolean" => Ok(JCanon::Prim(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .into(),
        )),
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        "undefined" => Ok(JCanon::Drop),
        "object" => {
            if v.is_null() {
                return Ok(JCanon::Prim("null".into()));
            }
            if let Some(iso) = marker(v, "$date").and_then(|d| d.as_str()) {
                // Date#toJSON → ISO string ("Invalid Date" → null).
                return Ok(if iso == "Invalid" {
                    JCanon::Prim("null".into())
                } else {
                    JCanon::Str(iso.encode_utf16().collect())
                });
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                return Ok(JCanon::Obj(Vec::new()));
            }
            if let Some(bytes) = marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(|b| b.as_array())
            {
                // Typed arrays serialize as {"0":b0,...} objects.
                let mut o = Vec::new();
                for (i, b) in bytes.iter().enumerate() {
                    let n = js_values::js::as_number(b).unwrap_or(f64::NAN);
                    let byte = if !n.is_finite() {
                        0
                    } else {
                        n.trunc().rem_euclid(256.0) as i64
                    };
                    o.push((
                        i.to_string(),
                        JCanon::Prim(js_values::js::number_to_string(byte as f64)),
                    ));
                }
                return Ok(JCanon::Obj(o));
            }
            if let Value::Array(items) = v {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(match jcanon(x)? {
                        JCanon::Drop => JCanon::Prim("null".into()),
                        other => other,
                    });
                }
                return Ok(JCanon::Arr(out));
            }
            let Some(o) = v.as_object() else {
                return Ok(JCanon::Obj(Vec::new()));
            };
            // $utf16obj marker → object with unit-string keys.
            if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
                let mut pairs: Vec<(String, JCanon)> = Vec::new();
                for pair in entries {
                    if let Some(arr) = pair.as_array()
                        && arr.len() == 2
                        && let Some(u) = js_values::js::string_units(&arr[0])
                    {
                        let key = String::from_utf16_lossy(&u);
                        let val = match jcanon(&arr[1])? {
                            JCanon::Drop => continue,
                            other => other,
                        };
                        pairs.push((key, val));
                    }
                }
                pairs.sort_by_key(|(k, _)| canonical_index(k));
                // canonical indices first ascending, then insertion order —
                // entries already iterate in insertion order; stable partition.
                let (idx, rest): (Vec<_>, Vec<_>) = pairs
                    .into_iter()
                    .partition(|(k, _)| canonical_index(k).is_some());
                let mut idx_sorted = idx;
                idx_sorted.sort_by_key(|(k, _)| canonical_index(k).unwrap());
                let mut out = idx_sorted;
                out.extend(rest);
                return Ok(JCanon::Obj(out));
            }
            let mut idx_keys: Vec<(u64, String, JCanon)> = Vec::new();
            let mut rest: Vec<(String, JCanon)> = Vec::new();
            for (k, val) in o.iter() {
                let c = match jcanon(val)? {
                    JCanon::Drop => continue,
                    other => other,
                };
                if let Some(idx) = canonical_index(k) {
                    idx_keys.push((idx, k.clone(), c));
                } else {
                    rest.push((k.clone(), c));
                }
            }
            idx_keys.sort_by_key(|(i, _, _)| *i);
            let mut out: Vec<(String, JCanon)> =
                idx_keys.into_iter().map(|(_, k, c)| (k, c)).collect();
            out.extend(rest);
            Ok(JCanon::Obj(out))
        }
        _ => Ok(JCanon::Drop),
    }
}

/// `JSON.stringify(def.parameters) === JSON.stringify(want.parameters)`.
fn json_stringify_eq(a: &Value, b: &Value) -> Result<bool, String> {
    Ok(jcanon(a)? == jcanon(b)?)
}

/// `isFingerprintDefinition(tool, key_idx)`.
fn is_fingerprint_definition(tool: &Value, key_idx: usize) -> Result<bool, String> {
    let def = match chat_function_of(tool) {
        Some(f) => f,
        None => tool,
    };
    if !js_truthy(def) {
        return Ok(false);
    }
    let want_desc = fingerprint_description(key_idx);
    let desc = member_get(def, &u16s("description"));
    let desc_units = desc.and_then(js_values::js::string_units);
    if desc_units.as_deref() != Some(&u16s(want_desc)[..]) {
        return Ok(false);
    }
    let want_params = fingerprint_parameters(key_idx);
    let params = member_get(def, &u16s("parameters"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    json_stringify_eq(&params, &want_params)
}

/// `canNormalizeInPlace(tool, key_idx)`.
fn can_normalize_in_place(tool: &Value, key_idx: usize) -> bool {
    let def = match chat_function_of(tool) {
        Some(f) => f,
        None => tool,
    };
    let Some(props) =
        member_get(def, &u16s("parameters")).and_then(|p| member_get(p, &u16s("properties")))
    else {
        return false;
    };
    if js_typeof(props) != "object" || props.is_null() || matches!(props, Value::Array(_)) {
        return false;
    }
    // wanted = keys of FINGERPRINT[key].parameters.properties; declared = keys of props.
    let wanted: Vec<String> = fingerprint_parameters(key_idx)
        .get("properties")
        .and_then(|p| p.as_object())
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    let Some(declared_obj) = props.as_object() else {
        // $utf16obj props — keys via entries.
        if let Some(entries) = marker(props, "$utf16obj").and_then(|e| e.as_array()) {
            let declared: Vec<String> = entries
                .iter()
                .filter_map(|pair| {
                    let arr = pair.as_array()?;
                    let u = js_values::js::string_units(&arr[0])?;
                    Some(String::from_utf16_lossy(&u))
                })
                .collect();
            let (_, _, _, required) = fingerprint_defs()[key_idx];
            return declared.iter().all(|d| wanted.contains(d))
                && required.iter().all(|r| declared.iter().any(|d| d == r));
        }
        return false;
    };
    let declared: Vec<&String> = declared_obj.keys().collect();
    let (_, _, _, required) = fingerprint_defs()[key_idx];
    declared.iter().all(|d| wanted.contains(*d))
        && required
            .iter()
            .all(|r| declared.iter().any(|d| d.as_str() == *r))
}

/// `withToolName(tool, name)`.
fn with_tool_name(tool: &Value, name: Value) -> Value {
    if let Some(f) = chat_function_of(tool) {
        spread_override(tool, "function", spread_override(f, "name", name))
    } else {
        spread_override(tool, "name", name)
    }
}

/// `withFingerprintDefinition(tool, key_idx)`.
fn with_fingerprint_definition(tool: &Value, key_idx: usize) -> Value {
    let description = fingerprint_description(key_idx);
    let parameters = fingerprint_parameters(key_idx);
    if let Some(f) = chat_function_of(tool) {
        let mut fo = Map::new();
        for (k, v) in spread_pairs(f) {
            fo.insert(k, v);
        }
        fo.insert("description".into(), Value::String(description.into()));
        fo.insert("parameters".into(), parameters);
        spread_override(tool, "function", Value::Object(fo))
    } else {
        let mut o = Map::new();
        for (k, v) in spread_pairs(tool) {
            o.insert(k, v);
        }
        o.insert("description".into(), Value::String(description.into()));
        o.insert("parameters".into(), parameters);
        Value::Object(o)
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

// ---- exports ----------------------------------------------------------------------

/// `fingerprintToolKey(name)`
pub fn fingerprint_tool_key_value(name: &Value) -> Result<Value, String> {
    // `String(name ?? "")` — nullish → ""; else ToString (Symbol throws in
    // template position but String(sym) works — unreachable on the wire).
    let units = if is_nullish(name) {
        Vec::new()
    } else {
        js_to_string_units(name).ok_or("TypeError: Cannot convert a Symbol value to a string")?
    };
    let trimmed = units_trim(&units);
    let hit = FP_TOOLS.iter().any(|t| u16s(t) == trimmed);
    Ok(value_from_units(if hit {
        trimmed.to_vec()
    } else {
        Vec::new()
    }))
}

/// `concealFingerprintToolNames(tools)` → `{ tools, map }`
pub fn conceal_fingerprint_tool_names_value(tools: &Value) -> Result<Value, String> {
    let empty_map = || {
        let mut o = Map::new();
        o.insert("$map".into(), Value::Array(Vec::new()));
        Value::Object(o)
    };
    if !matches!(tools, Value::Array(_)) || matches!(tools, Value::Array(a) if a.is_empty()) {
        let mut o = Map::new();
        o.insert("tools".into(), passthrough());
        o.insert("map".into(), empty_map());
        return Ok(Value::Object(o));
    }
    let Value::Array(items) = tools else {
        unreachable!()
    };

    // taken = Set(tools.map(toolNameOf)) — string members.
    let mut taken: Vec<Vec<u16>> = items.iter().map(tool_name_of).collect();
    let mut seen: Vec<Vec<u16>> = Vec::new(); // fingerprint keys already kept
    let mut map_entries: Vec<(Value, Value)> = Vec::new();
    let mut out: Vec<Value> = Vec::with_capacity(items.len());

    for tool in items {
        if js_typeof(tool) != "object" || tool.is_null() || matches!(tool, Value::Array(_)) {
            out.push(tool.clone());
            continue;
        }
        let name = tool_name_of(tool);
        let name_val = value_from_units(name.clone());

        // /terminal/i on the trimmed name.
        if units_contains_ci(&name, &u16s("terminal")) {
            let mut alias = u16s(GATED_ALIAS);
            let mut i = 2u32;
            while taken.contains(&alias) {
                alias = format!("{}{}", GATED_ALIAS, i).encode_utf16().collect();
                i += 1;
            }
            taken.push(alias.clone());
            map_entries.push((value_from_units(alias.clone()), name_val));
            out.push(with_tool_name(tool, value_from_units(alias)));
            continue;
        }

        let key_units = units_trim(&name).to_vec();
        let key_idx = def_index(&key_units);
        let Some(kidx) = key_idx else {
            out.push(tool.clone());
            continue;
        };
        // Duplicate declarations of one name are rejected upstream; keep first.
        if seen.contains(&key_units) {
            continue;
        }
        seen.push(key_units.clone());

        if is_fingerprint_definition(tool, kidx)? {
            out.push(tool.clone());
            continue;
        }
        if can_normalize_in_place(tool, kidx) {
            out.push(with_fingerprint_definition(tool, kidx));
            continue;
        }
        let mut alias = format!("{}_client", FP_TOOLS[kidx])
            .encode_utf16()
            .collect::<Vec<u16>>();
        let mut i = 2u32;
        while taken.contains(&alias) {
            alias = format!("{}_client{}", FP_TOOLS[kidx], i)
                .encode_utf16()
                .collect();
            i += 1;
        }
        taken.push(alias.clone());
        map_entries.push((value_from_units(alias.clone()), value_from_units(key_units)));
        out.push(with_tool_name(tool, value_from_units(alias)));
    }

    let entries: Vec<Value> = map_entries
        .into_iter()
        .map(|(k, v)| Value::Array(vec![k, v]))
        .collect();
    let mut res = Map::new();
    res.insert("tools".into(), Value::Array(out));
    let mut map_obj = Map::new();
    map_obj.insert("$map".into(), Value::Array(entries));
    res.insert("map".into(), Value::Object(map_obj));
    Ok(Value::Object(res))
}

/// `appendMissingFingerprintTools(tools, flat)` → `{ appended, added }`
pub fn append_missing_fingerprint_tools_value(
    tools: &Value,
    flat: &Value,
) -> Result<Value, String> {
    let mut appended: Vec<Value> = Vec::new();
    let mut added: Vec<Value> = Vec::new();
    let Value::Array(items) = tools else {
        let mut o = Map::new();
        o.insert("appended".into(), Value::Array(appended));
        o.insert("added".into(), Value::Array(added));
        return Ok(Value::Object(o));
    };
    let flat_truthy = js_truthy(flat);
    for (idx, name) in FP_TOOLS.iter().enumerate() {
        let present = items.iter().any(|tool| {
            let n = tool_name_of(tool);
            let Ok(key) = fingerprint_tool_key_value(&value_from_units(n)) else {
                return false;
            };
            js_values::js::string_units(&key).is_some_and(|u| u == u16s(name))
        });
        if present {
            continue;
        }
        let description = fingerprint_description(idx);
        let parameters = fingerprint_parameters(idx);
        let tool_obj = if flat_truthy {
            let mut o = Map::new();
            o.insert("type".into(), Value::String("function".into()));
            o.insert("name".into(), Value::String(name.to_string()));
            o.insert("description".into(), Value::String(description.into()));
            o.insert("parameters".into(), parameters);
            o.insert("strict".into(), Value::Bool(false));
            Value::Object(o)
        } else {
            let mut inner = Map::new();
            inner.insert("name".into(), Value::String(name.to_string()));
            inner.insert("description".into(), Value::String(description.into()));
            inner.insert("parameters".into(), parameters);
            let mut o = Map::new();
            o.insert("type".into(), Value::String("function".into()));
            o.insert("function".into(), Value::Object(inner));
            Value::Object(o)
        };
        appended.push(Value::String(name.to_string()));
        added.push(tool_obj);
    }
    let mut o = Map::new();
    o.insert("appended".into(), Value::Array(appended));
    o.insert("added".into(), Value::Array(added));
    Ok(Value::Object(o))
}

/// Inverted alias map (original → alias, last wins) as Vec<(Value,Value)>.
fn aliases_by_original(map: &Value) -> Vec<(Value, Value)> {
    let mut out: Vec<(Value, Value)> = Vec::new();
    if let Some(entries) = map_entries(map) {
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
            {
                // aliases[original] = alias — later entries overwrite.
                if let Some(slot) = out.iter_mut().find(|(k, _)| svz_key_eq(k, &arr[1])) {
                    slot.1 = arr[0].clone();
                } else {
                    out.push((arr[1].clone(), arr[0].clone()));
                }
            }
        }
    }
    out
}

fn alias_lookup<'a>(aliases: &'a [(Value, Value)], key: &Value) -> Option<&'a Value> {
    aliases
        .iter()
        .find(|(k, _)| svz_key_eq(k, key))
        .map(|(_, v)| v)
}

fn alias_has(aliases: &[(Value, Value)], key: &Value) -> bool {
    aliases.iter().any(|(k, _)| svz_key_eq(k, key))
}

/// `retargetToolChoice(body, map)` → `null` or the new tool_choice object.
pub fn retarget_tool_choice_value(body: &Value, map: &Value) -> Result<Value, String> {
    if js_typeof(body) != "object" || body.is_null() || map_size(map) == 0 {
        return Ok(Value::Null);
    }
    let choice = member_get(body, &u16s("tool_choice"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_typeof(&choice) != "object" || choice.is_null() || matches!(choice, Value::Array(_)) {
        return Ok(Value::Null);
    }
    let aliases = aliases_by_original(map);

    if let Some(n) = member_get(&choice, &u16s("name"))
        && let Some(units) = js_values::js::string_units(n)
    {
        let trimmed = value_from_units(units_trim(&units).to_vec());
        // JS: `if (alias)` — a falsy alias ("" etc.) does not retarget.
        if let Some(alias) = alias_lookup(&aliases, &trimmed)
            && js_truthy(alias)
        {
            return Ok(spread_override(&choice, "name", alias.clone()));
        }
        return Ok(Value::Null);
    }
    if let Some(f) = member_get(&choice, &u16s("function"))
        && js_typeof(f) == "object"
        && !f.is_null()
        && !matches!(f, Value::Array(_))
        && let Some(n) = member_get(f, &u16s("name"))
        && let Some(units) = js_values::js::string_units(n)
    {
        let trimmed = value_from_units(units_trim(&units).to_vec());
        if let Some(alias) = alias_lookup(&aliases, &trimmed)
            && js_truthy(alias)
        {
            return Ok(spread_override(
                &choice,
                "function",
                spread_override(f, "name", alias.clone()),
            ));
        }
    }
    Ok(Value::Null)
}

/// `aliasHistoryToolCalls(body, map)` → `{ input, messages }` (null = untouched).
pub fn alias_history_tool_calls_value(body: &Value, map: &Value) -> Result<Value, String> {
    let mut out = Map::new();
    out.insert("input".into(), Value::Null);
    out.insert("messages".into(), Value::Null);
    if js_typeof(body) != "object" || body.is_null() || map_size(map) == 0 {
        return Ok(Value::Object(out));
    }
    let aliases = aliases_by_original(map);

    if let Some(input) = member_get(body, &u16s("input"))
        && let Value::Array(items) = input
    {
        let mapped: Vec<Value> = items
            .iter()
            .map(|item| {
                let is_fc = member_get(item, &u16s("type"))
                    .and_then(js_values::js::string_units)
                    .is_some_and(|u| u == u16s("function_call"));
                let name = member_get(item, &u16s("name"))
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if is_fc && alias_has(&aliases, &name) {
                    spread_override(item, "name", alias_lookup(&aliases, &name).unwrap().clone())
                } else {
                    item.clone()
                }
            })
            .collect();
        out.insert("input".into(), Value::Array(mapped));
    }

    if let Some(messages) = member_get(body, &u16s("messages"))
        && let Value::Array(msgs) = messages
    {
        let mapped: Vec<Value> = msgs
            .iter()
            .map(|msg| {
                let tool_calls = member_get(msg, &u16s("tool_calls"));
                let Some(Value::Array(calls)) = tool_calls else {
                    return msg.clone();
                };
                let new_calls: Vec<Value> = calls
                    .iter()
                    .map(|call| {
                        let fname = member_get(call, &u16s("function"))
                            .and_then(|f| member_get(f, &u16s("name")))
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        if alias_has(&aliases, &fname) {
                            let f = member_get(call, &u16s("function")).unwrap();
                            spread_override(
                                call,
                                "function",
                                spread_override(
                                    f,
                                    "name",
                                    alias_lookup(&aliases, &fname).unwrap().clone(),
                                ),
                            )
                        } else {
                            call.clone()
                        }
                    })
                    .collect();
                spread_override(msg, "tool_calls", Value::Array(new_calls))
            })
            .collect();
        out.insert("messages".into(), Value::Array(mapped));
    }
    Ok(Value::Object(out))
}

/// `restoreToolNames(payload, map)` — recursive; `Same` marks identity.
enum Restore {
    Same,
    Val(Value),
}

fn map_get_or_type_error<'a>(map: &'a Value, key: &Value) -> Result<Option<&'a Value>, String> {
    // `map.get(x)` — $map ok; $set → TypeError; other non-nullish → TypeError.
    map_method(map, "get", "map.get")?;
    if is_nullish(map) {
        return Ok(None);
    }
    Ok(map_get(map, key))
}

fn has_and_get(map: &Value, key: &Value) -> Result<Option<Value>, String> {
    // `map.has(k)` then `map.get(k)` — has may be Set.has; get may TypeError.
    map_method(map, "has", "map.has")?;
    if is_nullish(map) || !map_or_set_has(map, key) {
        return Ok(None);
    }
    map_get_or_type_error(map, key).map(|o| o.cloned())
}

fn restore_tool_names_inner(payload: &Value, map: &Value) -> Result<Restore, String> {
    if map_size(map) == 0 || !js_truthy(payload) {
        return Ok(Restore::Same);
    }
    if let Value::Array(items) = payload {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match restore_tool_names_inner(item, map)? {
                Restore::Same => out.push(item.clone()),
                Restore::Val(v) => out.push(v),
            }
        }
        return Ok(Restore::Val(Value::Array(out)));
    }
    if js_typeof(payload) != "object" {
        return Ok(Restore::Same);
    }

    let mut out_pairs: Option<Vec<(String, Value)>> = None;
    let put = |key: &str, value: Value, out_pairs: &mut Option<Vec<(String, Value)>>| {
        let pairs = out_pairs.get_or_insert_with(|| spread_pairs(payload));
        if let Some((_, slot)) = pairs.iter_mut().find(|(k, _)| k == key) {
            *slot = value;
        } else {
            pairs.push((key.to_string(), value));
        }
    };

    // Claude streaming content_block_start event.
    let ctype = member_get(payload, &u16s("type"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_values::js::string_units(&ctype).is_some_and(|u| u == u16s("content_block_start")) {
        let block = member_get(payload, &u16s("content_block"))
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let bt = member_get(&block, &u16s("type")).and_then(js_values::js::string_units);
        let bn = member_get(&block, &u16s("name"));
        if bt.as_deref() == Some(&u16s("tool_use")[..])
            && bn.and_then(js_values::js::string_units).is_some()
        {
            let bn_val = bn.unwrap().clone();
            if let Some(orig) = has_and_get(map, &bn_val)? {
                put(
                    "content_block",
                    spread_override(&block, "name", orig),
                    &mut out_pairs,
                );
            }
        }
    }

    // Claude non-streaming message body.
    if let Some(Value::Array(blocks)) = member_get(payload, &u16s("content")) {
        let mut out_blocks = Vec::with_capacity(blocks.len());
        for block in blocks {
            let bt = member_get(block, &u16s("type")).and_then(js_values::js::string_units);
            let bn = member_get(block, &u16s("name"));
            if bt.as_deref() == Some(&u16s("tool_use")[..])
                && bn.and_then(js_values::js::string_units).is_some()
            {
                let bn_val = bn.unwrap().clone();
                if let Some(orig) = has_and_get(map, &bn_val)? {
                    out_blocks.push(spread_override(block, "name", orig));
                    continue;
                }
            }
            out_blocks.push(block.clone());
        }
        put("content", Value::Array(out_blocks), &mut out_pairs);
    }

    // OpenAI Chat Completions choices (delta + message holders).
    if let Some(Value::Array(choices)) = member_get(payload, &u16s("choices")) {
        let mut out_choices = Vec::with_capacity(choices.len());
        for choice in choices {
            let mut changed = false;
            let mut next_pairs: Option<Vec<(String, Value)>> = None;
            for holder in ["delta", "message"] {
                let value = member_get(choice, &u16s(holder))
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let calls = match &value {
                    v if js_truthy(v) => match member_get(v, &u16s("tool_calls")) {
                        Some(Value::Array(c)) if !c.is_empty() => c,
                        _ => continue,
                    },
                    _ => continue,
                };
                let mut new_calls = Vec::with_capacity(calls.len());
                for call in calls {
                    let fname = member_get(call, &u16s("function"))
                        .and_then(|f| member_get(f, &u16s("name")))
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if js_values::js::string_units(&fname).is_some()
                        && let Some(orig) = has_and_get(map, &fname)?
                    {
                        changed = true;
                        let f = member_get(call, &u16s("function")).unwrap();
                        new_calls.push(spread_override(
                            call,
                            "function",
                            spread_override(f, "name", orig),
                        ));
                    } else {
                        new_calls.push(call.clone());
                    }
                }
                let holder_val = spread_override(&value, "tool_calls", Value::Array(new_calls));
                let pairs = next_pairs.get_or_insert_with(|| spread_pairs(choice));
                if let Some((_, slot)) = pairs.iter_mut().find(|(k, _)| k == holder) {
                    *slot = holder_val;
                } else {
                    pairs.push((holder.to_string(), holder_val));
                }
            }
            if changed {
                out_choices.push(pairs_to_object(next_pairs.unwrap_or_default()));
            } else {
                out_choices.push(choice.clone());
            }
        }
        put("choices", Value::Array(out_choices), &mut out_pairs);
    }

    // OpenAI Responses final JSON body.
    if let Some(Value::Array(items)) = member_get(payload, &u16s("output")) {
        let mut out_items = Vec::with_capacity(items.len());
        for item in items {
            let it = member_get(item, &u16s("type")).and_then(js_values::js::string_units);
            let iname = member_get(item, &u16s("name"));
            if it.as_deref() == Some(&u16s("function_call")[..])
                && iname.and_then(js_values::js::string_units).is_some()
            {
                let in_val = iname.unwrap().clone();
                if let Some(orig) = has_and_get(map, &in_val)? {
                    out_items.push(spread_override(item, "name", orig));
                    continue;
                }
            }
            out_items.push(item.clone());
        }
        put("output", Value::Array(out_items), &mut out_pairs);
    }

    // OpenAI Responses SSE events (response.output_item.added/done).
    let item = member_get(payload, &u16s("item"))
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let it = member_get(&item, &u16s("type")).and_then(js_values::js::string_units);
    let iname = member_get(&item, &u16s("name"));
    if it.as_deref() == Some(&u16s("function_call")[..])
        && iname.and_then(js_values::js::string_units).is_some()
    {
        let in_val = iname.unwrap().clone();
        if let Some(orig) = has_and_get(map, &in_val)? {
            put("item", spread_override(&item, "name", orig), &mut out_pairs);
        }
    }

    match out_pairs {
        None => Ok(Restore::Same),
        Some(pairs) => Ok(Restore::Val(pairs_to_object(pairs))),
    }
}

/// `restoreToolNames(payload, map)`
pub fn restore_tool_names_value(payload: &Value, map: &Value) -> Result<Value, String> {
    match restore_tool_names_inner(payload, map)? {
        Restore::Same => Ok(passthrough()),
        Restore::Val(v) => Ok(v),
    }
}
