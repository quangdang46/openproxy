//! Typed API for `open-sse/translator/concerns/` — the shared helpers every
//! format translator uses (finish reasons, data URIs, JSON parsing,
//! reasoning/thinking extraction, tool-call ids, usage shaping, Kiro
//! conversation validation, and the body-mutating strip/apply passes).
//!
//! # Crate layout
//!
//! - The functions below are the supported, typed Rust API (default build).
//! - `port` is the pure-Rust port engine the typed API delegates to. It stays
//!   compiled unconditionally: it has no napi dependencies, it is the
//!   implementation the recorded corpus was verified against, and six
//!   sibling crates (`chat-core`, `claude-to-kiro-request`, `open-sse-config`,
//!   `openai-responses-response`, `openai-to-gemini-request`,
//!   `openai-to-kiro-request`) consume `concerns_rs::port` directly.
//! - `js`/`utf16` are thin re-exports of the permanent `js-bridge` crate.
//! - `wire` + `napi_bridge` (the `#[napi]` exports and binary wire) exist
//!   only under the non-default `napi-compat` feature — the transition
//!   bridge for `index.cjs` (GOAL.md directive 4).
//!
//! # Domain notes
//!
//! The JS original types every parameter `unknown`: bodies, deltas, tool
//! specs, message arrays and provider/capability tables are genuinely
//! arbitrary JSON, so `&serde_json::Value` remains in those signatures
//! (plan §2.2/§7). Scalar parameters are narrowed to Rust types (`&str`,
//! `bool`, `Option<f64>`, `Option<&Value>`); scalar results are decoded to
//! `String`/`bool`/`Option<…>`/typed structs. Lone-surrogate JS strings
//! (`{"$utf16":[…]}` wire markers) decode lossy via
//! `String::from_utf16_lossy` — the same documented `INTENTIONAL_CHANGE`
//! divergence as the other converted crates.
//!
//! Documented divergences from the JS original (the recorded suite counts
//! and skips these):
//! - **String-typed parameters.** Where the JS original string-coerces or
//!   branches on `typeof`, the typed API takes `&str`; non-string corpus
//!   arguments (numbers, objects, arrays, `null`, `undefined`) are
//!   unrepresentable and skipped. Real callers always pass strings.
//! - **`Option<&Value>` parameters** model JS optional/`undefined`
//!   arguments: `None` becomes the `undefined` wire marker, `Some(&Value::Null)`
//!   stays `null` (several functions distinguish the two, e.g.
//!   `toolSpecs`/`opts`).
//! - **`Entropy::now_ms`** replaces `Date.now()` for the `msg_`/`toolu_`/
//!   `call_…_<ts>` id fallbacks in `open_ai_completion_to_claude_message`
//!   and `fallback_tool_call_id`; `None` falls back to the ambient clock
//!   (the pinned record clock under `record`/`diff`/`gate`, the OS clock in
//!   production).
//! - **`budget` parameters** are `Option<f64>`; JS string coercion
//!   (`"100"` → `100`) and other non-number inputs are unrepresentable.

use serde_json::Value;

use crate::js::{self, string_units};
use crate::port;

// ---------------------------------------------------------------------------
// Decode helpers (wire-marker aware)
// ---------------------------------------------------------------------------

/// Decode a JS string value (plain `Value::String` or a `{"$utf16":[…]}`
/// marker) to a Rust `String`, lossy on lone surrogates. Non-strings yield
/// `""` — callers only invoke this on fields the port produced as strings.
fn js_string(v: &Value) -> String {
    string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

/// `Option<&Value>` → the wire `Value`: `None` models JS `undefined`.
fn opt_value(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or_else(js::undefined)
}

/// `&str` → the wire `Value::String`.
fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn is_null_value(v: &Value) -> bool {
    v.is_null() || js::is_undefined(v)
}

// ---------------------------------------------------------------------------
// Entropy — the `Date.now()` side channel for id fallbacks.
// ---------------------------------------------------------------------------

/// Side-channel clock for the `Date.now()` reads inside the port
/// (`msg_…`, `toolu_…_…`, `call_…_<ts>` id fallbacks).
///
/// `now_ms`: epoch milliseconds. `None` uses the ambient clock — the pinned
/// record clock while `record`/`diff`/`gate` run, the OS clock otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Entropy {
    pub now_ms: Option<f64>,
}

impl Entropy {
    pub fn new(now_ms: Option<f64>) -> Self {
        Self { now_ms }
    }

    /// Run `f` with this entropy's clock installed (see
    /// [`port::with_now_ms`]).
    fn scope<T>(&self, f: impl FnOnce() -> T) -> T {
        port::with_now_ms(self.now_ms, f)
    }
}

// ---------------------------------------------------------------------------
// finishReason.js
// ---------------------------------------------------------------------------

/// `toOpenAIFinish(reason, format)` — map a provider finish reason to the
/// OpenAI vocabulary for `format`. Returns the mapped string, or echoes
/// `reason` verbatim for the `commandcode`/default fallthrough branches
/// (hence `Value`, not `String`).
pub fn to_open_ai_finish(reason: &Value, format: &str) -> Result<Value, String> {
    port::to_open_ai_finish(reason.clone(), s(format))
}

/// `fromOpenAIFinish(reason, format)` — inverse mapping; only `"claude"`
/// transforms, every other format echoes `reason`.
pub fn from_open_ai_finish(reason: &Value, format: &str) -> Result<Value, String> {
    port::from_open_ai_finish(reason.clone(), s(format))
}

// ---------------------------------------------------------------------------
// image.js
// ---------------------------------------------------------------------------

/// `encodeDataUri(mimeType, base64)` — `"data:<mime>;base64,<data>"`.
pub fn encode_data_uri(mime_type: &str, base64: &str) -> Result<String, String> {
    Ok(js_string(&port::encode_data_uri(s(mime_type), s(base64))?))
}

/// Decoded `parseDataUri` result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataUri {
    pub mime_type: String,
    pub base64: String,
}

/// `parseDataUri(url)` — `Some(DataUri)` on a `data:<mime>;base64,<data>`
/// match, `None` for the JS `null` result (non-string input is
/// unrepresentable in the typed API).
pub fn parse_data_uri(url: &str) -> Result<Option<DataUri>, String> {
    match port::parse_data_uri(s(url))? {
        Value::Null => Ok(None),
        v => {
            let o = v.as_object().cloned().unwrap_or_default();
            Ok(Some(DataUri {
                mime_type: js_string(o.get("mimeType").unwrap_or(&Value::Null)),
                base64: js_string(o.get("base64").unwrap_or(&Value::Null)),
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// json.js
// ---------------------------------------------------------------------------

/// `safeParseJSON(str, fallback)` — `JSON.parse` with a fallback. The JS
/// original returns `str` itself when it is not a string; that branch is
/// unrepresentable here (`text` is always a string). `"1e999"`-style
/// f64-overflow literals parse to `Infinity`, matching `JSON.parse`.
pub fn safe_parse_json(text: &str, fallback: &Value) -> Result<Value, String> {
    port::safe_parse_json(s(text), fallback.clone())
}

// ---------------------------------------------------------------------------
// reasoning.js
// ---------------------------------------------------------------------------

/// `reasoningDelta(text, withRole = false)` — `{reasoning_content: text}`,
/// plus `role: "assistant"` when `with_role` is true. `text` stays `Value`
/// because the JS original embeds it verbatim.
pub fn reasoning_delta(text: &Value, with_role: Option<bool>) -> Result<Value, String> {
    port::reasoning_delta(text.clone(), with_role)
}

/// `liftReasoningAliases(delta)` — fold `reasoning`/`reasoning_details`
/// aliases into `reasoning_content` on a delta object; non-objects and
/// deltas that already carry `reasoning_content` pass through.
pub fn lift_reasoning_aliases(delta: &Value) -> Result<Value, String> {
    port::lift_reasoning_aliases(delta.clone())
}

/// `extractReasoningText(delta)` — the reasoning text of a delta as a plain
/// `String` (`""` for non-objects/empty).
pub fn extract_reasoning_text(delta: &Value) -> Result<String, String> {
    Ok(js_string(&port::extract_reasoning_text(delta.clone())?))
}

// ---------------------------------------------------------------------------
// thinking.js / thinkingUnified.js (pure reads)
// ---------------------------------------------------------------------------

/// `effortToBudget(effort)` — effort level → token budget. `None` models the
/// JS `undefined` result (falsy input or unknown level).
pub fn effort_to_budget(effort: &str) -> Result<Option<f64>, String> {
    let out = port::effort_to_budget(s(effort))?;
    Ok(if is_null_value(&out) {
        None
    } else {
        js::as_number(&out)
    })
}

/// `effortToThinkingLevel(effort)` — normalized thinking level
/// (`"none"`/`"off"` → `"minimal"`, `"xhigh"`/`"max"` → `"high"`).
pub fn effort_to_thinking_level(effort: &str) -> Result<String, String> {
    Ok(js_string(&port::effort_to_thinking_level(s(effort))?))
}

/// `budgetToLevel(budget)` — token budget → thinking level, `None` for the
/// JS `null` result (falsy or `<= 0`).
pub fn budget_to_level(budget: Option<f64>) -> Option<String> {
    let out = port::budget_to_level(budget.map(js::number).unwrap_or(Value::Null)).ok()?;
    if out.is_null() {
        None
    } else {
        Some(js_string(&out))
    }
}

/// `budgetToEffort(budget)` — token budget → effort (`"low"`/`"medium"`/
/// `"high"`), `None` for the JS `null` result.
pub fn budget_to_effort(budget: Option<f64>) -> Option<String> {
    let out = port::budget_to_effort(budget.map(js::number).unwrap_or(Value::Null)).ok()?;
    if out.is_null() {
        None
    } else {
        Some(js_string(&out))
    }
}

/// `stripThinkingSuffix(model)` — model id without a trailing
/// `(...)` suffix (`"claude-x(high)"` → `"claude-x"`).
pub fn strip_thinking_suffix(model: &str) -> Result<String, String> {
    Ok(js_string(&port::strip_thinking_suffix(s(model))?))
}

/// The `override` half of [`ParsedSuffix`] — the parsed `(...)` suffix.
#[derive(Clone, Debug, PartialEq)]
pub enum ThinkingOverride {
    /// `{mode: "none"}` — thinking explicitly disabled.
    Disabled,
    /// `{mode: "auto"}`.
    Auto,
    /// `{mode: "level", level}` — a named level (`"high"`, `"ultra"`, …).
    Level(String),
    /// `{mode: "budget", budget}` — a numeric token budget.
    Budget(f64),
    /// A mode the typed API does not model (forward-compatible escape).
    Other(Value),
}

fn decode_thinking_override(v: &Value) -> Option<ThinkingOverride> {
    if is_null_value(v) {
        return None;
    }
    let o = v.as_object()?;
    Some(
        match js_string(o.get("mode").unwrap_or(&Value::Null)).as_str() {
            "none" => ThinkingOverride::Disabled,
            "auto" => ThinkingOverride::Auto,
            "level" => ThinkingOverride::Level(js_string(o.get("level").unwrap_or(&Value::Null))),
            "budget" => ThinkingOverride::Budget(
                js::as_number(o.get("budget").unwrap_or(&Value::Null)).unwrap_or(f64::NAN),
            ),
            _ => ThinkingOverride::Other(v.clone()),
        },
    )
}

/// `parseSuffix(model)` result: the model id with the suffix removed and
/// the parsed override (`None` = JS `override: null`).
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedSuffix {
    pub clean_model: String,
    pub override_: Option<ThinkingOverride>,
}

/// `parseSuffix(model)` — split `"model(suffix)"` into clean id + override.
pub fn parse_suffix(model: &str) -> Result<ParsedSuffix, String> {
    let out = port::parse_suffix(s(model))?;
    let o = out.as_object().cloned().unwrap_or_default();
    Ok(ParsedSuffix {
        clean_model: js_string(o.get("cleanModel").unwrap_or(&Value::Null)),
        override_: decode_thinking_override(o.get("override").unwrap_or(&Value::Null)),
    })
}

/// `extractThinking(body)` — the thinking configuration object a request
/// body carries across the Claude/Gemini/Qwen/OpenAI shapes, `None` for the
/// JS `null` result. The object shape (`{mode, level?|budget?, display?}`)
/// stays `Value`: it is an open-ended normalized record.
pub fn extract_thinking(body: &Value) -> Result<Option<Value>, String> {
    Ok(match port::extract_thinking(body.clone())? {
        Value::Null => None,
        v => Some(v),
    })
}

/// `captureThinking(body)` — `extractThinking` plus a `display` hint when
/// the body also carries OpenAI-style reasoning display metadata.
pub fn capture_thinking(body: &Value) -> Result<Option<Value>, String> {
    Ok(match port::capture_thinking(body.clone())? {
        Value::Null => None,
        v => Some(v),
    })
}

// ---------------------------------------------------------------------------
// toolCall.js (pure reads/generators)
// ---------------------------------------------------------------------------

/// `generateToolCallId(msgIndex = 0, tcIndex = 0, toolName)` —
/// `"call_msg<msg>_tc<tc>_<sanitized-name>"`. Indices are `f64` to preserve
/// JS `Number` semantics (`number_to_string`); real callers pass integers.
pub fn generate_tool_call_id(
    msg_index: Option<f64>,
    tc_index: Option<f64>,
    tool_name: Option<&str>,
) -> Result<String, String> {
    Ok(js_string(&port::generate_tool_call_id(
        msg_index,
        tc_index,
        tool_name.map(str::to_string),
    )?))
}

/// `getToolCallIds(msg)` — the `id`s of an assistant message's `tool_calls`
/// plus `tool_use` content blocks. Ids stay `Value` (arbitrary JSON).
pub fn get_tool_call_ids(msg: &Value) -> Result<Vec<Value>, String> {
    match port::get_tool_call_ids(msg.clone())? {
        Value::Array(items) => Ok(items),
        _ => Ok(Vec::new()),
    }
}

/// `hasToolResults(msg, toolCallIds)` — whether `msg` carries results for
/// any of `tool_call_ids` (OpenAI `role:"tool"` or Claude `tool_result`
/// blocks). `tool_call_ids` accepts the same shapes as JS (`Array`,
/// `String`, other).
pub fn has_tool_results(msg: &Value, tool_call_ids: &Value) -> Result<bool, String> {
    Ok(matches!(
        port::has_tool_results(msg.clone(), tool_call_ids.clone())?,
        Value::Bool(true)
    ))
}

/// `defaultClaudeToolType(tools)` — clone the tools array giving each entry
/// without a truthy `type` a `type: "custom"` (Claude API requirement).
/// Non-array input echoes through.
pub fn default_claude_tool_type(tools: &Value) -> Result<Value, String> {
    port::default_claude_tool_type(tools.clone())
}

/// `shouldDefaultClaudeToolType(provider, finalFormat, tools, PROVIDERS)` —
/// whether the provider registry entry's
/// `quirks.requireClaudeToolType` applies. `provider`/`final_format` stay
/// `Value` because JS reads them as property keys / coerced strings;
/// `final_format` other than `"claude"` short-circuits to `false`.
pub fn should_default_claude_tool_type(
    provider: &Value,
    final_format: &Value,
    tools: &Value,
    providers: &Value,
) -> Result<bool, String> {
    Ok(matches!(
        port::should_default_claude_tool_type(
            provider.clone(),
            final_format.clone(),
            tools.clone(),
            providers.clone(),
        )?,
        Value::Bool(true)
    ))
}

// ---------------------------------------------------------------------------
// usage.js
// ---------------------------------------------------------------------------

/// `buildUsage({promptTokens, completionTokens, …})` — normalized usage
/// object. The argument is destructured arbitrary JSON.
pub fn build_usage(arg: &Value) -> Result<Value, String> {
    port::build_usage(arg.clone())
}

/// `toOpenAIUsage(raw, kind)` — extract a usage object from a provider
/// response via the `USAGE_EXTRACTORS[kind]` table (`"prompt"`,
/// `"completion"`, …). `kind` stays `Value` (property-key semantics).
pub fn to_open_ai_usage(raw: &Value, kind: &Value) -> Result<Value, String> {
    port::to_open_ai_usage(raw.clone(), kind.clone())
}

// ---------------------------------------------------------------------------
// message.js / kiroConversation.js
// ---------------------------------------------------------------------------

/// `collapseTextParts(parts, opts = {})` — collapse a single `text` part to
/// its string (or the `part.text` value) unless `opts.preserveCacheControl`
/// applies. `opts: None` models JS `undefined` (→ `{}`); `Some(&Value::Null)`
/// preserves the JS `null` TypeError.
pub fn collapse_text_parts(parts: &Value, opts: Option<&Value>) -> Result<Value, String> {
    port::collapse_text_parts(parts.clone(), opt_value(opts))
}

/// `kiroEmptyUserContent(hasToolResults)` — placeholder content for an
/// empty Kiro user turn.
pub fn kiro_empty_user_content(has_tool_results: bool) -> Result<String, String> {
    Ok(js_string(&port::kiro_empty_user_content(Value::Bool(
        has_tool_results,
    ))?))
}

/// `normalizeKiroToolSpecs(tools)` — OpenAI-style tool specs → Kiro
/// `toolSpecification` records (name dedup/length caps, schema cleaning).
pub fn normalize_kiro_tool_specs(tools: &Value) -> Result<Value, String> {
    port::normalize_kiro_tool_specs(tools.clone())
}

/// `validateKiroConversation` result.
#[derive(Clone, Debug, PartialEq)]
pub struct KiroValidation {
    pub valid: bool,
    pub errors: Vec<String>,
}

/// `validateKiroConversation(history, currentMessage, toolSpecs = [])` —
/// role alternation, tool-call/result pairing, id uniqueness and spec-name
/// checks over Kiro conversation turns. `tool_specs: None` models JS
/// `undefined` (→ `[]`); `Some(&Value::Null)` preserves the JS TypeError.
pub fn validate_kiro_conversation(
    history: &Value,
    current_message: &Value,
    tool_specs: Option<&Value>,
) -> Result<KiroValidation, String> {
    let out = port::validate_kiro_conversation(
        history.clone(),
        current_message.clone(),
        opt_value(tool_specs),
    )?;
    let o = out.as_object().cloned().unwrap_or_default();
    let errors = o
        .get("errors")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(js_string).collect())
        .unwrap_or_default();
    Ok(KiroValidation {
        valid: matches!(o.get("valid"), Some(Value::Bool(true))),
        errors,
    })
}

/// `canonicalizeKiroConversation({history, currentMessage, modelId,
/// toolSpecs, nameMap})` — build the canonical Kiro request body.
/// `arg: None` models JS `undefined` (→ `{}`); `Some(&Value::Null)`
/// preserves the JS null path.
pub fn canonicalize_kiro_conversation(arg: Option<&Value>) -> Result<Value, String> {
    port::canonicalize_kiro_conversation(opt_value(arg))
}

// ---------------------------------------------------------------------------
// claudeMessage.js — openAICompletionToClaudeMessage
// ---------------------------------------------------------------------------

/// `openAICompletionToClaudeMessage(responseBody)` — translate an OpenAI
/// chat-completion body into a Claude Messages response. `msg_`/`toolu_`
/// id fallbacks read [`Entropy::now_ms`]. Non-object input echoes through.
pub fn open_ai_completion_to_claude_message(
    response_body: &Value,
    entropy: Option<&Entropy>,
) -> Result<Value, String> {
    let ent = entropy.copied().unwrap_or_default();
    ent.scope(|| port::open_ai_completion_to_claude_message(response_body.clone()))
}

// ---------------------------------------------------------------------------
// toolCall.js — body repair passes (diff path)
// ---------------------------------------------------------------------------

/// `ensureToolCallIds(body)` — fill missing tool-call `id`s in place
/// (returns the mutated body).
pub fn ensure_tool_call_ids(body: &Value) -> Result<Value, String> {
    port::ensure_tool_call_ids(body.clone())
}

/// `ensureToolCallIdsEdits(body)` — adapter export `{result, edits}` /
/// `{edits, error}`; the JS wrapper replays `edits` onto `body`.
pub fn ensure_tool_call_ids_edits(body: &Value) -> Result<Value, String> {
    port::ensure_tool_call_ids_edits(body.clone())
}

/// `fallbackToolCallId(index)` — `"call_<index>_<ts>"` (or `"call_<ts>"`
/// when `index` is `None`/JS `undefined`). `index` stays `Value` because JS
/// string-coerces it (`[1,2]` → `"1,2"`, objects → `"[object Object]"`).
/// The timestamp reads [`Entropy::now_ms`].
pub fn fallback_tool_call_id(
    index: Option<&Value>,
    entropy: Option<&Entropy>,
) -> Result<String, String> {
    let ent = entropy.copied().unwrap_or_default();
    Ok(js_string(
        &ent.scope(|| port::fallback_tool_call_id(opt_value(index)))?,
    ))
}

/// `fixMissingToolResponses(body)` — insert empty `role:"tool"` messages
/// for unanswered tool calls (returns the mutated body).
pub fn fix_missing_tool_responses(body: &Value) -> Result<Value, String> {
    port::fix_missing_tool_responses(body.clone())
}

/// `fixMissingToolResponsesEdits(body)` — adapter export
/// `{result, edits}` / `{edits, error}`.
pub fn fix_missing_tool_responses_edits(body: &Value) -> Result<Value, String> {
    port::fix_missing_tool_responses_edits(body.clone())
}

// ---------------------------------------------------------------------------
// modality/param stripping (diff path)
// ---------------------------------------------------------------------------

/// `stripUnsupportedModalities(body, sourceFormat, caps)` — remove content
/// parts the target format cannot carry (returns the mutated body).
/// `source_format` is `&str` (a wire format name); `caps` is the
/// provider-capability table (arbitrary JSON).
pub fn strip_unsupported_modalities(
    body: &Value,
    source_format: &str,
    caps: &Value,
) -> Result<Value, String> {
    port::strip_unsupported_modalities(body.clone(), s(source_format), caps.clone())
}

/// `stripUnsupportedModalitiesEdits(body, sourceFormat, caps)` — adapter
/// export `{result, edits}` / `{edits, error}`.
pub fn strip_unsupported_modalities_edits(
    body: &Value,
    source_format: &str,
    caps: &Value,
) -> Result<Value, String> {
    port::strip_unsupported_modalities_edits(body.clone(), s(source_format), caps.clone())
}

/// `stripUnsupportedParams(provider, model, body)` — delete request-body
/// params the provider/model combination rejects (returns the mutated
/// body). `provider`/`model` stay `Value`: JS reads them through regexes
/// and registry lookups with coercion.
pub fn strip_unsupported_params(
    provider: &Value,
    model: &Value,
    body: &Value,
) -> Result<Value, String> {
    port::strip_unsupported_params(provider.clone(), model.clone(), body.clone())
}

/// `stripUnsupportedParamsEdits(provider, model, body, modelMaxOutput)` —
/// adapter export `{edits}`; `model_max_output` is the adapter-computed
/// `getCapabilitiesForModel(provider, model).maxOutput` (number or null).
pub fn strip_unsupported_params_edits(
    provider: &Value,
    model: &Value,
    body: &Value,
    model_max_output: &Value,
) -> Result<Value, String> {
    port::strip_unsupported_params_edits(
        provider.clone(),
        model.clone(),
        body.clone(),
        model_max_output.clone(),
    )
}

// ---------------------------------------------------------------------------
// thinkingUnified.js — applyThinking (diff path)
// ---------------------------------------------------------------------------

/// `applyThinking(targetFormat, model, body, provider?, intent?, deps)` —
/// apply the resolved thinking intent to `body` (returns the mutated
/// body). `deps` carries `{caps, supportedLevels, transportFmt,
/// providerFmt}` computed from the JS capability/provider tables.
/// `provider`/`intent`: `None` models JS `undefined`.
pub fn apply_thinking(
    target_format: &str,
    model: &str,
    body: &Value,
    provider: Option<&Value>,
    intent: Option<&Value>,
    deps: &Value,
) -> Result<Value, String> {
    port::apply_thinking(
        s(target_format),
        s(model),
        body.clone(),
        opt_value(provider),
        opt_value(intent),
        deps.clone(),
    )
}

/// `applyThinkingEdits(targetFormat, model, body, provider?, intent?, deps)`
/// — adapter export `{edits}`; the JS wrapper replays them onto `body`.
pub fn apply_thinking_edits(
    target_format: &str,
    model: &str,
    body: &Value,
    provider: Option<&Value>,
    intent: Option<&Value>,
    deps: &Value,
) -> Result<Value, String> {
    port::apply_thinking_edits(
        s(target_format),
        s(model),
        body.clone(),
        opt_value(provider),
        opt_value(intent),
        deps.clone(),
    )
}
