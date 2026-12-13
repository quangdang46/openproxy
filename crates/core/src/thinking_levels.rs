#![forbid(unsafe_code)]

//! Thinking-level resolution — real-Rust port of the sync exports of
//! 9router `open-sse/providers/thinkingLevels.js`, migrated off the
//!
//! `getCapabilitiesForModel` is NOT re-implemented here: the JS adapter
//! resolves caps via `rust/provider-capabilities` and passes them in as
//! `caps`. The `kiro` early return (`resolveKiroEffortPath`) is ported as
//! [`kiro_effort_path`] so the adapter can keep the original ordering
//! (kiro check BEFORE caps resolution).
//!
//! Exports:
//! - [`get_thinking_levels`] — `getThinkingLevels(provider, model, caps)`
//!   → `Ok(Value::Null)` when `caps.reasoning` is falsy, else the resolved
//!   levels array (or a truthy non-array proto-member sentinel — see
//!   divergences), with `"none"` filtered out when
//!   `caps.thinkingCanDisable === false`.
//! - [`kiro_effort_path`] — `resolveKiroEffortPath(model)` →
//!   [`KiroEffortPath::Reasoning`] | [`KiroEffortPath::OutputConfig`] |
//!   `None` (JS `null`).
//!
//! Data lives in `thinking-levels-data.json` (module-private `L`,
//! `FORMAT_LEVELS`, `CODEX_GPT_5_6_LEVELS`, `PATTERN_THINKING` plus the
//! `cx` slice of `PROVIDER_MODELS`).
//!
//! recorded through the JS wrapper that resolves caps via
//! `provider-capabilities`) through the typed API plus the same
//! two-phase caps resolution; `tests/unit.rs` covers domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bigint":…}`, `{"$date":…}`,
//!   `{"$bytes":…}`, `{"$buffer":…}`, `{"$map":…}`, `{"$set":…}`,
//!   `{"$regexp":…}`, `{"$aliasproto":…}`, `{"$function":…}`) are a
//!   ordinary objects. Recorded cases containing markers are skipped
//!   and counted. Consequences: a `{"$utf16":[…]}` model/provider is NOT
//!   a string (JS would see a string), `{"$undefined":true}` members
//!   count as present, and marker `ToString`/`ToNumber` coercions
//!   produce `"[object Object]"`/`NaN` instead of the marker payload.
//! - **`undefined` results** model as `Value::Null`; JS `undefined`
//!   arguments (e.g. absent `caps` members) model as missing object
//!   members via `Option` reads.
//! - **`get_thinking_levels` returns `Value`** because the JS result is
//!   "levels array OR a truthy Object.prototype member" (`FORMAT_LEVELS`
//!   proto-key edge). In practice `caps.thinkingFormat` only ever holds
//!   table keys, so the result is always `Null` or a string array.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/providers/thinkingLevels.js` keep working during
//! the JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

static DATA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../thinking-levels-data.json"))
        .expect("thinking-levels-data.json")
});

fn format_levels() -> &'static Map<String, Value> {
    DATA["FORMAT_LEVELS"].as_object().unwrap()
}
fn pattern_thinking() -> &'static [Value] {
    DATA["PATTERN_THINKING"].as_array().unwrap()
}
fn cx_models() -> &'static [Value] {
    DATA["CX_MODELS"].as_array().unwrap()
}
fn codex_gpt_5_6_levels() -> &'static Value {
    &DATA["CODEX_GPT_5_6_LEVELS"]
}
fn l_base() -> &'static Value {
    &DATA["L"]["base"]
}

/// Precompiled globs for the fixed PATTERN_THINKING table.
static PATTERN_RES: LazyLock<Vec<(Option<String>, Regex, Value)>> = LazyLock::new(|| {
    pattern_thinking()
        .iter()
        .map(|e| {
            let provider = prop(e, "provider")
                .and_then(|p| p.as_str())
                .map(|s| s.to_string());
            let pat = prop(e, "pattern").and_then(|p| p.as_str()).unwrap_or("");
            let levels = prop(e, "levels").cloned().unwrap_or(Value::Null);
            (provider, compile_glob(pat), levels)
        })
        .collect()
});

static OPENAI_MAX_EFFORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|/)gpt-(?:5\.6|6)(?:[.-]|$)").unwrap());

// ---- JS value helpers (plain JSON only) --------------------------------------

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Named property read on a plain data object.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// OrdinaryToPrimitive with string hint (plain objects only — marker
/// objects are ordinary objects here, see divergences).
fn to_primitive_string(v: &Value) -> Result<String, String> {
    if let Some(o) = v.as_object() {
        for key in ["toString", "valueOf"] {
            match o.get(key) {
                Some(_) => continue,
                None if key == "toString" => return Ok("[object Object]".into()),
                None => {}
            }
        }
    }
    Err("TypeError: Cannot convert object to primitive value".into())
}

/// `String(v)` / ToString (plain JSON subset).
fn js_to_string(v: &Value) -> Result<String, String> {
    match v {
        Value::Null => Ok("null".into()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(js_values::js::number_to_string(
            n.as_f64().unwrap_or(f64::NAN),
        )),
        Value::String(s) => Ok(s.clone()),
        Value::Array(a) => {
            let mut parts = Vec::with_capacity(a.len());
            for x in a {
                if x.is_null() {
                    parts.push(String::new());
                } else {
                    parts.push(js_to_string(x)?);
                }
            }
            Ok(parts.join(","))
        }
        Value::Object(_) => to_primitive_string(v),
    }
}

/// ToPropertyKey: ToPrimitive(string hint) then ToString.
fn to_property_key(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Object(_) => to_primitive_string(v),
        other => js_to_string(other),
    }
}

// ---- prototype-chain slot model (FORMAT_LEVELS lookup) -------------------------

#[derive(Clone, Debug)]
enum Slot {
    Val(Value),
    Fn {
        alias: Option<&'static str>,
        func_name: &'static str,
    },
    ObjProto,
    Undef,
}

impl Slot {
    fn truthy(&self) -> bool {
        match self {
            Slot::Val(v) => js_truthy(v),
            Slot::Undef => false,
            _ => true,
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Slot::Val(v) => v.clone(),
            Slot::Fn {
                alias, func_name, ..
            } => {
                if let Some(a) = alias {
                    json!({ "$aliasproto": a })
                } else {
                    json!({ "$function": func_name })
                }
            }
            Slot::ObjProto => json!({}),
            Slot::Undef => Value::Null,
        }
    }
}

const OBJ_PROTO_FNS: &[&str] = &[
    "toString",
    "toLocaleString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

fn obj_proto_member(key: &str) -> Option<Slot> {
    match key {
        "__proto__" => Some(Slot::ObjProto),
        "constructor" => Some(Slot::Fn {
            alias: Some("constructor"),
            func_name: "Object",
        }),
        _ => OBJ_PROTO_FNS.iter().find(|n| **n == key).map(|n| Slot::Fn {
            alias: Some(n),
            func_name: n,
        }),
    }
}

/// `TABLE[key]` — own prop then Object.prototype members.
fn table_lookup(table: &'static Map<String, Value>, key: &str) -> Slot {
    if let Some(v) = table.get(key) {
        return Slot::Val(v.clone());
    }
    obj_proto_member(key).unwrap_or(Slot::Undef)
}

// ---- glob matching ------------------------------------------------------------

/// `"^" + glob.split("*").map(escape).join(".*") + "$"` with /i — JS `.`
/// excludes \n \r \u2028 \u2029.
fn compile_glob(pat: &str) -> Regex {
    let joiner = r"[^\n\r\u{2028}\u{2029}]*";
    let body = pat
        .split('*')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(joiner);
    Regex::new(&format!("(?i)^(?:{body})$")).expect("matchPattern regex")
}

// ---- thinking-levels logic -----------------------------------------------------

/// `String(model || "")`.
fn model_string(v: &Value) -> Result<String, String> {
    let picked = if js_truthy(v) { v.clone() } else { json!("") };
    js_to_string(&picked)
}

/// ECMAScript `\s`.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000d}'
            | ' '
            | '\u{00a0}'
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

/// `s.replace(/\([^()]+\)\s*$/, "")` — strip a trailing parenthesized group
/// plus trailing JS whitespace.
fn strip_trailing_paren(s: &str) -> String {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut end = chars.len();
    while end > 0 && is_js_space(chars[end - 1].1) {
        end -= 1;
    }
    if end == 0 || chars[end - 1].1 != ')' {
        return s.to_string();
    }
    let close = end - 1;
    let mut i = close;
    let mut open = None;
    while i > 0 {
        i -= 1;
        match chars[i].1 {
            '(' => {
                open = Some(i);
                break;
            }
            ')' => break,
            _ => {}
        }
    }
    match open {
        // ≥1 non-paren char between the parens.
        Some(j) if close > j + 1 => s[..chars[j].0].to_string(),
        _ => s.to_string(),
    }
}

/// `v === "literal"` — plain strings only (`$utf16` unrepresentable).
fn strict_eq_str(v: &Value, lit: &str) -> bool {
    matches!(v, Value::String(s) if s == lit)
}

/// `caps.thinkingCanDisable === false` — strict, primitives only.
fn is_strict_false(v: &Value) -> bool {
    matches!(v, Value::Bool(false))
}

/// `levels.filter((l) => l !== "none")` with JS member-call errors.
fn filter_none(levels: Value) -> Result<Value, String> {
    match levels {
        Value::Array(a) => Ok(Value::Array(
            a.into_iter()
                .filter(|l| !(matches!(l, Value::String(s) if s == "none")))
                .collect(),
        )),
        Value::Null => Err("TypeError: Cannot read properties of null (reading 'filter')".into()),
        _ => Err("TypeError: levels.filter is not a function".into()),
    }
}

/// `getThinkingLevels(provider, model, caps)` — `caps` is injected by the
/// JS adapter (resolved via provider-capabilities'
/// `getCapabilitiesForModel`). The kiro early-return stays in the adapter
/// ([`kiro_effort_path`]).
///
/// Returns `Ok(Value::Null)` when `caps.reasoning` is falsy; otherwise the
/// resolved levels (array of strings in practice — see the proto-member
/// divergence note in the crate docs).
pub fn get_thinking_levels(provider: &Value, model: &Value, caps: &Value) -> Result<Value, String> {
    let reasoning = prop(caps, "reasoning");
    if !reasoning.is_some_and(js_truthy) {
        return Ok(Value::Null);
    }
    let base_id = strip_trailing_paren(&model_string(model)?);

    // modelLevels — codex registry slice only.
    let mut model_levels: Option<Value> = None;
    if strict_eq_str(provider, "codex") {
        for e in cx_models() {
            if prop(e, "id").and_then(|i| i.as_str()) == Some(base_id.as_str()) {
                model_levels = prop(e, "thinkingLevels").cloned();
                break;
            }
        }
    }

    // PATTERN_THINKING.find — provider gate then matchPattern(pattern, model).
    let mut hit_levels: Option<Value> = None;
    for (ep, re, levels) in PATTERN_RES.iter() {
        let provider_ok = match ep {
            None => true,
            Some(p) => strict_eq_str(provider, p),
        };
        if !provider_ok {
            continue;
        }
        // matchPattern(pattern, model) → test(ToString(model)).
        let ms = js_to_string(model)?;
        if re.is_match(&ms) {
            hit_levels = Some(levels.clone());
            break;
        }
    }

    let openai_max = model_string(provider)?.starts_with("openai-compatible-")
        && OPENAI_MAX_EFFORT.is_match(&base_id);

    // levels = modelLevels || hit?.levels || (openaiMax ? CODEX : null)
    //          || FORMAT_LEVELS[caps.thinkingFormat] || L.base
    // `||` short-circuits — FORMAT_LEVELS is only touched when earlier
    // operands are falsy (its key coercion can throw).
    let mut levels: Option<Value> = None;
    for cand in [model_levels, hit_levels] {
        if let Some(v) = cand
            && js_truthy(&v)
        {
            levels = Some(v);
            break;
        }
    }
    if levels.is_none() && openai_max {
        levels = Some(codex_gpt_5_6_levels().clone());
    }
    if levels.is_none() {
        // `FORMAT_LEVELS[caps.thinkingFormat]` — absent member coerces as
        // JS `undefined` → key "undefined".
        let key = match prop(caps, "thinkingFormat") {
            None => "undefined".to_string(),
            Some(v) => to_property_key(v)?,
        };
        let hit = table_lookup(format_levels(), &key);
        if hit.truthy() {
            levels = Some(hit.to_value());
        }
    }
    let levels = levels.unwrap_or_else(|| l_base().clone());

    let tcd = prop(caps, "thinkingCanDisable");
    if tcd.is_some_and(is_strict_false) {
        return filter_none(levels);
    }
    Ok(levels)
}

// ---- kiro effort path ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KiroEffortPath {
    /// `"reasoning"` — gpt-5.6/6 models.
    Reasoning,
    /// `"output_config"` — claude ≥4.6 (non-date-suffix).
    OutputConfig,
}

impl KiroEffortPath {
    /// The JS string result.
    pub fn as_str(self) -> &'static str {
        match self {
            KiroEffortPath::Reasoning => "reasoning",
            KiroEffortPath::OutputConfig => "output_config",
        }
    }
}

static KIRO_GPT56: LazyLock<Regex> = LazyLock::new(|| {
    // /(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)/ on the normalized (lowercased,
    // '-'→'.') model. No `.` wildcard — all atoms are literals/classes.
    Regex::new(r"(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)").unwrap()
});

static KIRO_CLAUDE_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    // /(?:^|[/.])claude(?:[/.][a-z]+)*[/.](\d+)(?:[/.](\d+))?(?:[/.]|$)/
    // `\d` → `[0-9]`: JS \d is ASCII-only; Rust \d is Unicode-aware.
    Regex::new(r"(?:^|[/.])claude(?:[/.][a-z]+)*[/.]([0-9]+)(?:[/.]([0-9]+))?(?:[/.]|$)").unwrap()
});

/// `parseClaudeVersion(model)` — returns (major, minor); minor is `None`
/// for the JS `null` case. `Number(digits)` overflow → Infinity.
fn parse_claude_version(normalized: &str) -> Option<(f64, Option<f64>)> {
    let caps = KIRO_CLAUDE_VERSION.captures(normalized)?;
    let major = caps[1].parse::<f64>().unwrap_or(f64::INFINITY);
    let minor = caps
        .get(2)
        .map(|m| m.as_str().parse::<f64>().unwrap_or(f64::INFINITY));
    Some((major, minor))
}

/// `resolveKiroEffortPath(model)` — `None` models JS `null`.
/// `model` must be a plain JSON string (`$utf16` markers are
/// unrepresentable and count as non-strings — documented divergence).
pub fn kiro_effort_path(model: &Value) -> Option<KiroEffortPath> {
    let Value::String(s) = model else {
        return None;
    };
    // `model.toLowerCase().replace(/-/g, ".")`.
    let normalized = s.to_lowercase().replace('-', ".");
    if KIRO_GPT56.is_match(&normalized) {
        return Some(KiroEffortPath::Reasoning);
    }
    if !normalized.contains("claude") {
        return None;
    }
    let (major, minor) = parse_claude_version(&normalized)?;
    let date_suffix_minor = minor.is_some_and(|m| m >= 1000.0);
    let gated = major < 4.0
        || (major == 4.0
            && (minor.is_none() || minor.is_some_and(|m| m <= 5.0) || date_suffix_minor));
    if gated {
        None
    } else {
        Some(KiroEffortPath::OutputConfig)
    }
}
