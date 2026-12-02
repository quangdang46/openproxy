//! Kiro conversation canonicalization — ports of the JavaScript helpers in
//! 9router `open-sse/translator/concerns/kiroConversation.js`.
//!
//! These functions normalize OpenAI/Claude tool definitions into Kiro
//! `toolSpecification` specs and canonicalize an inbound conversation into the
//! strict Kiro wire shape: alternating user/assistant turns, adjacent one-to-one
//! tool-use/tool-result pairs with reserved ids, and tool specs only on the
//! final (current) user message.
//!
//! All three public functions delegate to the `translator-concerns` crate —
//! the rust-anything port of `open-sse/translator/concerns/` verified against
//! 6867 recorded oracle cases — via `translator_concerns::port::*`. The
//! `HashMap` name map crosses the wire as a `{"$map": [[k, v], …]}` marker
//! object (the rust-anything wire encoding for JS `Map`), matching what the
//! crate's `normalizeKiroToolSpecs`/`canonicalizeKiroConversation` ports
//! produce and consume.
//!
//! Error policy: the JS originals throw `TypeError`s on malformed input. The
//! crate surfaces those as `Err(String)`, but the request translators that
//! call these helpers return `bool` (no error channel — `translate_request`
//! ignores the transform result), so an `Err` is logged and degraded to the
//! least-harmful output rather than propagated. For the inputs these
//! functions receive — turn/spec arrays built by openproxy's own translators
//! and session replay — the crate's `Err` paths are unreachable in practice;
//! the only reachable trigger is a literal `{"$…": …}` marker-shaped value in
//! client-supplied tool schemas (the documented wire-domain caveat, identical
//! to the N-API adapter's).

use serde_json::{json, Value};
use std::collections::HashMap;

/// Tally of structural repairs performed while canonicalizing a conversation.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KiroRepairs {
    /// Tool uses that had no matching tool result (flattened to text).
    pub missing_results: usize,
    /// Tool results that had no matching tool use (flattened to text).
    pub orphan_results: usize,
    /// Tool uses dropped because they had no spec and/or a null input.
    pub invalid_tool_uses: usize,
}

// ---------------------------------------------------------------------------
// Wire-domain helpers (rust-anything marker codec, JSON-safe subset)
// ---------------------------------------------------------------------------

/// Encode a `HashMap<String, String>` as the wire `{"$map": [[k, v], …]}`
/// marker the crate's `parse_name_map` accepts (JS `Map` semantics:
/// insertion-ordered, `SameValueZero` keys — string keys only here).
fn name_map_to_wire(map: &HashMap<String, String>) -> Value {
    let entries: Vec<Value> = map
        .iter()
        .map(|(k, v)| json!([k, v]))
        .collect();
    json!({ "$map": entries })
}

/// Decode the crate's `nameMap` output — `{"$map": [[k, v], …]}` — back into
/// a `HashMap`. Non-string pairs are dropped (the JS map only ever holds
/// string→string tool-name mappings).
fn name_map_from_wire(value: &Value) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(entries) = value.get("$map").and_then(Value::as_array) {
        for pair in entries {
            let kv = match pair.as_array() {
                Some(kv) if kv.len() == 2 => kv,
                _ => continue,
            };
            if let (Some(k), Some(v)) = (kv[0].as_str(), kv[1].as_str()) {
                map.insert(k.to_string(), v.to_string());
            }
        }
    }
    map
}

/// Read a count out of the wire domain: plain JSON numbers and the
/// `{"$num": "…"}` marker (js::number emits the marker for values that are not
/// safe integers) both decode to `usize`.
fn wire_usize(value: Option<&Value>) -> usize {
    let Some(v) = value else { return 0 };
    if let Some(n) = v.as_u64() {
        return n as usize;
    }
    if let Some(n) = v.as_f64() {
        return n.max(0.0) as usize;
    }
    if let Some(marker) = v.as_object().and_then(|o| o.get("$num")) {
        if let Some(s) = marker.as_str() {
            return s.parse::<f64>().map(|n| n.max(0.0) as usize).unwrap_or(0);
        }
    }
    0
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Validate the final Kiro wire conversation without mutating it.
///
/// Returns `(valid, errors)` where `errors` uses the JS error codes
/// (`role:{i}`, `pair:{i}`, `id:{i}`, `spec:{i}`, `orphan:0`, `current`).
/// Delegates to `translator_concerns::port::validate_kiro_conversation`;
/// `Err` (unreachable for array arguments) degrades to `(false, [])`.
pub fn validate_kiro_conversation(
    history: &[Value],
    current_message: &Value,
    tool_specs: &[Value],
) -> (bool, Vec<String>) {
    let result = translator_concerns::port::validate_kiro_conversation(
        Value::Array(history.to_vec()),
        current_message.clone(),
        Value::Array(tool_specs.to_vec()),
    );
    match result {
        Ok(v) => {
            let valid = v.get("valid").and_then(Value::as_bool).unwrap_or(false);
            let errors = v
                .get("errors")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            (valid, errors)
        }
        Err(e) => {
            tracing::error!("kiro validateKiroConversation failed: {e}");
            (false, Vec::new())
        }
    }
}

/// Normalize OpenAI/Claude-shaped tool definitions into Kiro tool specs.
///
/// Returns the specs array and a map from each raw tool name to its unique
/// Kiro name. Empty names and repeated raw names are skipped.
///
/// Delegates to `translator_concerns::port::normalize_kiro_tool_specs`.
/// `Err` (JS `TypeError` on malformed schemas — unreachable for plain client
/// JSON absent literal `$`-marker values) degrades to empty specs/map and is
/// logged; the request translators have no error channel (see module docs).
pub fn normalize_kiro_tool_specs(tools: &Value) -> (Vec<Value>, HashMap<String, String>) {
    match translator_concerns::port::normalize_kiro_tool_specs(tools.clone()) {
        Ok(v) => {
            let specs = v
                .get("specs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let name_map = name_map_from_wire(v.get("nameMap").unwrap_or(&Value::Null));
            (specs, name_map)
        }
        Err(e) => {
            tracing::error!("kiro normalizeKiroToolSpecs failed: {e}");
            (Vec::new(), HashMap::new())
        }
    }
}

/// Produce a strict Kiro conversation: alternating turns, current user message,
/// adjacent one-to-one tool use/result pairs, and tool specs only on the
/// current message.
///
/// Returns `(history, current_message, repairs, valid)`.
///
/// Delegates to `translator_concerns::port::canonicalize_kiro_conversation`
/// with the `{history, currentMessage, modelId, toolSpecs, nameMap}` argument
/// object the JS original destructures. `Err` degrades to the uncanonicalized
/// inputs with `valid = false` (logged) — the resulting payload fails upstream
/// validation rather than silently passing bad turns through.
#[allow(clippy::too_many_arguments)]
pub fn canonicalize_kiro_conversation(
    history: &[Value],
    current_message: &Value,
    model_id: &str,
    tool_specs: &[Value],
    name_map: &HashMap<String, String>,
) -> (Vec<Value>, Value, KiroRepairs, bool) {
    let arg = json!({
        "history": Value::Array(history.to_vec()),
        "currentMessage": current_message.clone(),
        "modelId": model_id,
        "toolSpecs": Value::Array(tool_specs.to_vec()),
        "nameMap": name_map_to_wire(name_map),
    });
    match translator_concerns::port::canonicalize_kiro_conversation(arg) {
        Ok(v) => {
            let out_history = v
                .get("history")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let out_current = v
                .get("currentMessage")
                .cloned()
                .unwrap_or_else(|| current_message.clone());
            let repairs_v = v.get("repairs").cloned().unwrap_or(Value::Null);
            let repairs = KiroRepairs {
                missing_results: wire_usize(repairs_v.get("missingResults")),
                orphan_results: wire_usize(repairs_v.get("orphanResults")),
                invalid_tool_uses: wire_usize(repairs_v.get("invalidToolUses")),
            };
            let valid = v.get("valid").and_then(Value::as_bool).unwrap_or(false);
            (out_history, out_current, repairs, valid)
        }
        Err(e) => {
            tracing::error!("kiro canonicalizeKiroConversation failed: {e}");
            (
                history.to_vec(),
                current_message.clone(),
                KiroRepairs::default(),
                false,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tool_specs_sanitizes_and_dedupes_names() {
        let tools = json!([
            {
                "type": "function",
                "function": {
                    "name": "get weather",
                    "description": "Get the weather",
                    "parameters": {
                        "type": "object",
                        "properties": { "city": { "type": "string" } },
                        "required": ["city"],
                        "additionalProperties": false
                    }
                }
            },
            { "name": "get_weather", "description": "Dup" },
            { "name": "get___weather!!!", "description": "Loud" },
            { "name": "get-weather", "description": "Hyphen" },
            { "name": "get weather", "description": "Repeat (skipped)" },
            { "name": "   ", "description": "Blank (skipped)" },
            { "name": "no-desc" }
        ]);
        let (specs, name_map) = normalize_kiro_tool_specs(&tools);
        assert_eq!(specs.len(), 5);
        assert_eq!(name_map.len(), 5);
        assert_eq!(
            name_map.get("get weather"),
            Some(&"get_weather".to_string())
        );
        assert_eq!(
            name_map.get("get_weather"),
            Some(&"get_weather_2".to_string())
        );
        // The crate (recorded JS oracle) keeps the underscores:
        // `get___weather!!!` → `get___weather`, not the old hand-port's
        // underscore-collapsed `get_weather_3`.
        assert_eq!(
            name_map.get("get___weather!!!"),
            Some(&"get___weather".to_string())
        );
        assert_eq!(
            name_map.get("get-weather"),
            Some(&"get-weather".to_string())
        );
        assert_eq!(name_map.get("no-desc"), Some(&"no-desc".to_string()));
        assert!(name_map.get("   ").is_none());

        let spec0 = &specs[0]["toolSpecification"];
        assert_eq!(spec0["name"], "get_weather");
        assert_eq!(spec0["description"], "Get the weather");
        let schema = &spec0["inputSchema"]["json"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["city"]["type"], "string");
        assert_eq!(schema["required"], json!(["city"]));
        assert!(schema.get("additionalProperties").is_none());

        let spec4 = &specs[4]["toolSpecification"];
        assert_eq!(spec4["name"], "no-desc");
        assert_eq!(spec4["description"], "Tool: no-desc");
    }

    #[test]
    fn canonicalize_merges_consecutive_user_turns_with_tool_results() {
        // Guard test from bead .96: consecutive user turns (each carrying
        // toolResults) merge into one turn. Because the single merged turn is
        // the leading turn of the conversation, its toolResults are orphaned
        // (no preceding assistant tool_use) and are flattened to text — this
        // matches the JS reference byte-for-byte (verified against
        // `.tmp/9router` canonicalizeKiroConversation: current content
        // "a\n\nb\n\nnow\n\n[Tool result: one]\n\n[Tool result: two]").
        let history = json!([
            {
                "userInputMessage": {
                    "content": "a",
                    "userInputMessageContext": {
                        "toolResults": [
                            { "toolUseId": "r1", "status": "success", "content": [{ "text": "one" }] }
                        ]
                    }
                }
            },
            {
                "userInputMessage": {
                    "content": "b",
                    "userInputMessageContext": {
                        "toolResults": [
                            { "toolUseId": "r2", "status": "success", "content": [{ "text": "two" }] }
                        ]
                    }
                }
            }
        ]);
        let current = json!({ "userInputMessage": { "content": "now" } });
        let specs: Vec<Value> = vec![];
        let name_map: HashMap<String, String> = HashMap::new();
        let (hist, current_msg, repairs, valid) = canonicalize_kiro_conversation(
            history.as_array().unwrap(),
            &current,
            "model-x",
            &specs,
            &name_map,
        );
        assert!(hist.is_empty());
        assert!(valid);
        assert_eq!(
            current_msg["userInputMessage"]["content"],
            "a\n\nb\n\nnow\n\n[Tool result: one]\n\n[Tool result: two]"
        );
        assert_eq!(repairs.orphan_results, 2);
    }

    #[test]
    fn canonicalize_flattens_orphan_results() {
        let history: Vec<Value> = vec![];
        let current = json!({
            "userInputMessage": {
                "content": "what happened",
                "userInputMessageContext": {
                    "toolResults": [
                        { "toolUseId": "r1", "status": "error", "content": [{ "text": "boom" }] }
                    ]
                }
            }
        });
        let tool_specs: Vec<Value> = vec![];
        let name_map: HashMap<String, String> = HashMap::new();
        let (hist, current_msg, repairs, valid) =
            canonicalize_kiro_conversation(&history, &current, "claude-x", &tool_specs, &name_map);
        assert!(hist.is_empty());
        assert!(valid);
        assert_eq!(
            current_msg["userInputMessage"]["content"],
            "what happened\n\n[Tool result (error): boom]"
        );
        assert_eq!(repairs.orphan_results, 1);
        assert_eq!(repairs.missing_results, 0);
        assert_eq!(repairs.invalid_tool_uses, 0);
        assert!(current_msg["userInputMessage"]
            .get("userInputMessageContext")
            .is_none());
    }

    #[test]
    fn reconcile_pairs_and_reserves_ids() {
        let history: Vec<Value> = vec![
            json!({ "userInputMessage": { "content": "hi" } }),
            json!({
                "assistantResponseMessage": {
                    "content": "",
                    "toolUses": [
                        { "toolUseId": "orig_id", "name": "fetch", "input": { "url": "https://x" } }
                    ]
                }
            }),
        ];
        let current = json!({
            "userInputMessage": {
                "content": "here",
                "userInputMessageContext": {
                    "toolResults": [
                        { "toolUseId": "orig_id", "status": "success", "content": [{ "text": "data" }] }
                    ]
                }
            }
        });
        let (tool_specs, name_map) =
            normalize_kiro_tool_specs(&json!([{ "name": "fetch", "description": "Fetch" }]));
        let (hist, current_msg, repairs, valid) =
            canonicalize_kiro_conversation(&history, &current, "m", &tool_specs, &name_map);
        assert!(valid);
        assert_eq!(hist.len(), 2);
        let assistant = &hist[1]["assistantResponseMessage"];
        let calls = assistant["toolUses"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["name"], "fetch");
        assert_eq!(calls[0]["input"]["url"], "https://x");
        assert_eq!(calls[0]["toolUseId"], "orig_id");
        let results = current_msg["userInputMessage"]["userInputMessageContext"]["toolResults"]
            .as_array()
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["toolUseId"], "orig_id");
        assert_eq!(results[0]["status"], "success");
        assert_eq!(results[0]["content"][0]["text"], "data");
        assert_eq!(repairs.missing_results, 0);
        assert_eq!(repairs.orphan_results, 0);
        assert_eq!(repairs.invalid_tool_uses, 0);
    }

    #[test]
    fn calls_without_matching_result_become_text() {
        let history: Vec<Value> = vec![
            json!({ "userInputMessage": { "content": "go" } }),
            json!({
                "assistantResponseMessage": {
                    "content": "",
                    "toolUses": [
                        { "toolUseId": "c1", "name": "no_such_spec", "input": { "q": 1 } }
                    ]
                }
            }),
        ];
        let current = json!({
            "userInputMessage": {
                "content": "result",
                "userInputMessageContext": {
                    "toolResults": [
                        { "toolUseId": "c1", "status": "success", "content": [{ "text": "ok" }] }
                    ]
                }
            }
        });
        let tool_specs: Vec<Value> = vec![json!({
            "toolSpecification": {
                "name": "some_other_spec",
                "description": "d",
                "inputSchema": { "json": {} }
            }
        })];
        let name_map: HashMap<String, String> = HashMap::new();
        let (hist, current_msg, repairs, valid) =
            canonicalize_kiro_conversation(&history, &current, "m", &tool_specs, &name_map);
        assert!(valid);
        let assistant = &hist[1]["assistantResponseMessage"];
        assert!(assistant.get("toolUses").is_none());
        let content = assistant["content"].as_str().unwrap();
        assert!(content.contains("[Tool call: no_such_spec("));
        assert!(content.contains("{\"q\":1}"));
        assert!(repairs.invalid_tool_uses >= 1);
        let cur_content = current_msg["userInputMessage"]["content"].as_str().unwrap();
        assert!(cur_content.contains("[Tool result: ok]"));
        let ctx = current_msg["userInputMessage"]["userInputMessageContext"]
            .as_object()
            .unwrap();
        assert!(ctx.get("toolResults").is_none());
        assert!(ctx.get("tools").is_some());
    }
}
