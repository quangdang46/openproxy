#![forbid(unsafe_code)]

// retains the scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

/// The six `cx` registry ids with `responsesLite: true`
/// (`open-sse/providers/registry/codex.js:56-63`).
pub const RESPONSES_LITE_IDS: &[&str] = &[
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6-sol",
    "gpt-6-sol[1m]",
    "gpt-6-luna",
    "gpt-6-luna[1m]",
];

/// Server-generated item id prefixes Codex cannot resolve with `store=false`
/// (`oracle.mjs:28`).
pub const SERVER_ID_PREFIXES: &[&str] = &["rs_", "fc_", "resp_", "msg_"];

/// Hosted tool types Codex executes server-side (`oracle.mjs:31-35`).
pub const CODEX_HOSTED_TOOL_TYPES: &[&str] = &[
    "image_generation",
    "web_search",
    "web_search_preview",
    "file_search",
    "computer",
    "computer_use_preview",
    "code_interpreter",
    "mcp",
    "local_shell",
    "tool_search",
];

/// Responses-native freeform tool types passed through unchanged
/// (`oracle.mjs:38`).
pub const CODEX_PASSTHROUGH_TOOL_TYPES: &[&str] = &["custom"];

const CODEX_MODEL_CAPACITY_MESSAGE: &str =
    "Selected model is at capacity. Please try a different model.";

static TRAILING_PAREN_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\([^()]+\)\s*$").expect("valid regex"));

static CAPACITY_PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)Selected model is at capacity\. Please try a different model\.")
        .expect("valid regex")
});

/// JS truthiness on plain JSON, including `-0`/`NaN` as falsy.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj.key` — objects only; primitives yield JS `undefined`, `null` throws
/// the V8 property-read TypeError. Keeps `null` values (the `??` distinction
/// matters downstream).
fn prop<'a>(obj: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match obj {
        Value::Object(m) => Ok(m.get(key)),
        Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
        Value::Array(_) | Value::String(_) | Value::Number(_) | Value::Bool(_) => Ok(None),
    }
}

/// JS `typeof v === "object"` for plain JSON values (arrays included).
fn is_js_object(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

fn strict_eq_str(v: Option<&Value>, s: &str) -> bool {
    v.is_some_and(|v| v.as_str() == Some(s))
}

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator + U+FEFF
/// (`js/9router/open-sse/executors/codex.js:84,100,122` rely on it via name
/// and tool_choice normalization).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// UTF-16 `.slice(0, 128)` on a JS string (`codex.js:84,109`).
fn js_slice0(s: &str, n: usize) -> String {
    let units = s.encode_utf16().collect::<Vec<u16>>();
    let end = n.min(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// `Object.values(v)` iteration order: canonical array-index keys ascending,
/// then remaining keys in insertion order (serde_json `preserve_order`).
fn object_values_js_order(map: &Map<String, Value>) -> Vec<&Value> {
    let mut indexed: Vec<(u64, &Value)> = Vec::new();
    let mut rest: Vec<&Value> = Vec::new();
    for (k, v) in map {
        if let Some(i) = array_index_key(k) {
            indexed.push((i, v));
        } else {
            rest.push(v);
        }
    }
    indexed.sort_by_key(|(i, _)| *i);
    indexed.into_iter().map(|(_, v)| v).chain(rest).collect()
}

fn array_index_key(key: &str) -> Option<u64> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse::<u64>().ok().filter(|i| *i < 4_294_967_295)
}

/// `JSON.parse(JSON.stringify(body))` — the clone the oracle wrappers apply
/// before running the mutating helper (`oracle.mjs:141,147,153`).
fn json_clone(body: &Value) -> Value {
    // Plain JSON round-trips through serde_json with `preserve_order`, which
    // matches the recorded corpus (marker-bearing bodies are decoded by the
    // replay harness before reaching this API).
    match serde_json::to_string(body) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| body.clone()),
        Err(_) => body.clone(),
    }
}

/// Whether `model` is a `responsesLite` `cx` model.
///
/// Port of `isCodexResponsesLiteModel` (`oracle.mjs:132-138`): JS
/// `String(model || "")`, then the trailing `\([^()]+\)\s*$` strip, then
/// membership in [`RESPONSES_LITE_IDS`].
pub fn is_codex_responses_lite_model(model: &str) -> bool {
    let base = TRAILING_PAREN_PATTERN.replace(model, "");
    RESPONSES_LITE_IDS.contains(&base.as_ref())
}

/// The three mutating body helpers share this clone-and-return boundary.
fn cloned_body(body: Option<&Value>) -> Option<Value> {
    body.map(json_clone)
}

/// Convert `role: "system"` message items in `body.input` to
/// `role: "developer"` (`codex.js:48-55`, `oracle.mjs:140-144`).
///
/// `None` models JS `undefined` (the wrapper short-circuit); a JSON `null`
/// body returns the recorded V8 TypeError.
pub fn convert_system_to_developer_role(body: Option<&Value>) -> Result<Option<Value>, String> {
    let Some(mut clone) = cloned_body(body) else {
        return Ok(None);
    };
    convert_system_inner(&mut clone)?;
    Ok(Some(clone))
}

fn convert_system_inner(body: &mut Value) -> Result<(), String> {
    let Some(input) = prop(body, "input")? else {
        return Ok(());
    };
    let mut owned = input.clone();
    let Some(arr) = owned.as_array_mut() else {
        return Ok(());
    };
    for item in arr.iter_mut() {
        if !is_js_object(item) || item.is_array() || !js_truthy(item) {
            continue;
        }
        if !strict_eq_str(prop(item, "role")?, "system") {
            continue;
        }
        let type_v = prop(item, "type")?;
        let type_missing_or_falsy = type_v.is_none_or(|v| !js_truthy(v));
        if (type_missing_or_falsy || strict_eq_str(type_v, "message"))
            && let Value::Object(o) = item
        {
            o.insert("role".into(), json!("developer"));
        }
    }
    Ok(())
}

// `!item` on a plain-JSON value (`undefined` wire markers are decoded to
// JSON null by the replay harness).

/// Result of [`strip_stored_item_references`] before `to_value()`.
#[derive(Debug, Clone, PartialEq)]
pub struct StripResult {
    pub input: Value,
}

impl StripResult {
    /// The JS-shaped body: only the `input` member is assigned; all other
    /// body members stay as they were.
    pub fn to_value(&self) -> Value {
        self.input.clone()
    }
}

/// Strip server-generated item references from `body.input`
/// (`codex.js:57-69`, `oracle.mjs:146-150`).
///
/// `preserve_lite_prefix` models the optional boolean argument; `None`
/// means JS `undefined` (the default `false`). Strings matching
/// `^(rs|fc|resp|msg)_`, `item_reference` objects, and objects whose `id`
/// has a server prefix are dropped/have the `id` removed.
pub fn strip_stored_item_references(
    body: Option<&Value>,
    preserve_lite_prefix: Option<bool>,
) -> Result<Option<StripResult>, String> {
    let Some(mut clone) = cloned_body(body) else {
        return Ok(None);
    };
    let preserve = preserve_lite_prefix.unwrap_or(false);
    if let Some(arr) = prop(&clone, "input")?.and_then(|v| v.as_array()) {
        let kept: Vec<Value> = arr
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    return (!has_server_prefix(s)).then(|| item.clone());
                }
                if let Value::Object(o) = item {
                    if strict_eq_str(o.get("type"), "item_reference") {
                        return None;
                    }
                    let mut cloned = item.clone();
                    if let Value::Object(co) = &mut cloned
                        && let Some(id) = co.get("id").and_then(|v| v.as_str())
                        && has_server_prefix(id)
                    {
                        let keep = preserve
                            && strict_eq_str(co.get("role"), "developer")
                            && id.starts_with("msg_");
                        if !keep {
                            co.remove("id");
                        }
                    }
                    return Some(cloned);
                }
                Some(item.clone())
            })
            .collect();
        if let Value::Object(o) = &mut clone {
            o.insert("input".into(), Value::Array(kept));
        }
    }
    Ok(Some(StripResult { input: clone }))
}

fn has_server_prefix(s: &str) -> bool {
    SERVER_ID_PREFIXES.iter().any(|p| s.starts_with(p))
}

/// Result of [`normalize_codex_tools`] before `to_value()`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolNormalization {
    /// The rebuilt `tools` array, with unsupported schema patterns stripped.
    pub tools: Value,
    /// `tool_choice` when kept; `None` when dropped (JS `delete`).
    pub tool_choice: Option<Value>,
}

impl ToolNormalization {
    /// The JS-shaped body with `tools`/`tool_choice` assignments applied.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("tools".into(), self.tools.clone());
        if let Some(tc) = &self.tool_choice {
            m.insert("tool_choice".into(), tc.clone());
        }
        Value::Object(m)
    }
}

/// Flatten Chat-Completions tools to the Responses shape and drop unsupported
/// ones (`codex.js:72-126`, `oracle.mjs:152-156`).
///
/// `body` is the arbitrary request JSON; the typed output carries only the
/// two members this helper assigns. Unsupported `\p{…}` patterns are removed
/// by `codextoolschema-rs`, the Rust-backed equivalent of the JS dependency
/// (`docs/migration/incoming/executors-codex.md:15-18`).
pub fn normalize_codex_tools(body: Option<&Value>) -> Result<Option<ToolNormalization>, String> {
    let Some(mut clone) = cloned_body(body) else {
        return Ok(None);
    };
    let mut valid_names: HashSet<String> = HashSet::new();
    let mut kept: Vec<Value> = Vec::new();

    if let Some(tools) = prop(&clone, "tools")?.and_then(|v| v.as_array()) {
        for tool in tools {
            if !is_js_object(tool) || tool.is_array() || !js_truthy(tool) {
                continue;
            }
            let type_text = prop(tool, "type")?
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            if type_text == "namespace" {
                if let Some(subs) = prop(tool, "tools")?.and_then(|v| v.as_array()) {
                    let mut subs_owned: Vec<Value> = subs.to_vec();
                    let subs = &mut subs_owned;
                    for st in subs.iter_mut() {
                        let name = prop(st, "name")?
                            .and_then(|v| v.as_str())
                            .map(|n| js_slice0(js_trim(n), 128))
                            .unwrap_or_default();
                        if !name.is_empty() {
                            valid_names.insert(name);
                        }
                        if let Some(params) = prop(st, "parameters")?
                            && js_truthy(params)
                            && is_js_object(params)
                        {
                            let stripped =
                                crate::codex_tool_schema::strip_codex_unsupported_patterns(params)
                                    .schema;
                            if let Value::Object(_) = &*st {
                                let mut owned = st.clone();
                                if let Value::Object(o) = &mut owned {
                                    o.insert("parameters".into(), stripped);
                                }
                                *st = owned;
                            }
                        }
                    }
                }
                kept.push(tool.clone());
                continue;
            }

            if type_text != "function" {
                if CODEX_PASSTHROUGH_TOOL_TYPES.contains(&type_text.as_str()) {
                    kept.push(tool.clone());
                    continue;
                }
                let fn_truthy = prop(tool, "function")?.is_some_and(js_truthy);
                let name_is_string = prop(tool, "name")?.is_some_and(|v| v.is_string());
                if type_text.is_empty() || fn_truthy || name_is_string {
                    continue;
                }
                if CODEX_HOSTED_TOOL_TYPES.contains(&type_text.as_str()) {
                    kept.push(tool.clone());
                }
                continue;
            }

            // `type === "function"` — flatten the embedded function object.
            let fn_obj = prop(tool, "function")?
                .filter(|f| is_js_object(f) && !f.is_array() && js_truthy(f));
            let raw_name = prop(tool, "name")?
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    fn_obj
                        .and_then(|f| prop(f, "name").ok().flatten())
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            let name = js_trim(&raw_name).to_string();
            if name.is_empty() {
                continue;
            }
            let description = prop(tool, "description")?
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    fn_obj
                        .and_then(|f| prop(f, "description").ok().flatten())
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            let parameters = prop(tool, "parameters")?
                .filter(|p| js_truthy(p) && is_js_object(p) && !p.is_array())
                .or_else(|| {
                    fn_obj
                        .and_then(|f| prop(f, "parameters").ok().flatten())
                        .filter(|p| js_truthy(p) && is_js_object(p) && !p.is_array())
                })
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            let strict = prop(tool, "strict")?
                .filter(|v| v.is_boolean())
                .or_else(|| {
                    fn_obj
                        .and_then(|f| prop(f, "strict").ok().flatten())
                        .filter(|v| v.is_boolean())
                })
                .cloned();

            // `for (const k of Object.keys(tool)) delete tool[k]` then rebuild.
            let stripped =
                crate::codex_tool_schema::strip_codex_unsupported_patterns(&parameters).schema;
            let mut new_tool = Map::new();
            new_tool.insert("type".into(), json!("function"));
            new_tool.insert("name".into(), Value::String(js_slice0(&name, 128)));
            if !description.is_empty() {
                new_tool.insert("description".into(), Value::String(description));
            }
            new_tool.insert("parameters".into(), stripped);
            if let Some(s) = strict {
                new_tool.insert("strict".into(), s);
            }
            kept.push(Value::Object(new_tool));
            valid_names.insert(name);
        }
    }
    if let Value::Object(o) = &mut clone {
        o.insert("tools".into(), Value::Array(kept));
    }

    // Drop `tool_choice` when it names an unknown function.
    let mut tool_choice = prop(&clone, "tool_choice")?.cloned();
    let drop_tc = tool_choice
        .as_ref()
        .is_some_and(|tc| js_truthy(tc) && is_js_object(tc) && !tc.is_array())
        && tool_choice.as_ref().is_some_and(|tc| {
            let Value::Object(o) = tc else {
                return false;
            };
            if !strict_eq_str(o.get("type"), "function") {
                return false;
            }
            let name = o
                .get("name")
                .and_then(|v| v.as_str())
                .map(js_trim)
                .unwrap_or("");
            name.is_empty() || !valid_names.contains(name)
        });
    if drop_tc {
        tool_choice = None;
        if let Value::Object(o) = &mut clone {
            o.remove("tool_choice");
        }
    }
    Ok(Some(ToolNormalization {
        tools: prop(&clone, "tools")?.cloned().unwrap_or(Value::Null),
        tool_choice,
    }))
}

/// Find the first non-blank nested error message, scanning depth-first with a
/// depth cap of 6 (`codex.js:158-179`). `None` is JS `null`.
pub fn find_nested_message(value: &Value, depth: Option<f64>) -> Result<Option<String>, String> {
    find_nested_inner(value, depth.unwrap_or(0.0))
}

fn find_nested_inner(value: &Value, depth: f64) -> Result<Option<String>, String> {
    if !js_truthy(value) || depth > 6.0 || value.is_string() {
        return Ok(None);
    }
    if let Value::Array(items) = value {
        for item in items {
            if let Some(found) = find_nested_inner(item, depth + 1.0)? {
                return Ok(Some(found));
            }
        }
        return Ok(None);
    }
    let Value::Object(o) = value else {
        return Ok(None);
    };

    // The `message` / `error.message` / `response.error.message` fast paths
    // are checked in source order before the recursive `Object.values` walk.
    for candidate in nested_message_candidates(o)? {
        if !candidate.is_empty() {
            return Ok(Some(candidate));
        }
    }
    for child in object_values_js_order(o) {
        if let Some(found) = find_nested_inner(child, depth + 1.0)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn nested_message_candidates(o: &Map<String, Value>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    if let Some(m) = o.get("message").and_then(|v| v.as_str()) {
        out.push(js_trim(m).to_string());
    }
    if let Some(err) = o.get("error")
        && is_js_object(err)
        && !err.is_array()
        && let Value::Object(eo) = err
        && let Some(m) = eo.get("message").and_then(|v| v.as_str())
    {
        out.push(js_trim(m).to_string());
    }
    if let Some(resp) = o.get("response")
        && is_js_object(resp)
        && !resp.is_array()
        && let Value::Object(ro) = resp
        && let Some(err) = ro.get("error")
        && is_js_object(err)
        && !err.is_array()
        && let Value::Object(eo) = err
        && let Some(m) = eo.get("message").and_then(|v| v.as_str())
    {
        out.push(js_trim(m).to_string());
    }
    Ok(out)
}

/// Extract a Codex SSE error message (`codex.js:181-201`).
///
/// The typed signature takes `text: &str` and an arbitrary JS `fallback`
/// (`Value`), returning JS `null` when neither a message nor a truthy
/// fallback exists. A non-string `text` throws the recorded
/// `text?.match is not a function` TypeError; callers with arbitrary text
/// values can use [`extract_sse_error_message_value`].
pub fn extract_sse_error_message(text: &str, fallback: &Value) -> Result<Option<String>, String> {
    if let Some(m) = CAPACITY_PATTERN.find(text) {
        return Ok(Some(m.as_str().to_string()));
    }
    for piece in text.split('\n') {
        let line = piece.strip_suffix('\r').unwrap_or(piece);
        if !line.starts_with("data:") {
            continue;
        }
        let data = js_trim(&line[5..]);
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(data)
            && let Some(msg) = find_nested_inner(&parsed, 0.0)?
        {
            return Ok(Some(msg));
        }
    }
    if js_truthy(fallback) {
        Ok(fallback.as_str().map(str::to_string))
    } else {
        Ok(Some(CODEX_MODEL_CAPACITY_MESSAGE.to_string()))
    }
}

/// `Value` boundary for [`extract_sse_error_message`]: applies JS
/// `String(text || "")` coercion, returning the recorded TypeError for a
/// non-string, non-nullish `text`.
pub fn extract_sse_error_message_value(
    text: &Value,
    fallback: &Value,
) -> Result<Option<String>, String> {
    let s = match text {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => return Err("text?.match is not a function".into()),
    };
    extract_sse_error_message(&s, fallback)
}

// ---- ported engine section ----

use js_values::js;
use js_values::utf16;
/// `cx` (codex) registry model ids whose entries carry `responsesLite: true`,
/// generated from `getProviderModels("cx")` at record time
/// (`open-sse/providers/registry/codex.js` via `withCodexReviewModels` +
/// `normalizeModel`). `isCodexResponsesLiteModel` is a `.some(id === baseId &&
/// responsesLite === true)` — equivalent to membership in this set.
const RESPONSES_LITE_IDS_ENGINE: &[&str] = &[
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6-sol",
    "gpt-6-sol[1m]",
    "gpt-6-luna",
    "gpt-6-luna[1m]",
];

static SERVER_ID_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^(rs|fc|resp|msg)_").expect("valid regex"));

static TRAILING_PAREN_PATTERN_ENGINE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\([^()]+\)\s*$").expect("valid regex"));

static CAPACITY_PATTERN_ENGINE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)Selected model is at capacity\. Please try a different model\.")
        .expect("valid regex")
});

const CODEX_MODEL_CAPACITY_MESSAGE_ENGINE: &str =
    "Selected model is at capacity. Please try a different model.";

// JS `typeof v === "object"` for plain JSON values (arrays included).
fn js_typeof_object(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

/// `JSON.parse(JSON.stringify(v))` — the clone the oracle wrappers apply to
/// `body` before mutating. Transport markers collapse to their JS meaning
/// (`$undefined` drops object props / nulls array slots, `$num` NaN → null,
/// `$utf16` → real string, …) via `js_stringify`.
fn json_clone_value(v: &Value) -> Result<Value, String> {
    match js::js_stringify(v)? {
        Some(text) => serde_json::from_str(&text).map_err(|e| format!("SyntaxError: {e}")),
        // JSON.stringify(undefined) === undefined → JSON.parse throws, but the
        // wrappers guard `body === undefined` first, so this is unreachable
        // for real inputs; kept total anyway.
        None => Ok(js::undefined()),
    }
}

/// `obj[key]` where `obj` is a post-clone plain JSON value. `null`/`undefined`
/// throw the V8 TypeError; primitives box and yield `undefined`.
fn prop_or_type_error<'a>(obj: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match obj {
        Value::Object(o) if !js::is_undef(obj) => Ok(o.get(key)),
        Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
        v if js::is_undef(v) => Err(format!(
            "Cannot read properties of undefined (reading '{key}')"
        )),
        _ => Ok(None),
    }
}

fn prop_or_type_error_mut<'a>(
    obj: &'a mut Value,
    key: &str,
) -> Result<Option<&'a mut Value>, String> {
    if js::is_undef(obj) {
        return Err(format!(
            "Cannot read properties of undefined (reading '{key}')"
        ));
    }
    match obj {
        Value::Object(o) => Ok(o.get_mut(key)),
        Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
        _ => Ok(None),
    }
}

/// Whether a JS string value starts with an ASCII literal (`startsWith`).
fn js_starts_with_value(v: &Value, prefix: &str) -> bool {
    match js::string_units(v) {
        Some(units) => {
            let p = prefix.encode_utf16().collect::<Vec<u16>>();
            units.len() >= p.len() && units[..p.len()] == p[..]
        }
        None => false,
    }
}

/// `Object.values(v)` iteration order for a plain object: canonical array-index
/// keys ascending first, then remaining keys in insertion order.
fn object_values_js_order_value(map: &Map<String, Value>) -> Vec<&Value> {
    let mut indexed: Vec<(u64, &String, &Value)> = Vec::new();
    let mut rest: Vec<(&String, &Value)> = Vec::new();
    for (k, val) in map {
        match js::is_array_index_key(k) {
            Some(n) => indexed.push((n, k, val)),
            None => rest.push((k, val)),
        }
    }
    indexed.sort_by_key(|(n, _, _)| *n);
    indexed
        .into_iter()
        .map(|(_, _, v)| v)
        .chain(rest.into_iter().map(|(_, v)| v))
        .collect()
}

// ─── isCodexResponsesLiteModel ───────────────────────────────────────────────

/// Port of `isCodexResponsesLiteModel` (`oracle.mjs`): `String(model || "")`
/// with the trailing `(...)` suffix stripped, then membership in the `cx`
/// `responsesLite` id set.
pub fn is_codex_responses_lite_model_value(model: Value) -> Result<Value, String> {
    let s = if js::js_truthy(&model) {
        js::js_to_string(&model)
    } else {
        String::new()
    };
    let base = TRAILING_PAREN_PATTERN_ENGINE.replace(&s, "");
    Ok(Value::Bool(
        RESPONSES_LITE_IDS_ENGINE.contains(&base.as_ref()),
    ))
}

// ─── convertSystemToDeveloperRole ────────────────────────────────────────────

/// Port of `convertSystemToDeveloperRole` (`oracle.mjs` wrapper): clone `body`
/// via `JSON.parse(JSON.stringify(body))`, run the verbatim helper on the
/// clone, return the clone.
pub fn convert_system_to_developer_role_value(body: Value) -> Result<Value, String> {
    let mut clone = if js::is_undef(&body) {
        js::undefined()
    } else {
        json_clone_value(&body)?
    };
    convert_system_inner_value(&mut clone)?;
    Ok(clone)
}

/// `_convertSystemToDeveloperRole` — verbatim port.
fn convert_system_inner_value(body: &mut Value) -> Result<(), String> {
    let input = prop_or_type_error_mut(body, "input")?;
    let Some(arr) = input.and_then(|v| v.as_array_mut()) else {
        return Ok(());
    };
    for item in arr.iter_mut() {
        // `!item || typeof item !== "object" || Array.isArray(item)` → skip.
        if !js_typeof_object(item) || item.as_array().is_some() || js::is_undef(item) {
            continue;
        }
        // `item.role === "system" && (!item.type || item.type === "message")`
        let role_is_system = js::strict_eq_str(prop_or_type_error(item, "role")?, "system");
        if !role_is_system {
            continue;
        }
        let type_v = prop_or_type_error(item, "type")?;
        let type_missing_or_falsy = match type_v {
            None => true,
            Some(v) => !js::js_truthy(v),
        };
        let type_is_message = js::strict_eq_str(type_v, "message");
        if (type_missing_or_falsy || type_is_message)
            && let Value::Object(o) = item
        {
            o.insert("role".to_string(), json!("developer"));
        }
    }
    Ok(())
}

// ─── stripStoredItemReferences ───────────────────────────────────────────────

/// Port of `stripStoredItemReferences` (`oracle.mjs` wrapper).
pub fn strip_stored_item_references_value(
    body: Value,
    preserve_lite_prefix: Option<bool>,
) -> Result<Value, String> {
    let mut clone = if js::is_undef(&body) {
        js::undefined()
    } else {
        json_clone_value(&body)?
    };
    strip_stored_inner(&mut clone, preserve_lite_prefix.unwrap_or(false))?;
    Ok(clone)
}

fn strip_stored_inner(body: &mut Value, preserve_lite_prefix: bool) -> Result<(), String> {
    let input = prop_or_type_error_mut(body, "input")?;
    let Some(arr) = input.and_then(|v| v.as_array()) else {
        return Ok(());
    };
    if arr.is_empty() {
        // still reassigns `body.input = body.input.filter(...)` — same value,
        // no observable difference.
        return Ok(());
    }
    let mut kept: Vec<Value> = Vec::with_capacity(arr.len());
    for item in arr.iter() {
        // `typeof item === "string" && SERVER_ID_PATTERN.test(item)` → drop.
        if let Some(units) = js::string_units(item) {
            let text = String::from_utf16_lossy(&units);
            if SERVER_ID_PATTERN.is_match(&text) {
                continue;
            }
            kept.push(item.clone());
            continue;
        }
        // `item && typeof item === "object" && !Array.isArray(item)`
        if js_typeof_object(item)
            && item.as_array().is_none()
            && !js::is_undef(item)
            && let Value::Object(o) = item
        {
            if js::strict_eq_str(o.get("type"), "item_reference") {
                continue;
            }
            let mut cloned_item = item.clone();
            if let Value::Object(io) = &mut cloned_item
                && let Some(id) = io.get("id")
                && js::js_is_string(id)
            {
                let id_units = js::string_units(id).unwrap_or_default();
                let id_text = String::from_utf16_lossy(&id_units);
                if SERVER_ID_PATTERN.is_match(&id_text) {
                    let keep = preserve_lite_prefix
                        && js::strict_eq_str(io.get("role"), "developer")
                        && js_starts_with_value(id, "msg_");
                    if !keep {
                        io.remove("id");
                    }
                }
            }
            kept.push(cloned_item);
            continue;
        }
        kept.push(item.clone());
    }
    if let Value::Object(o) = body {
        o.insert("input".to_string(), Value::Array(kept));
    }
    Ok(())
}

// ─── normalizeCodexTools ─────────────────────────────────────────────────────

const CODEX_HOSTED_TOOL_TYPES_ENGINE: &[&str] = &[
    "image_generation",
    "web_search",
    "web_search_preview",
    "file_search",
    "computer",
    "computer_use_preview",
    "code_interpreter",
    "mcp",
    "local_shell",
    "tool_search",
];

/// `typeof st?.name === "string" ? st.name.trim().slice(0, 128) : ""`
fn subtool_name(st: &Value) -> String {
    let name = match st {
        Value::Object(o) if !js::is_undef(st) => o.get("name"),
        Value::Null => None,
        v if js::is_undef(v) => None,
        _ => None,
    };
    match name {
        Some(n) if js::js_is_string(n) => {
            let units = js::string_units(n).unwrap_or_default();
            let text = String::from_utf16_lossy(&units);
            let trimmed = js::js_trim(&text).to_string();
            // `.slice(0, 128)` counts UTF-16 code units.
            utf16::slice(&trimmed.encode_utf16().collect::<Vec<u16>>(), 0, 128)
        }
        _ => String::new(),
    }
}

/// `st?.parameters && typeof st.parameters === "object"` — truthy object or
/// array (JS `typeof [] === "object"`; `null` is falsy).
fn subtool_parameters_mut(st: &mut Value) -> Option<&mut Value> {
    if js::is_undef(st) {
        return None;
    }
    let Value::Object(o) = st else {
        return None;
    };
    let p = o.get_mut("parameters")?;
    if js::js_truthy(p) && js_typeof_object(p) {
        Some(p)
    } else {
        None
    }
}

/// Port of `normalizeCodexTools` (`oracle.mjs` wrapper).
pub fn normalize_codex_tools_value(body: Value) -> Result<Value, String> {
    let mut clone = if js::is_undef(&body) {
        js::undefined()
    } else {
        json_clone_value(&body)?
    };
    normalize_tools_inner(&mut clone)?;
    Ok(clone)
}

fn normalize_tools_inner(body: &mut Value) -> Result<(), String> {
    let tools = prop_or_type_error_mut(body, "tools")?;
    let Some(tools_arr) = tools.and_then(|v| v.as_array_mut()) else {
        return Ok(());
    };

    let mut valid_names: HashSet<String> = HashSet::new();
    let mut kept: Vec<Value> = Vec::with_capacity(tools_arr.len());

    for tool in tools_arr.iter_mut() {
        // `!tool || typeof tool !== "object" || Array.isArray(tool)` → drop.
        if !js_typeof_object(tool) || tool.as_array().is_some() || js::is_undef(tool) {
            continue;
        }
        let type_text = match prop_or_type_error(tool, "type")? {
            Some(t) if js::js_is_string(t) => js::string_text(t).unwrap_or_default(),
            _ => String::new(),
        };

        if type_text == "namespace" {
            if let Some(subs) =
                prop_or_type_error_mut(tool, "tools")?.and_then(|v| v.as_array_mut())
            {
                for st in subs.iter_mut() {
                    let n = subtool_name(st);
                    if !n.is_empty() {
                        valid_names.insert(n);
                    }
                    if let Some(p) = subtool_parameters_mut(st) {
                        let stripped =
                            crate::codex_tool_schema::strip_codex_unsupported_patterns(p).schema;
                        *p = stripped;
                    }
                }
            }
            kept.push(tool.clone());
            continue;
        }

        if type_text != "function" {
            if type_text == "custom" {
                kept.push(tool.clone());
                continue;
            }
            let fn_truthy = prop_or_type_error(tool, "function")?.is_some_and(js::js_truthy);
            let name_is_string = prop_or_type_error(tool, "name")?.is_some_and(js::js_is_string);
            if type_text.is_empty() || fn_truthy || name_is_string {
                continue;
            }
            if CODEX_HOSTED_TOOL_TYPES_ENGINE.contains(&type_text.as_str()) {
                kept.push(tool.clone());
            }
            continue;
        }

        // type === "function" — flatten Chat-Completions shape.
        let fn_obj = match prop_or_type_error(tool, "function")? {
            Some(f)
                if js_typeof_object(f)
                    && f.as_array().is_none()
                    && !js::is_undef(f)
                    && js::js_truthy(f) =>
            {
                Some(f.clone())
            }
            _ => None,
        };
        let raw_name = match prop_or_type_error(tool, "name")? {
            Some(n) if js::js_is_string(n) => js::string_text(n).unwrap_or_default(),
            _ => match fn_obj
                .as_ref()
                .and_then(|f| f.as_object())
                .and_then(|o| o.get("name"))
            {
                Some(n) if js::js_is_string(n) => js::string_text(n).unwrap_or_default(),
                _ => String::new(),
            },
        };
        let name = js::js_trim(&raw_name).to_string();
        if name.is_empty() {
            continue;
        }
        let description = match prop_or_type_error(tool, "description")? {
            Some(d) if js::js_is_string(d) => js::string_text(d).unwrap_or_default(),
            _ => match fn_obj
                .as_ref()
                .and_then(|f| f.as_object())
                .and_then(|o| o.get("description"))
            {
                Some(d) if js::js_is_string(d) => js::string_text(d).unwrap_or_default(),
                _ => String::new(),
            },
        };
        let parameters = {
            let tp = prop_or_type_error(tool, "parameters")?;
            let tp_ok = tp
                .is_some_and(|p| js::js_truthy(p) && js_typeof_object(p) && p.as_array().is_none());
            if tp_ok {
                tp.cloned().unwrap_or(Value::Null)
            } else {
                let fp = fn_obj
                    .as_ref()
                    .and_then(|f| f.as_object())
                    .and_then(|o| o.get("parameters"));
                match fp {
                    Some(p)
                        if js::js_truthy(p) && js_typeof_object(p) && p.as_array().is_none() =>
                    {
                        p.clone()
                    }
                    _ => json!({ "type": "object", "properties": {} }),
                }
            }
        };
        let strict = match prop_or_type_error(tool, "strict")? {
            Some(s) if matches!(s, Value::Bool(_)) => s.clone(),
            _ => fn_obj
                .as_ref()
                .and_then(|f| f.as_object())
                .and_then(|o| o.get("strict"))
                .cloned()
                .unwrap_or(Value::Null),
        };

        // `for (const k_ENGINE of Object.keys(tool)) delete tool[k]` then rebuild.
        let stripped_params =
            crate::codex_tool_schema::strip_codex_unsupported_patterns(&parameters).schema;
        let mut new_tool = Map::new();
        new_tool.insert("type".to_string(), json!("function"));
        new_tool.insert("name".to_string(), Value::String(js_slice0_str(&name, 128)));
        if js::js_truthy(&Value::String(description.clone())) {
            new_tool.insert("description".to_string(), Value::String(description));
        }
        new_tool.insert("parameters".to_string(), stripped_params);
        if let Value::Bool(b) = strict {
            new_tool.insert("strict".to_string(), Value::Bool(b));
        }
        kept.push(Value::Object(new_tool));
        valid_names.insert(name);
    }

    // `body.tools = body.tools.filter(...)`
    if let Value::Object(o) = body {
        o.insert("tools".to_string(), Value::Array(kept));
    }

    // Drop tool_choice if it references an unknown function name.
    let tc = prop_or_type_error(body, "tool_choice")?;
    let drop_tc = match tc {
        Some(t)
            if js::js_truthy(t)
                && js_typeof_object(t)
                && t.as_array().is_none()
                && !js::is_undef(t) =>
        {
            if let Value::Object(to) = t {
                if js::strict_eq_str(to.get("type"), "function") {
                    let n = match to.get("name") {
                        Some(nm) if js::js_is_string(nm) => {
                            js::js_trim(&js::string_text(nm).unwrap_or_default()).to_string()
                        }
                        _ => String::new(),
                    };
                    n.is_empty() || !valid_names.contains(&n)
                } else {
                    false
                }
            } else {
                false
            }
        }
        _ => false,
    };
    if drop_tc && let Value::Object(o) = body {
        o.remove("tool_choice");
    }
    Ok(())
}

/// `.slice(0, n)` on an already-Rust string (names were trimmed in JS-land).
fn js_slice0_str(s: &str, n: usize) -> String {
    utf16::slice(&s.encode_utf16().collect::<Vec<u16>>(), 0, n)
}

// ─── findNestedMessage ───────────────────────────────────────────────────────

/// Port of `findNestedMessage` (`oracle.mjs`).
pub fn find_nested_message_value(value: Value, depth: Option<f64>) -> Result<Value, String> {
    let d = depth.unwrap_or(0.0);
    Ok(match find_nested_inner_value(&value, d)? {
        Some(s) => Value::String(s),
        None => Value::Null,
    })
}

fn find_nested_inner_value(value: &Value, depth: f64) -> Result<Option<String>, String> {
    if !js::js_truthy(value) || depth > 6.0 || js::js_is_string(value) {
        return Ok(None);
    }
    if let Value::Array(items) = value {
        for item in items {
            if let Some(found) = find_nested_inner_value(item, depth + 1.0)? {
                return Ok(Some(found));
            }
        }
        return Ok(None);
    }
    if !js_typeof_object(value) {
        return Ok(None);
    }
    // Transport markers for non-plain JS types have no enumerable own
    // properties that `findNestedMessage` reads (Map/Set/Date → `Object.values`
    // is `[]`; TypedArray/Buffer → indexed numbers only).
    if let Value::Object(o) = value
        && o.len() == 1
    {
        for k in [
            "$map", "$set", "$date", "$bigint", "$bytes", "$buffer", "$num",
        ] {
            if o.contains_key(k) {
                return Ok(None);
            }
        }
    }
    if let Value::Object(o) = value {
        if let Some(m) = o.get("message")
            && js::js_is_string(m)
        {
            let text = js::string_text(m).unwrap_or_default();
            if !js::js_trim(&text).is_empty() {
                return Ok(Some(text));
            }
        }
        // `value.error?.message`
        if let Some(err) = o.get("error")
            && js_typeof_object(err)
            && !err.as_array().is_some()
            && let Value::Object(eo) = err
            && let Some(m) = eo.get("message")
            && js::js_is_string(m)
        {
            let text = js::string_text(m).unwrap_or_default();
            if !js::js_trim(&text).is_empty() {
                return Ok(Some(text));
            }
        }
        // `value.response?.error?.message`
        if let Some(resp) = o.get("response")
            && js_typeof_object(resp)
            && resp.as_array().is_none()
            && let Value::Object(ro) = resp
            && let Some(err) = ro.get("error")
            && js_typeof_object(err)
            && err.as_array().is_none()
            && let Value::Object(eo) = err
            && let Some(m) = eo.get("message")
            && js::js_is_string(m)
        {
            let text = js::string_text(m).unwrap_or_default();
            if !js::js_trim(&text).is_empty() {
                return Ok(Some(text));
            }
        }
        for child in object_values_js_order_value(o) {
            if let Some(found) = find_nested_inner_value(child, depth + 1.0)? {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

// ─── extractSseErrorMessage ──────────────────────────────────────────────────

/// Port of `extractSseErrorMessage` (`oracle.mjs`).
pub fn extract_sse_error_message_wire(text: Value, fallback: Value) -> Result<Value, String> {
    // `text?.match(/Selected model is at capacity…/i)?.[0]`
    if !js::is_undef(&text) && !matches!(text, Value::Null) {
        if js::js_is_string(&text) {
            let s = js::string_text(&text).unwrap_or_default();
            if let Some(m) = CAPACITY_PATTERN_ENGINE.find(&s) {
                return Ok(Value::String(m.as_str().to_string()));
            }
        } else {
            return Err("text?.match is not a function".into());
        }
    }

    // `String(text || "").split(/\r?\n/)` — split on `\n`; a `\r` immediately
    // before a `\n` belongs to the separator, a trailing `\r` on the last
    // piece does not.
    let joined = if js::js_truthy(&text) {
        js::js_to_string(&text)
    } else {
        String::new()
    };
    let pieces: Vec<&str> = joined.split('\n').collect();
    for (i, &piece) in pieces.iter().enumerate() {
        let line = if i + 1 < pieces.len() {
            piece.strip_suffix('\r').unwrap_or(piece)
        } else {
            piece
        };
        if !line.starts_with("data:") {
            continue;
        }
        let data = js::js_trim(&line[5..]).to_string();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(&data)
            && let Some(msg) = find_nested_inner_value(&parsed, 0.0)?
        {
            return Ok(Value::String(msg));
        }
    }

    // `fallback || CODEX_MODEL_CAPACITY_MESSAGE_ENGINE`
    if js::js_truthy(&fallback) {
        Ok(fallback)
    } else {
        Ok(Value::String(
            CODEX_MODEL_CAPACITY_MESSAGE_ENGINE.to_string(),
        ))
    }
}

// ─── _compact / internal-flag request preparation ───────────────────────────
//
// Oracle: `CodexExecutor.transformRequest` (`codex.js:415-416`) records
// `this._isCompact = !!body._compact` and `delete body._compact`;
// `buildUrl` (`codex.js:243-246`) then returns `` `${base}/compact` ``
// when compact, the plain base otherwise. The only other internal
// (`_`-prefixed) flag `transformRequest` consumes is
// `_autoCodexWebSearch` (`codex.js:424-428`): strictly `=== true`
// registers a hosted `web_search` tool (unless one is already present),
// and the flag is deleted either way. Both flags are set upstream of
// the executor (`api/v1/responses/compact/route.js:30` sets
// `body._compact = true`) and must never reach the Codex backend.
//
// Deliberate divergence from the oracle's mechanics, not its intent:
// the oracle executor is a process-wide singleton
// (`executors/index.js:50`) and `BaseExecutor.execute` calls
// `buildUrl` BEFORE `transformRequest` (`base.js:129-130`), so
// `_isCompact` lags one request behind (first compact request goes to
// the plain endpoint; the next plain request goes to `/compact`).
// This port resolves compact state atomically per request instead of
// reproducing that stale-state bug.

/// Internal body flags the Codex executor consumes and strips before
/// the request is sent upstream (`codex.js:416,425`).
pub const CODEX_INTERNAL_FLAGS: &[&str] = &["_compact", "_autoCodexWebSearch"];

/// One prepared Codex upstream request: the URL to POST to and the
/// body to send, with internal flags already consumed.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexRequestPlan {
    /// Upstream URL — `base` verbatim, or `base + "/compact"`.
    pub url: String,
    /// Request body with [`CODEX_INTERNAL_FLAGS`] removed (and the
    /// `_autoCodexWebSearch` tool registration applied).
    pub body: Value,
    /// Whether this is a compact request (`!!body._compact`).
    pub is_compact: bool,
}

/// Port of `CodexExecutor.buildUrl` (`codex.js:243-246`): append
/// `/compact` to the base URL verbatim when compact.
pub fn codex_build_url(base_url: &str, is_compact: bool) -> String {
    if is_compact {
        format!("{base_url}/compact")
    } else {
        base_url.to_string()
    }
}

/// Consume the Codex internal flags from `body` in place, mirroring
/// `transformRequest` (`codex.js:415-416,424-428`). Returns whether
/// the request is compact (JS truthiness of `_compact`, so `1`,
/// `"yes"`, `{}`, `[]` count; `false`, `0`, `""`, `null`, absent do
/// not). `_autoCodexWebSearch === true` (strictly boolean) appends a
/// hosted `web_search` tool unless one is already present; a
/// non-array `tools` is replaced, exactly as the oracle's spread
/// does. A non-object body is left untouched and is never compact
/// (JS property reads on primitives yield `undefined`).
pub fn strip_codex_internal_flags(body: &mut Value) -> bool {
    let (is_compact, auto_web_search) = take_codex_internal_flags(body);
    if auto_web_search {
        apply_auto_web_search(body);
    }
    is_compact
}

/// Remove the internal flags from `body`, returning
/// `(is_compact, auto_web_search)` as the oracle reads them.
fn take_codex_internal_flags(body: &mut Value) -> (bool, bool) {
    let Value::Object(obj) = body else {
        return (false, false);
    };
    let is_compact = obj.remove("_compact").as_ref().is_some_and(js_truthy);
    let auto_web_search = obj.remove("_autoCodexWebSearch") == Some(Value::Bool(true));
    (is_compact, auto_web_search)
}

/// Read the internal flags without removing them (for a flag source
/// body that is not the body being sent upstream).
fn peek_codex_internal_flags(body: &Value) -> (bool, bool) {
    let Value::Object(obj) = body else {
        return (false, false);
    };
    (
        obj.get("_compact").is_some_and(js_truthy),
        obj.get("_autoCodexWebSearch") == Some(&Value::Bool(true)),
    )
}

/// Register the hosted `web_search` tool (`codex.js:426-428`).
fn apply_auto_web_search(body: &mut Value) {
    let Value::Object(obj) = body else {
        return;
    };
    let has_web_search = obj
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| tool.get("type").and_then(Value::as_str) == Some("web_search"))
        });
    if !has_web_search {
        let mut tools = match obj.remove("tools") {
            Some(Value::Array(tools)) => tools,
            _ => Vec::new(),
        };
        tools.push(json!({"type": "web_search"}));
        obj.insert("tools".to_string(), Value::Array(tools));
    }
}

/// Prepare one Codex upstream request from the resolved base URL and
/// the (translated) request body: strip the internal flags and pick
/// the plain or `/compact` URL atomically, so the flag and the URL
/// can never disagree. The caller's `body` is not mutated.
pub fn prepare_codex_request(base_url: &str, body: &Value) -> CodexRequestPlan {
    prepare_codex_request_from(base_url, body, body)
}

/// Like [`prepare_codex_request`], but the internal flags are read
/// from `flag_source` as well as from `upstream_body`. This is the
/// shape the server dispatch needs: `/v1/responses/compact` flags the
/// original client body, which then passes through the
/// chat→Responses translator before reaching the Codex executor, and
/// the translator does not carry `_compact` /
/// `_autoCodexWebSearch` into the translated body. Flags found in
/// either body take effect; the sent body never contains them.
/// Neither input is mutated.
pub fn prepare_codex_request_from(
    base_url: &str,
    upstream_body: &Value,
    flag_source: &Value,
) -> CodexRequestPlan {
    let mut body = upstream_body.clone();
    let (body_compact, body_auto) = take_codex_internal_flags(&mut body);
    let (source_compact, source_auto) = peek_codex_internal_flags(flag_source);
    let is_compact = body_compact || source_compact;
    if body_auto || source_auto {
        apply_auto_web_search(&mut body);
    }
    CodexRequestPlan {
        url: codex_build_url(base_url, is_compact),
        body,
        is_compact,
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    const BASE: &str = "https://chatgpt.com/backend-api/codex/responses";

    /// Mock upstream: records exactly what a fetch would send.
    #[derive(Default)]
    struct MockUpstream {
        sent: Vec<(String, Value)>,
    }

    impl MockUpstream {
        fn post(&mut self, base_url: &str, body: &Value) -> CodexRequestPlan {
            let plan = prepare_codex_request(base_url, body);
            self.sent.push((plan.url.clone(), plan.body.clone()));
            plan
        }
    }

    #[test]
    fn compact_request_hits_compact_url_without_flag_in_body() {
        let mut mock = MockUpstream::default();
        let body = json!({
            "model": "gpt-5.3-codex",
            "input": [{"type": "message", "role": "user", "content": "hi"}],
            "_compact": true,
        });
        let plan = mock.post(BASE, &body);
        assert!(plan.is_compact);
        assert_eq!(plan.url, format!("{BASE}/compact"));
        assert_eq!(mock.sent.len(), 1);
        let (url, sent_body) = &mock.sent[0];
        assert_eq!(
            url,
            "https://chatgpt.com/backend-api/codex/responses/compact"
        );
        assert!(sent_body.get("_compact").is_none(), "body: {sent_body}");
        assert_eq!(sent_body["model"], "gpt-5.3-codex");
        assert_eq!(sent_body["input"][0]["content"], "hi");
        // Caller's body is not mutated.
        assert_eq!(body["_compact"], true);
    }

    #[test]
    fn plain_request_hits_plain_url() {
        let mut mock = MockUpstream::default();
        let plan = mock.post(BASE, &json!({"model": "gpt-5.3-codex", "input": []}));
        assert!(!plan.is_compact);
        assert_eq!(mock.sent[0].0, BASE);
    }

    #[test]
    fn compact_state_does_not_leak_into_next_request() {
        // Regression vs the oracle singleton: buildUrl runs before
        // transformRequest there, so compact lags one request. Here
        // each request resolves independently, in order.
        let mut mock = MockUpstream::default();
        mock.post(BASE, &json!({"_compact": true, "input": []}));
        mock.post(BASE, &json!({"input": []}));
        mock.post(BASE, &json!({"_compact": true, "input": []}));
        let urls: Vec<&str> = mock.sent.iter().map(|(u, _)| u.as_str()).collect();
        assert_eq!(
            urls,
            [
                format!("{BASE}/compact").as_str(),
                BASE,
                format!("{BASE}/compact").as_str(),
            ]
        );
        for (_, sent_body) in &mock.sent {
            assert!(sent_body.get("_compact").is_none(), "body: {sent_body}");
        }
    }

    #[test]
    fn compact_uses_js_truthiness_and_always_strips() {
        for (flag, expected) in [
            (json!(true), true),
            (json!(1), true),
            (json!("yes"), true),
            (json!({}), true),
            (json!([]), true),
            (json!(false), false),
            (json!(0), false),
            (json!(""), false),
            (Value::Null, false),
        ] {
            let plan = prepare_codex_request(BASE, &json!({"_compact": flag, "input": []}));
            assert_eq!(plan.is_compact, expected, "flag: {flag}");
            assert_eq!(
                plan.url,
                if expected {
                    format!("{BASE}/compact")
                } else {
                    BASE.to_string()
                },
                "flag: {flag}"
            );
            assert!(plan.body.get("_compact").is_none(), "flag: {flag}");
        }
    }

    #[test]
    fn auto_web_search_flag_registers_tool_and_is_stripped() {
        let plan = prepare_codex_request(
            BASE,
            &json!({"input": [], "_autoCodexWebSearch": true, "_compact": true}),
        );
        assert_eq!(plan.url, format!("{BASE}/compact"));
        assert!(plan.body.get("_autoCodexWebSearch").is_none());
        assert!(plan.body.get("_compact").is_none());
        assert_eq!(plan.body["tools"], json!([{"type": "web_search"}]));
    }

    #[test]
    fn auto_web_search_does_not_duplicate_existing_tool() {
        let plan = prepare_codex_request(
            BASE,
            &json!({
                "input": [],
                "_autoCodexWebSearch": true,
                "tools": [{"type": "web_search"}, {"type": "function", "name": "f"}],
            }),
        );
        assert_eq!(
            plan.body["tools"],
            json!([{"type": "web_search"}, {"type": "function", "name": "f"}])
        );
    }

    #[test]
    fn auto_web_search_requires_strict_true_and_replaces_non_array_tools() {
        // `=== true` in the oracle: truthy non-booleans register nothing.
        for flag in [json!(1), json!("true"), json!(false)] {
            let plan =
                prepare_codex_request(BASE, &json!({"input": [], "_autoCodexWebSearch": flag}));
            assert!(
                plan.body.get("_autoCodexWebSearch").is_none(),
                "flag: {flag}"
            );
            assert!(plan.body.get("tools").is_none(), "flag: {flag}");
        }
        // Oracle spread: non-array tools become just the hosted tool.
        let plan = prepare_codex_request(
            BASE,
            &json!({"input": [], "_autoCodexWebSearch": true, "tools": "nope"}),
        );
        assert_eq!(plan.body["tools"], json!([{"type": "web_search"}]));
        // Existing tools are kept, hosted tool appended last.
        let plan = prepare_codex_request(
            BASE,
            &json!({
                "input": [],
                "_autoCodexWebSearch": true,
                "tools": [{"type": "function", "name": "f"}],
            }),
        );
        assert_eq!(
            plan.body["tools"],
            json!([{"type": "function", "name": "f"}, {"type": "web_search"}])
        );
    }

    #[test]
    fn non_object_body_is_plain_and_untouched() {
        for body in [json!("text"), json!(42), Value::Null, json!([1, 2])] {
            let plan = prepare_codex_request(BASE, &body);
            assert!(!plan.is_compact);
            assert_eq!(plan.url, BASE);
            assert_eq!(plan.body, body);
        }
    }

    #[test]
    fn flags_survive_translation_via_flag_source() {
        // Server shape: compact route flags the client body, the
        // translator drops the flags, the executor must still switch
        // URL and must not re-emit them.
        let client_body = json!({
            "model": "cx/gpt-5.3-codex",
            "input": "summarize",
            "_compact": true,
            "_autoCodexWebSearch": true,
        });
        let translated = json!({
            "model": "gpt-5.3-codex",
            "input": [{"type": "message", "role": "user", "content": "summarize"}],
            "stream": true,
        });
        let mut mock = MockUpstream::default();
        let plan = prepare_codex_request_from(BASE, &translated, &client_body);
        mock.sent.push((plan.url.clone(), plan.body.clone()));
        assert!(plan.is_compact);
        assert_eq!(mock.sent[0].0, format!("{BASE}/compact"));
        assert!(mock.sent[0].1.get("_compact").is_none());
        assert!(mock.sent[0].1.get("_autoCodexWebSearch").is_none());
        assert_eq!(mock.sent[0].1["tools"], json!([{"type": "web_search"}]));
        // Unflagged source + unflagged translated body stays plain.
        let plan = prepare_codex_request_from(BASE, &translated, &json!({"input": "x"}));
        assert!(!plan.is_compact);
        assert_eq!(plan.url, BASE);
        assert!(plan.body.get("tools").is_none());
    }

    #[test]
    fn build_url_appends_verbatim() {
        assert_eq!(codex_build_url(BASE, false), BASE);
        assert_eq!(codex_build_url(BASE, true), format!("{BASE}/compact"));
        // No normalization: a trailing slash doubles, as in the oracle
        // template literal. Callers pass the resolved endpoint URL.
        assert_eq!(
            codex_build_url("https://example.test/responses/", true),
            "https://example.test/responses//compact"
        );
    }
}
