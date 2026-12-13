#![forbid(unsafe_code)]

//! Tool normalization before dispatch — real-Rust port of 9router
//! `open-sse/utils/toolDeduper.js` (`dedupeTools`), migrated off the
//! `js/9router/open-sse/utils/toolDeduper.js` (the JS wrapper replays the
//! returned `edits` onto `opts.messages`).
//!
//! Semantics, mirroring the recorded JS original:
//! - `tools` that is not a non-empty array is returned unchanged with an
//!   empty `stripped` list (the JS wrapper's early return produces the
//!   same shape).
//! - **Claude MCP dedup** (`opts.clientTool === "claude"` only): three rule
//!   sets — an MCP trigger tool (`mcp__exa__*`, `mcp__tavily__*`,
//!   `mcp__browsermcp__*`) strips the corresponding built-in tools
//!   (`WebSearch`, `WebFetch`, `mcp__workspace__web_fetch`,
//!   `mcp__Claude_in_Chrome__*`).
//! - **DeepSeek exact-name dedup** (`opts.model` resolves to a
//!   `deepseek-*` id after the `(level)` suffix strip and last `/`
//!   segment): first definition wins, later duplicates are dropped and
//!   reported in `stripped`.
//! - **`tool_reference` cleanup**: `tool_result` blocks in
//!   `opts.messages` whose `content` parts name a stripped tool are
//!   rewritten — kept parts preserved, or a single
//!   `[{type:"text", text:"[Tool X is unavailable]…"}]` note when nothing
//!   remains. The port cannot mutate the caller's messages, so the
//!   rewrites are returned as [`ContentEdit`]s; the JS wrapper (and Rust
//!   callers via [`apply_edits`]) replay them.
//!
//! [`dedupe_tools`]; `tests/unit.rs` covers the domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bytes":…}`, `{"$map":…}`,
//!   the typed API treats them as ordinary objects. Recorded cases
//!   containing markers are skipped and counted.
//! - **`opts: Option`.** JS `dedupeTools(tools)` defaults `opts` to `{}`
//!   for `undefined` and throws `TypeError` for `null`; `None` models
//!   `undefined`/absent. A `null` options object is unrepresentable —
//! - **SameValueZero fallback.** For non-primitive tool names JS compares
//!   by reference identity; the typed API falls back to deep equality
//!   (names are strings in every real case — see `port.rs`).
//! - **`opts` non-object values** (string/number/bool/array) read as "no
//!   options" — matching JS property access yielding `undefined`.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/toolDeduper.js` keep working during the
//! JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

// ---- JS-semantics helpers (plain JSON only) --------------------------------

/// JS truthiness for plain JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Named property read; only plain objects have members.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `String(v)` for the plain-JSON domain (template literals, `.test()`).
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS strict equality `===` between a name value and a string literal.
fn strict_eq_str(name: &Value, s: &str) -> bool {
    matches!(name, Value::String(x) if x == s)
}

/// SameValueZero for Set membership on plain JSON. Non-primitives fall
/// back to deep equality — JS would use reference identity, but names
/// reaching here are strings in every real case.
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (
                x.as_f64().unwrap_or(f64::NAN),
                y.as_f64().unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(_), _) | (Value::Object(_), _) => a == b,
        _ => false,
    }
}

fn set_has(set: &[Value], v: &Value) -> bool {
    set.iter().any(|x| same_value_zero(x, v))
}

fn set_add(set: &mut Vec<Value>, v: Value) {
    if !set_has(set, &v) {
        set.push(v);
    }
}

// ---- dedup rules --------------------------------------------------------------

// CLAUDE_BLOCK constants used by the source (translator/schema/blocks.js).
const BLOCK_TEXT: &str = "text";
const BLOCK_TOOL_RESULT: &str = "tool_result";
const BLOCK_TOOL_REFERENCE: &str = "tool_reference";

// DEDUP_RULES: string patterns are exact `===`, regex patterns are `^lit`
// prefixes with no flags — equivalent to `starts_with` on the ToString'd name.
#[derive(Clone, Copy)]
enum Pat {
    Exact(&'static str),
    Prefix(&'static str),
}

struct Rule {
    triggers: &'static [Pat],
    strip: &'static [Pat],
}

static RULE_EXA_STRIP: &[Pat] = &[
    Pat::Exact("WebSearch"),
    Pat::Exact("WebFetch"),
    Pat::Exact("mcp__workspace__web_fetch"),
];
static RULE_TAVILY_STRIP: &[Pat] = &[
    Pat::Exact("WebSearch"),
    Pat::Exact("WebFetch"),
    Pat::Exact("mcp__workspace__web_fetch"),
];
static RULE_BROWSER_STRIP: &[Pat] = &[Pat::Prefix("mcp__Claude_in_Chrome__")];

static DEDUP_RULES: &[Rule] = &[
    Rule {
        triggers: &[
            Pat::Exact("mcp__exa__web_search_exa"),
            Pat::Exact("mcp__exa__web_fetch_exa"),
        ],
        strip: RULE_EXA_STRIP,
    },
    Rule {
        triggers: &[
            Pat::Exact("mcp__tavily__tavily_search"),
            Pat::Exact("mcp__tavily__tavily_extract"),
        ],
        strip: RULE_TAVILY_STRIP,
    },
    Rule {
        triggers: &[Pat::Prefix("mcp__browsermcp__")],
        strip: RULE_BROWSER_STRIP,
    },
];

/// `matches(name, pattern)` — string patterns are `===`, regex `^lit`
/// prefixes test `String(name)`.
fn matches(name: &Value, pat: &Pat) -> bool {
    match pat {
        Pat::Exact(s) => strict_eq_str(name, s),
        Pat::Prefix(p) => js_to_string(name).starts_with(p),
    }
}

/// `t?.name || t?.function?.name || ""`
fn get_tool_name(t: &Value) -> Value {
    let name = prop(t, "name");
    if name.is_some_and(js_truthy) {
        return name.unwrap().clone();
    }
    let fname = prop(t, "function").and_then(|f| prop(f, "name"));
    if fname.is_some_and(js_truthy) {
        return fname.unwrap().clone();
    }
    Value::String(String::new())
}

static RE_DEEPSEEK_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^deepseek-").unwrap());
static RE_TRAILING_PAREN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\([^()]+\)\s*$").unwrap());

/// `isDeepSeekModel(modelId)` — non-strings and `""` are false; the id is
/// stripped of a trailing `(level)` suffix and reduced to its last `/`
/// segment before the `(?i)^deepseek-` test.
fn is_deepseek_model(model: Option<&Value>) -> bool {
    let Some(Value::String(s)) = model else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    let no_paren = RE_TRAILING_PAREN.replace(s, "");
    let trimmed = no_paren.trim();
    let base = match trimmed.rfind('/') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    };
    RE_DEEPSEEK_PREFIX.is_match(base)
}

// ---- public API ----------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct DedupeOptions {
    /// `opts.clientTool` — only the exact string `"claude"` enables the
    /// MCP-equivalent dedup rules.
    pub client_tool: Option<Value>,
    /// `opts.model` — model id, may carry a `(level)` thinking suffix.
    pub model: Option<Value>,
    /// `opts.messages` — translated messages; `tool_reference` blocks
    /// naming a stripped tool are rewritten via [`ContentEdit`]s.
    pub messages: Option<Value>,
}

impl DedupeOptions {
    /// Extract the options from a plain-JSON `opts` object. Non-object
    /// values yield all-`None` (JS property access returns `undefined`).
    pub fn from_value(opts: &Value) -> Self {
        Self {
            client_tool: prop(opts, "clientTool").cloned(),
            model: prop(opts, "model").cloned(),
            messages: prop(opts, "messages").cloned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContentEdit {
    /// Index into the `messages` array.
    pub msg: usize,
    /// Index into the message's `content` array.
    pub block: usize,
    /// Replacement `content` value for that block.
    pub content: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DedupeOutcome {
    pub tools: Value,
    pub stripped: Vec<Value>,
    pub edits: Vec<ContentEdit>,
}

/// Replay [`ContentEdit`]s onto a `messages` value, mutating it in place —
/// the Rust equivalent of the JS wrapper's `block.content = e.content`
/// loop. Edits pointing outside the array shape are ignored, matching the
/// JS `if (block)` guard.
pub fn apply_edits(messages: &mut Value, edits: &[ContentEdit]) {
    let Some(msgs) = messages.as_array_mut() else {
        return;
    };
    for edit in edits {
        let Some(content) = msgs
            .get_mut(edit.msg)
            .and_then(|m| m.get_mut("content"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        if let Some(block) = content.get_mut(edit.block)
            && block.is_object()
        {
            block["content"] = edit.content.clone();
        }
    }
}

fn strict_eq_str_opt(v: Option<&Value>, s: &str) -> bool {
    v.is_some_and(|x| strict_eq_str(x, s))
}

/// Port of `cleanStrippedToolReferences` — returns the edits the caller
/// replays via [`apply_edits`].
fn clean_stripped_tool_references(
    messages: Option<&Value>,
    stripped_names: &[Value],
) -> Vec<ContentEdit> {
    let mut edits = Vec::new();
    if stripped_names.is_empty() {
        return edits;
    }
    let Some(Value::Array(msgs)) = messages else {
        return edits;
    };
    for (mi, msg) in msgs.iter().enumerate() {
        let Some(Value::Array(content)) = prop(msg, "content") else {
            continue;
        };
        for (bi, block) in content.iter().enumerate() {
            // block?.type !== "tool_result" || !Array.isArray(block.content)
            if !strict_eq_str_opt(prop(block, "type"), BLOCK_TOOL_RESULT) {
                continue;
            }
            let Some(Value::Array(parts)) = prop(block, "content") else {
                continue;
            };
            // removed = parts that are tool_reference naming a stripped tool
            let removed_idx: Vec<usize> = parts
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    strict_eq_str_opt(prop(p, "type"), BLOCK_TOOL_REFERENCE)
                        && prop(p, "tool_name").is_some_and(|n| set_has(stripped_names, n))
                })
                .map(|(i, _)| i)
                .collect();
            if removed_idx.is_empty() {
                continue;
            }
            let kept: Vec<Value> = parts
                .iter()
                .enumerate()
                .filter(|(i, _)| !removed_idx.contains(i))
                .map(|(_, p)| p.clone())
                .collect();
            let new_content = if !kept.is_empty() {
                Value::Array(kept)
            } else {
                // [{ type: "text", text: "[Tool X is unavailable]\n..." }]
                let text = removed_idx
                    .iter()
                    .map(|&i| {
                        format!(
                            "[Tool {} is unavailable]",
                            js_to_string(prop(&parts[i], "tool_name").unwrap_or(&Value::Null))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut note = Map::new();
                note.insert("type".to_string(), Value::String(BLOCK_TEXT.to_string()));
                note.insert("text".to_string(), Value::String(text));
                Value::Array(vec![Value::Object(note)])
            };
            edits.push(ContentEdit {
                msg: mi,
                block: bi,
                content: new_content,
            });
        }
    }
    edits
}

/// Port of `dedupeTools` (`open-sse/utils/toolDeduper.js`) — the typed
/// domain version returning `{ tools, stripped, edits }` in one struct.
///
/// `opts` is `None` for the JS `opts = {}` default (`undefined`/absent).
pub fn dedupe_tools(tools: &Value, opts: Option<&DedupeOptions>) -> DedupeOutcome {
    let empty = DedupeOptions::default();
    let opts = opts.unwrap_or(&empty);
    if !matches!(tools, Value::Array(a) if !a.is_empty()) {
        return DedupeOutcome {
            tools: tools.clone(),
            stripped: Vec::new(),
            edits: Vec::new(),
        };
    }
    let tool_items = tools.as_array().unwrap();

    let is_claude = opts
        .client_tool
        .as_ref()
        .is_some_and(|v| strict_eq_str(v, "claude"));

    let names: Vec<Value> = tool_items.iter().map(get_tool_name).collect();
    let mut to_strip: Vec<Value> = Vec::new();
    let mut to_drop: Vec<usize> = Vec::new();

    if is_claude {
        for rule in DEDUP_RULES {
            let has_trigger = names
                .iter()
                .any(|n| rule.triggers.iter().any(|p| matches(n, p)));
            if !has_trigger {
                continue;
            }
            for n in &names {
                if rule.strip.iter().any(|p| matches(n, p)) {
                    set_add(&mut to_strip, n.clone());
                }
            }
        }
    }

    if is_deepseek_model(opts.model.as_ref()) {
        let mut seen: Vec<Value> = Vec::new();
        for (i, t) in tool_items.iter().enumerate() {
            let n = get_tool_name(t);
            if !js_truthy(&n) {
                continue;
            }
            if set_has(&seen, &n) {
                if !to_drop.contains(&i) {
                    to_drop.push(i);
                }
            } else {
                set_add(&mut seen, n);
            }
        }
    }

    if to_strip.is_empty() && to_drop.is_empty() {
        return DedupeOutcome {
            tools: tools.clone(),
            stripped: Vec::new(),
            edits: Vec::new(),
        };
    }

    let edits = clean_stripped_tool_references(opts.messages.as_ref(), &to_strip);

    let out_tools: Vec<Value> = tool_items
        .iter()
        .enumerate()
        .filter(|(i, t)| !to_drop.contains(i) && !set_has(&to_strip, &get_tool_name(t)))
        .map(|(_, t)| t.clone())
        .collect();

    let mut stripped_items: Vec<Value> = to_drop
        .iter()
        .map(|&i| get_tool_name(&tool_items[i]))
        .collect();
    stripped_items.extend(to_strip.iter().cloned());

    DedupeOutcome {
        tools: Value::Array(out_tools),
        stripped: stripped_items,
        edits,
    }
}

// The Rust port of `open-sse/utils/toolDeduper.js`.
//
// `dedupeTools(tools, opts)` — tool normalization before dispatch:
// MCP-equivalent built-in dedup (Claude clients), exact-name dedup for
// DeepSeek models, and `tool_reference` cleanup inside `tool_result`
// content. The message mutation cannot cross N-API, so the port also
// returns `edits` (`{msg, block, content}`) which the JS adapter replays
// onto `opts.messages` — same pattern as `codexToolSchema`.

// CLAUDE_BLOCK constants used by the source (translator/schema/blocks.js).
const BLOCK_TOOL_RESULT_ENGINE: &str = "tool_result";
const BLOCK_TOOL_REFERENCE_ENGINE: &str = "tool_reference";

// DEDUP_RULES_ENGINE: string patterns are exact `===`, regex patterns are `^lit`
// prefixes with no flags — equivalent to `starts_with` on the ToString'd name.
#[derive(Clone, Copy)]
enum PatEngine {
    Exact(&'static str),
    Prefix(&'static str),
}

struct RuleEngine {
    triggers: &'static [PatEngine],
    strip: &'static [PatEngine],
}

static RULE_EXA_STRIP_ENGINE: &[PatEngine] = &[
    PatEngine::Exact("WebSearch"),
    PatEngine::Exact("WebFetch"),
    PatEngine::Exact("mcp__workspace__web_fetch"),
];
static RULE_TAVILY_STRIP_ENGINE: &[PatEngine] = &[
    PatEngine::Exact("WebSearch"),
    PatEngine::Exact("WebFetch"),
    PatEngine::Exact("mcp__workspace__web_fetch"),
];
static RULE_BROWSER_STRIP_ENGINE: &[PatEngine] = &[PatEngine::Prefix("mcp__Claude_in_Chrome__")];

static DEDUP_RULES_ENGINE: &[RuleEngine] = &[
    RuleEngine {
        triggers: &[
            PatEngine::Exact("mcp__exa__web_search_exa"),
            PatEngine::Exact("mcp__exa__web_fetch_exa"),
        ],
        strip: RULE_EXA_STRIP_ENGINE,
    },
    RuleEngine {
        triggers: &[
            PatEngine::Exact("mcp__tavily__tavily_search"),
            PatEngine::Exact("mcp__tavily__tavily_extract"),
        ],
        strip: RULE_TAVILY_STRIP_ENGINE,
    },
    RuleEngine {
        triggers: &[PatEngine::Prefix("mcp__browsermcp__")],
        strip: RULE_BROWSER_STRIP_ENGINE,
    },
];

// ---- JS-semantics helpers ----

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get(key))
}

fn prop_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if !is_undef(v) => o.get(key),
        _ => None,
    }
}

/// JS truthiness for wire values.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(_) => {
            if is_undef(v) {
                return false;
            }
            if let Some(f) = js_values::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(units) = js_values::js::string_units(v) {
                return !units.is_empty();
            }
            true
        }
    }
}

/// `String(v)` for template literals and regex `.test()` coercion.
fn js_to_string_value(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string_value(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                js_values::js::number_to_string(f)
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if let Some(b) = marker(v, "$bytes").and_then(|b| b.as_array()) {
                b.iter()
                    .filter_map(|n| n.as_u64())
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            } else if marker(v, "$map").is_some() {
                "[object Map]".to_string()
            } else if marker(v, "$set").is_some() {
                "[object Set]".to_string()
            } else if marker(v, "$date").is_some() {
                "[object Date]".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS strict equality `===` between a name value and a string literal.
fn strict_eq_str_value(name: &Value, s: &str) -> bool {
    match name {
        Value::String(x) => x == s,
        Value::Object(_) => {
            js_values::js::string_units(name).is_some_and(|u| String::from_utf16_lossy(&u) == s)
        }
        _ => false,
    }
}

/// `matches_value(name, pattern)` — string patterns are `===`, regex `^lit`
/// prefixes test `String(name)`.
fn matches_value(name: &Value, pat: &PatEngine) -> bool {
    match pat {
        PatEngine::Exact(s) => strict_eq_str_value(name, s),
        PatEngine::Prefix(p) => js_to_string_value(name).starts_with(p),
    }
}

/// SameValueZero for Set membership (`seen`, `toStrip`, `toDrop` names).
/// Objects fall back to deep equality — JS would use reference identity,
/// but names reaching here are strings in every real case.
fn same_value_zero_value(a: &Value, b: &Value) -> bool {
    if is_undef(a) || is_undef(b) {
        return is_undef(a) && is_undef(b);
    }
    // normalize numeric/string markers to primitives first
    let na = js_values::js::as_number(a);
    let nb = js_values::js::as_number(b);
    if na.is_some() || nb.is_some() {
        return match (na, nb) {
            (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
            _ => false,
        };
    }
    let ua = js_values::js::string_units(a);
    let ub = js_values::js::string_units(b);
    if ua.is_some() || ub.is_some() {
        return match (ua, ub) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        };
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        _ => a == b,
    }
}

fn set_has_value(set: &[Value], v: &Value) -> bool {
    set.iter().any(|x| same_value_zero_value(x, v))
}

fn set_add_value(set: &mut Vec<Value>, v: Value) {
    if !set_has_value(set, &v) {
        set.push(v);
    }
}

/// `t?.name || t?.function?.name || ""`
fn get_tool_name_value(t: &Value) -> Value {
    let name = prop_value(t, "name").cloned();
    if name.as_ref().is_some_and(truthy) {
        return name.unwrap();
    }
    let fname = prop_value(t, "function")
        .and_then(|f| prop_value(f, "name"))
        .cloned();
    if fname.as_ref().is_some_and(truthy) {
        return fname.unwrap();
    }
    Value::String(String::new())
}

/// `isDeepSeekModel(modelId)` — same predicate as the provider-models port
/// (`rust/provider-models`): non-strings and "" are false; the id is stripped
/// of a trailing `(level)` suffix and reduced to its last `/` segment before
/// the `(?i)^deepseek-` test. Inlined because linking `models-rs` leaks its
fn is_deepseek_model_value(model: &Value) -> bool {
    let s = match model {
        Value::String(s) => s.clone(),
        Value::Object(_) => match js_values::js::string_units(model) {
            Some(u) => String::from_utf16_lossy(&u),
            None => return false,
        },
        _ => return false,
    };
    if s.is_empty() {
        return false;
    }
    let no_paren = RE_TRAILING_PAREN.replace(&s, "");
    let trimmed = no_paren.trim();
    let base = match trimmed.rfind('/') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    };
    RE_DEEPSEEK_PREFIX.is_match(base)
}

/// Port of `cleanStrippedToolReferences` — returns the edits the JS adapter
/// replays: `{ msg, block, content }` per mutated `tool_result` block.
fn clean_stripped_tool_references_value(
    messages: Option<&Value>,
    stripped_names: &[Value],
) -> Vec<Value> {
    let mut edits = Vec::new();
    if stripped_names.is_empty() {
        return edits;
    }
    let Some(Value::Array(msgs)) = messages else {
        return edits;
    };
    for (mi, msg) in msgs.iter().enumerate() {
        let Some(Value::Array(content)) = prop_value(msg, "content") else {
            continue;
        };
        for (bi, block) in content.iter().enumerate() {
            // block?.type !== "tool_result" || !Array.isArray(block.content)
            if !strict_eq_str_opt_value(prop_value(block, "type"), BLOCK_TOOL_RESULT_ENGINE) {
                continue;
            }
            let Some(Value::Array(parts)) = prop_value(block, "content") else {
                continue;
            };
            // removed = parts that are tool_reference naming a stripped tool
            let removed_idx: Vec<usize> = parts
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    strict_eq_str_opt_value(prop_value(p, "type"), BLOCK_TOOL_REFERENCE_ENGINE)
                        && prop_value(p, "tool_name")
                            .is_some_and(|n| set_has_value(stripped_names, n))
                })
                .map(|(i, _)| i)
                .collect();
            if removed_idx.is_empty() {
                continue;
            }
            let kept: Vec<Value> = parts
                .iter()
                .enumerate()
                .filter(|(i, _)| !removed_idx.contains(i))
                .map(|(_, p)| p.clone())
                .collect();
            let new_content = if !kept.is_empty() {
                Value::Array(kept)
            } else {
                // [{ type: "text", text: "[Tool X is unavailable]\n..." }]
                let text = removed_idx
                    .iter()
                    .map(|&i| {
                        format!(
                            "[Tool {} is unavailable]",
                            js_to_string_value(
                                prop_value(&parts[i], "tool_name").unwrap_or(&Value::Null)
                            )
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut note = Map::new();
                note.insert("type".to_string(), Value::String(BLOCK_TEXT.to_string()));
                note.insert("text".to_string(), Value::String(text));
                Value::Array(vec![Value::Object(note)])
            };
            edits.push(serde_json::json!({
                "msg": mi,
                "block": bi,
                "content": new_content,
            }));
        }
    }
    edits
}

fn strict_eq_str_opt_value(v: Option<&Value>, s: &str) -> bool {
    v.is_some_and(|x| strict_eq_str_value(x, s))
}

/// Shared core: returns `(tools, stripped, edits)`.
fn dedupe(tools: &Value, opts_in: &Value) -> Result<(Value, Value, Vec<Value>), String> {
    // `opts = {}` default applies to undefined; null throws on property access.
    let opts_owned;
    let opts = if is_undef(opts_in) {
        opts_owned = Value::Object(Map::new());
        &opts_owned
    } else {
        opts_in
    };
    if !matches!(tools, Value::Array(a) if !a.is_empty()) {
        return Ok((tools.clone(), Value::Array(vec![]), Vec::new()));
    }
    let tool_items = tools.as_array().unwrap();

    // opts = {} default already applied by caller for undefined;
    // null throws on `opts.clientTool` access.
    if matches!(opts, Value::Null) {
        return Err("TypeError: Cannot read properties of null (reading 'clientTool')".to_string());
    }
    let client_tool = prop_value(opts, "clientTool");
    let is_claude = client_tool.is_some_and(|v| strict_eq_str_value(v, "claude"));

    let names: Vec<Value> = tool_items.iter().map(get_tool_name_value).collect();
    let mut to_strip: Vec<Value> = Vec::new();
    let mut to_drop: Vec<usize> = Vec::new();

    if is_claude {
        for rule in DEDUP_RULES_ENGINE {
            let has_trigger = names
                .iter()
                .any(|n| rule.triggers.iter().any(|p| matches_value(n, p)));
            if !has_trigger {
                continue;
            }
            for n in &names {
                if rule.strip.iter().any(|p| matches_value(n, p)) {
                    set_add_value(&mut to_strip, n.clone());
                }
            }
        }
    }

    let model = prop_value(opts, "model")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if is_deepseek_model_value(&model) {
        let mut seen: Vec<Value> = Vec::new();
        for (i, t) in tool_items.iter().enumerate() {
            let n = get_tool_name_value(t);
            if !truthy(&n) {
                continue;
            }
            if set_has_value(&seen, &n) {
                if !to_drop.contains(&i) {
                    to_drop.push(i);
                }
            } else {
                set_add_value(&mut seen, n);
            }
        }
    }

    if to_strip.is_empty() && to_drop.is_empty() {
        return Ok((tools.clone(), Value::Array(vec![]), Vec::new()));
    }

    let edits = clean_stripped_tool_references_value(prop_value(opts, "messages"), &to_strip);

    let out_tools: Vec<Value> = tool_items
        .iter()
        .enumerate()
        .filter(|(i, t)| !to_drop.contains(i) && !set_has_value(&to_strip, &get_tool_name_value(t)))
        .map(|(_, t)| t.clone())
        .collect();

    let mut stripped_items: Vec<Value> = to_drop
        .iter()
        .map(|&i| get_tool_name_value(&tool_items[i]))
        .collect();
    stripped_items.extend(to_strip.iter().cloned());

    Ok((Value::Array(out_tools), Value::Array(stripped_items), edits))
}

/// Port of `dedupeTools` (`open-sse/utils/toolDeduper.js:80`) — parity shape
/// `{ tools, stripped }` (edits dropped; the JS adapter uses the `*Edits`
/// export and replays them).
pub fn dedupe_tools_value(tools: Value, opts: Value) -> Result<Value, String> {
    let (tools, stripped, _) = dedupe(&tools, &opts)?;
    let mut out = Map::new();
    out.insert("tools".to_string(), tools);
    out.insert("stripped".to_string(), stripped);
    Ok(Value::Object(out))
}

/// Adapter export: `{ tools, stripped, edits }` — `edits` lists the
/// `tool_result.content` replacements the JS side must apply to
/// `opts.messages` (N-API cannot mutate caller objects).
pub fn dedupe_tools_edits_value(tools: Value, opts: Value) -> Result<Value, String> {
    let (tools, stripped, edits) = dedupe(&tools, &opts)?;
    let mut out = Map::new();
    out.insert("tools".to_string(), tools);
    out.insert("stripped".to_string(), stripped);
    out.insert("edits".to_string(), Value::Array(edits));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_mcp_dedup() {
        let tools = serde_json::json!([
            {"name":"WebSearch","function":{"name":"ws"}},
            {"name":"mcp__exa__web_search_exa"},
            {"name":"mcp__tavily__tavily_search"}
        ]);
        let opts = serde_json::json!({"clientTool":"claude","messages":[]});
        let out = dedupe_tools_value(tools, opts).unwrap();
        let names: Vec<&str> = out["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            names,
            ["mcp__exa__web_search_exa", "mcp__tavily__tavily_search"]
        );
    }

    #[test]
    fn deepseek_dup_names() {
        let tools = serde_json::json!([
            {"name":"a"},{"name":"b"},{"name":"a"},{"name":"a"}
        ]);
        let opts = serde_json::json!({"model":"deepseek-v4-pro"});
        let out = dedupe_tools_value(tools, opts).unwrap();
        assert_eq!(out["tools"].as_array().unwrap().len(), 2);
        assert_eq!(out["stripped"], serde_json::json!(["a", "a"]));
    }

    #[test]
    fn non_array_passthrough() {
        let out = dedupe_tools_value(Value::Null, js_values::js::undefined()).unwrap();
        assert!(out["tools"].is_null());
        assert_eq!(out["stripped"], serde_json::json!([]));
    }
}
