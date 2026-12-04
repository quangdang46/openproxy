//! Port of `open-sse/translator/formats/claude.js`.
//!
//! Claude-specific request normalisation:
//!   - `prepare_claude_request` — normalise system prompt, thinking config,
//!     max_tokens handling, cache_control, tool dedup, and cloaking.
//!   - `normalize_claude_passthrough` — strip unsupported fields, align
//!     message format for Claude passthrough mode.

use serde_json::{json, Value};

use base64::Engine as _;

use crate::core::config::runtime_config::DEFAULT_MAX_TOKENS;
use crate::core::utils::claude_cloaking::apply_cloaking;

/// Default thinking signature injected when an `anthropic-compatible`
/// provider serves a thinking block without a valid signature.
const DEFAULT_THINKING_CLAUDE_SIGNATURE: &str = "EpwGCkYIChgCKkCzVUuRrg7CcglSUWEef4rH6o35g9UYS8ZPe0/VomQTBsFx6sttYNj5l8GqgW6ejuHyYqpFToxIbZl0bw17l5dJEgzCnqDO0Z8fRlMrNgsaDLS1cnCjC53KBqE0CCIwAADQdo1eO+7qPAmo8J4WR3JPmr92S97kmvr5K1iPMiOpkZNj8mEXW8uzBoOJs/9ZKoMFiqHJ3UObwaJDqFOW70E9oCwDoc6jesaWVAEdN5vWfKMpIkjFJjECdjIdkxyJNJ8Ib8yXVal3qwE7uThoPRqSZDdHB5mmwPEjWE/90cSYCbtX2YsJki1265CabBb8/QEkODXg4kgRrL+c8e8rRXz/dr1RswvaPuzEdGKHRNi9UooNUeOK4/ebx1KkP9YZttyohN9GWqlts36kOoW0Cfie/ABDgF9g534BPth/sstxDM6d79QlRmh6NxizyTF74DXJI34u0M4tTRchqE5pAq85SgdJaa+dix1yJPMji8m6nZkwJbscJb9rdc2MKyKWjz8QL2+rTSSuZ2F1k1qSsW0xNcI7qLcI12Vncfn/VqY6YOIZy/saZBR0ezXvN6g+UYbuIdyVg7AyIFZt3nbrO7/kmOEb2VKzygwklHGEIJHfFgMpH3JSrAzbZIowVHOF7VaJ+KXRFDCFin7hHTOiOsdg+1ij1mML9Z/x/9CP4b7OUcaQm1llDZPSHc6rZMNL3DdB+fW5YfmNgKU35S+7AMtA10nVILzDAk1UV4T2K9Do09JlI6rjOs9UuULlIN2Z0eE8YTlANR6uQcw7lMcdfqYE8tke4rDKc2dDiaS5vVe45VewICNpdXGN11yw8QqH7p27CR1HtN30e0tHXOR3bIwWk/Yb6O5fTaKG6Ri8e5ZCPvdD9HqepVi188nM0iTjJqL58F3ni04ECIhcbyaQWnuTes1Kw4CMwiZDLQkk8Hgz7HkUOf1btQTF/0nhD7ry0n0hAEg2PaDM3V6TjOjf4hEldRmeqERcQF1PfgKb6ZM12rlIIfUqKACczWJSzTV158+47HX36o0cgux6nFlv/DE+sEiRVxgB";

// ─── helpers ─────────────────────────────────────────────────────────

/// Block types that make a message count as non-empty even without text —
/// the `CONTENTFUL_BLOCKS` set in claude.js:36-42. `container_upload` (the
/// Files API file reference) must be listed: a user turn whose only block is
/// one is valid Anthropic input (#4316), and dropping it forwarded
/// `messages: []` to the provider.
fn is_contentful_block(block: &Value) -> bool {
    let t = block.get("type").and_then(Value::as_str).unwrap_or("");
    if t == "text" {
        return block
            .get("text")
            .and_then(Value::as_str)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
    }
    matches!(
        t,
        "tool_use" | "tool_result" | "image" | "document" | "container_upload"
    )
}

/// Check if a message has valid (non-empty / non-trivial) content.
fn has_valid_content(msg: &Value) -> bool {
    match msg.get("content") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        // Spec allows a bare content-block object; treat it as a one-block
        // array (claude.js hasValidContent `isContentfulBlock(msg.content)`).
        Some(Value::Object(_)) => msg.get("content").map(is_contentful_block).unwrap_or(false),
        Some(Value::Array(arr)) => arr.iter().any(is_contentful_block),
        _ => false,
    }
}

/// Models that reject `thinking.type = "adaptive"` + `output_config.effort`.
///
/// Version-aware port of 9router `isAdaptiveThinkingUnsupported`
/// (`open-sse/translator/formats/claude.js:175`, upstream v0.5.111 #5183):
/// Haiku 5+ (e.g. `claude-haiku-5.5`, `claude-haiku-5-5`) is adaptive-only;
/// the downgrade to `enabled`/`budget_tokens` applies only to Haiku <5 or
/// unversioned ids.
fn is_adaptive_thinking_unsupported(model: &str) -> bool {
    crate::core::utils::thinking_suffix::is_adaptive_thinking_unsupported(model)
}

/// Providers whose quirks include dropping `output_config`.
fn provider_drops_output_config(provider: &str) -> bool {
    matches!(provider, "minimax" | "minimax-cn")
}

/// Find the index of the last tool that does NOT have `defer_loading: true`.
///
/// Anthropic rejects tools carrying both `defer_loading:true` and `cache_control`
/// ("Tools defer_loading cannot use prompt caching", #3567). MCP clients put
/// `defer_loading` on tools that should not anchor a cache breakpoint.
/// Mirrors `lastCacheableToolIndex` in `open-sse/translator/formats/claude.js:19-25`.
fn last_cacheable_tool_index(tools: &[Value]) -> Option<usize> {
    tools.iter().rposition(|tool| {
        !tool
            .get("defer_loading")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    })
}

/// Strip the `[1m]` context marker from a model name if present.
///
/// When the 1M-context beta is toggled on, Claude Code marks requests as
/// `claude-opus-5[1m]`. The marker is a client-side annotation, not a valid
/// model id — requests carrying it fail at model resolution. The actual 1M
/// capability travels via the `anthropic-beta` header, which is forwarded untouched.
/// Mirrors `CONTEXT_MARKER` in `open-sse/utils/modelMarkers.js:11`.
///
/// The marker test/strip lives in the `model-markers` crate
/// (`rust/model-markers`), a real-Rust port of `stripModelContextMarker`
/// verified against 12 recorded oracle cases. This wrapper preserves the
/// local `(String, Option<&'static str>)` signature; note the crate (like
/// the JS original) trims the input for the marker test, so a name with
/// surrounding whitespace now matches where the old suffix-only check did
/// not — JS parity.
pub fn strip_model_context_marker(model: &str) -> (String, Option<&'static str>) {
    let stripped = model_markers::strip_model_context_marker(model);
    (
        stripped.model,
        stripped.context_marker.map(|m| m.as_str()),
    )
}

/// Regex pattern for valid Claude server_tool_use ids.
/// Must start with `srvtoolu_` followed by alphanumeric/underscore characters.
/// Anything else is considered a foreign id (from a non-Claude provider) and
/// must be dropped before sending to Claude to avoid 400 errors.
/// Mirrors `CLAUDE_SERVER_TOOL_USE_ID` in `open-sse/translator/formats/claude.js:124`.
/// Claude thinking-signature validation, ported from
/// `open-sse/utils/claudeSignature.js` (itself from CLIProxyAPI).
/// E-form: single-layer base64, decoded[0] == 0x12. R-form: double-layer
/// base64, outer decoded[0] == 'E', inner decoded[0] == 0x12.
/// Cache prefix `...#sig` is stripped before validation.
fn strip_cache_prefix(raw: &str) -> &str {
    let sig = raw.trim();
    if sig.is_empty() {
        return "";
    }
    match sig.find('#') {
        Some(i) => sig[i + 1..].trim(),
        None => sig,
    }
}

fn is_valid_claude_signature(raw: Option<&str>) -> bool {
    const MAX_LEN: usize = 32 * 1024 * 1024;
    const MARKER: u8 = 0x12;
    let sig = strip_cache_prefix(raw.unwrap_or(""));
    if sig.is_empty() || sig.len() > MAX_LEN {
        return false;
    }
    let bytes = sig.as_bytes();
    if bytes[0] == b'E' {
        match base64::engine::general_purpose::STANDARD.decode(sig) {
            Ok(d) => !d.is_empty() && d[0] == MARKER,
            Err(_) => false,
        }
    } else if bytes[0] == b'R' {
        let outer = match base64::engine::general_purpose::STANDARD.decode(sig) {
            Ok(d) => d,
            Err(_) => return false,
        };
        if outer.is_empty() || outer[0] != 0x45 {
            return false;
        }
        let inner_str = match String::from_utf8(outer) {
            Ok(s) => s,
            Err(_) => return false,
        };
        match base64::engine::general_purpose::STANDARD.decode(inner_str.trim()) {
            Ok(d) => !d.is_empty() && d[0] == MARKER,
            Err(_) => false,
        }
    } else {
        false
    }
}

fn is_valid_srvtoolu_id(id: &str) -> bool {
    // Mirrors CLAUDE_SERVER_TOOL_USE_ID = /^srvtoolu_[a-zA-Z0-9_]+$/ (+ requires ≥1 char after prefix)
    id.starts_with("srvtoolu_")
        && id.len() > 9
        && id[9..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

// ─── normalizeClaudePassthrough ─────────────────────────────────────

/// Normalize a native Claude passthrough body to match the Anthropic
/// Messages API spec.
///
/// Older Cowork / Claude Code clients emit beta-only shapes that OAuth
/// endpoints reject:
///   1. `thinking.type "adaptive"` — unsupported on Haiku → downgrade to
///      `enabled` with budget_tokens 10000.
///   2. `output_config.effort` — unsupported on Haiku → strip.
///   3. Mid-conversation `role: "system"` messages → hoist into the
///      top-level `system` field.
pub fn normalize_claude_passthrough(body: &mut Value, model: &str) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };

    // 1. Downgrade adaptive thinking for models that don't support it
    if is_adaptive_thinking_unsupported(model) {
        if let Some(thinking) = obj.get_mut("thinking") {
            if thinking.get("type").and_then(Value::as_str) == Some("adaptive") {
                *thinking = json!({"type": "enabled", "budget_tokens": 10000});
            }
        }

        // 2. Strip effort param for models that don't support it (keep other output_config fields)
        // 9router parity: only delete effort field, then remove output_config only if empty
        if let Some(oc) = obj.get_mut("output_config") {
            if oc.get("effort").is_some() {
                if let Some(oc_obj) = oc.as_object_mut() {
                    oc_obj.remove("effort");
                    if oc_obj.is_empty() {
                        obj.remove("output_config");
                    }
                }
            }
        }
    }

    // 3. Wrap bare content-block objects as one-element arrays before folding
    // (JS claude.js:222-224). Some clients send content: {block} instead of
    // [{block}]; the fold below assumes the array shape. A bare-object marker
    // must never survive normalization — strip client cache_control here.
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages.iter_mut() {
            let is_bare_object = msg
                .get("content")
                .is_some_and(|c| c.is_object() && !c.is_array());
            if is_bare_object {
                if let Some(content) = msg.get_mut("content") {
                    if let Some(block) = content.as_object_mut() {
                        block.remove("cache_control");
                        let wrapped = Value::Object(block.clone());
                        *content = Value::Array(vec![wrapped]);
                    }
                }
            }
        }
    }

    // 4. Fold mid-conversation system messages into the neighbouring turn
    // (JS claude.js:230-258). Hoisting into body.system would insert volatile
    // content ahead of the whole conversation and invalidate the prefix cache,
    // so fold in place: append to the previous user turn, else push a new one.
    // NOTE: step 3 (bare-object wrap) already normalized string content to
    // blocks, so the string arm below only fires for defensiveness.
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        let mut folded: Vec<Value> = Vec::with_capacity(messages.len());
        for msg in messages.drain(..) {
            if msg.get("role").and_then(Value::as_str) != Some("system") {
                folded.push(msg);
                continue;
            }
            let text = match msg.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(arr)) => arr
                    .iter()
                    .map(|b| match b {
                        Value::String(s) => s.clone(),
                        _ => b
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if text.trim().is_empty() {
                continue;
            }
            let block = json!({"type": "text", "text": text});
            let prev_is_user = folded
                .last()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("user");
            if prev_is_user {
                // Copy-on-write: the caller body is reused across
                // account-fallback attempts, so rebuild, never mutate.
                let prev = folded.pop().unwrap();
                let mut content: Vec<Value> = match prev.get("content") {
                    Some(Value::String(s)) => vec![json!({"type": "text", "text": s})],
                    Some(Value::Array(arr)) => arr.clone(),
                    _ => Vec::new(),
                };
                content.push(block);
                let mut merged = prev.as_object().cloned().unwrap_or_default();
                merged.insert("content".to_string(), Value::Array(content));
                folded.push(Value::Object(merged));
                continue;
            }
            folded.push(json!({"role": "user", "content": [block]}));
        }
        obj.insert("messages".to_string(), Value::Array(folded));
    }

    // 5. Drop thinking blocks whose signature is not Claude's (combo mixes
    // models, so foreign signatures leak into history and Anthropic rejects
    // them), drop foreign server_tool_use ids + orphaned results, and inject
    // a placeholder thinking block when thinking is enabled but none survived
    // (JS claude.js:260-305).
    let thinking_enabled = obj
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        == Some("enabled");
    let mut dropped_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages.iter_mut() {
            if msg.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };
            let mut has_tool_use = false;
            let mut has_kept_thinking = false;
            let mut kept_blocks = Vec::with_capacity(content.len());
            for block in content.drain(..) {
                let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                if block_type == "thinking" || block_type == "redacted_thinking" {
                    if is_valid_claude_signature(block.get("signature").and_then(Value::as_str)) {
                        has_kept_thinking = true;
                        kept_blocks.push(block);
                    }
                    continue;
                }
                if block_type == "server_tool_use"
                    && !is_valid_srvtoolu_id(block.get("id").and_then(Value::as_str).unwrap_or(""))
                {
                    if let Some(id) = block.get("id").and_then(Value::as_str) {
                        dropped_ids.insert(id.to_string());
                    }
                    continue;
                }
                if block_type == "tool_use" {
                    has_tool_use = true;
                }
                kept_blocks.push(block);
            }
            if thinking_enabled && !has_kept_thinking && has_tool_use {
                kept_blocks.insert(
                    0,
                    json!({
                        "type": "thinking",
                        "thinking": ".",
                        "signature": DEFAULT_THINKING_CLAUDE_SIGNATURE,
                    }),
                );
            }
            *content = kept_blocks;
        }

        // A dropped server_tool_use leaves its result behind; Anthropic rejects
        // a tool_result referencing an undeclared id, so both halves must go.
        if !dropped_ids.is_empty() {
            for msg in messages.iter_mut() {
                let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                    continue;
                };
                let mut kept = Vec::with_capacity(content.len());
                for block in content.drain(..) {
                    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                    let is_result =
                        block_type == "tool_result" || block_type == "web_search_tool_result";
                    if is_result
                        && dropped_ids.contains(
                            block
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                        )
                    {
                        continue; // drop orphaned result
                    }
                    kept.push(block);
                }
                *content = kept;
            }
        }
    }

    // 6. Drop empty text blocks and any message left with no content at all
    // (JS claude.js:311-319). Anthropic rejects empty text blocks (400); a
    // message stripped bare must be dropped, not padded.
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        let mut kept_msgs = Vec::with_capacity(messages.len());
        for msg in messages.drain(..) {
            let mut msg = msg;
            match msg.get("content") {
                Some(Value::String(s)) => {
                    if s.trim().is_empty() {
                        continue;
                    }
                }
                Some(Value::Array(_)) => {
                    if let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) {
                        content.retain(|block| {
                            !(block.get("type").and_then(Value::as_str) == Some("text")
                                && block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .is_empty())
                        });
                        if content.is_empty() {
                            continue;
                        }
                    }
                }
                _ => {}
            }
            kept_msgs.push(msg);
        }
        obj.insert("messages".to_string(), Value::Array(kept_msgs));
    }
}

// ─── anchorClaudeCache ──────────────────────────────────────────────

const CACHE_CONTROL_5M: &str = "ephemeral";
const CACHE_CONTROL_1H_TTL: &str = "1h";

/// Total blocks carrying cache_control across system, tools, and messages.
/// The upstream Messages API allows at most 4 markers per request.
/// Mirrors `countCacheControlBlocks` in claude.js:64-76.
fn count_cache_control_blocks(body: &Value) -> usize {
    let mut n = 0;
    if let Some(system) = body.get("system").and_then(Value::as_array) {
        n += system
            .iter()
            .filter(|b| b.get("cache_control").is_some())
            .count();
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        n += tools
            .iter()
            .filter(|t| t.get("cache_control").is_some())
            .count();
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for m in messages {
            if let Some(arr) = m.get("content").and_then(Value::as_array) {
                n += arr
                    .iter()
                    .filter(|b| b.get("cache_control").is_some())
                    .count();
            } else if m
                .get("content")
                .and_then(|c| c.get("cache_control"))
                .is_some()
            {
                n += 1;
            }
        }
    }
    n
}

/// Trim every marker past the 4-marker budget (JS claude.js:82-102). Head
/// anchors (last system block, last cacheable tool) are held; remaining slots
/// go to the tail-most of the other markers in document order.
fn cap_cache_control_blocks(body: &mut Value) {
    // Snapshot head-anchor identity: last system block + last cacheable tool.
    let last_system_idx = body
        .get("system")
        .and_then(Value::as_array)
        .map(|s| s.len().wrapping_sub(1));
    let last_tool_idx = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|t| t.as_slice())
        .and_then(last_cacheable_tool_index);
    // Collect marker coordinates in document order: system, tools, messages.
    let mut marked: Vec<(char, usize, usize)> = Vec::new();
    if let Some(system) = body.get("system").and_then(Value::as_array) {
        for (i, b) in system.iter().enumerate() {
            if b.get("cache_control").is_some() {
                marked.push(('s', i, 0));
            }
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for (i, t) in tools.iter().enumerate() {
            if t.get("cache_control").is_some() {
                marked.push(('t', i, 0));
            }
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for (mi, m) in messages.iter().enumerate() {
            if let Some(arr) = m.get("content").and_then(Value::as_array) {
                for (bi, b) in arr.iter().enumerate() {
                    if b.get("cache_control").is_some() {
                        marked.push(('m', mi, bi));
                    }
                }
            }
        }
    }
    let is_head = |(kind, i, _): &(char, usize, usize)| {
        (*kind == 's' && Some(*i) == last_system_idx) || (*kind == 't' && Some(*i) == last_tool_idx)
    };
    let head_count = marked.iter().filter(|m| is_head(m)).count();
    let keep = 4usize.saturating_sub(head_count);
    let rest: Vec<(char, usize, usize)> = marked.into_iter().filter(|m| !is_head(m)).collect();
    let drop_n = rest.len().saturating_sub(keep);
    for (kind, i, j) in rest.into_iter().take(drop_n) {
        match kind {
            's' => {
                if let Some(b) = body
                    .get_mut("system")
                    .and_then(Value::as_array_mut)
                    .and_then(|s| s.get_mut(i))
                {
                    if let Some(o) = b.as_object_mut() {
                        o.remove("cache_control");
                    }
                }
            }
            't' => {
                if let Some(t) = body
                    .get_mut("tools")
                    .and_then(Value::as_array_mut)
                    .and_then(|t| t.get_mut(i))
                {
                    if let Some(o) = t.as_object_mut() {
                        o.remove("cache_control");
                    }
                }
            }
            _ => {
                if let Some(b) = body
                    .get_mut("messages")
                    .and_then(Value::as_array_mut)
                    .and_then(|m| m.get_mut(i))
                    .and_then(|m| m.get_mut("content"))
                    .and_then(Value::as_array_mut)
                    .and_then(|c| c.get_mut(j))
                {
                    if let Some(o) = b.as_object_mut() {
                        o.remove("cache_control");
                    }
                }
            }
        }
    }
}

/// Put a 5m breakpoint on the last cache-eligible block of a message.
/// thinking/redacted_thinking blocks do not accept cache_control.
/// Mirrors `markLastCacheableBlock` in claude.js:326-335.
fn mark_last_cacheable_block(msg: &mut Value) -> bool {
    let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };
    for block in content.iter_mut().rev() {
        let Some(block_obj) = block.as_object_mut() else {
            continue;
        };
        let t = block_obj.get("type").and_then(Value::as_str).unwrap_or("");
        if t == "thinking" || t == "redacted_thinking" {
            continue;
        }
        block_obj.insert(
            "cache_control".to_string(),
            json!({"type": CACHE_CONTROL_5M}),
        );
        return true;
    }
    false
}

/// In an agent's tool loop a request ends with the results of the last
/// assistant turn's tool calls — after that turn's breakpoint. They go at the
/// full input price, and the next request (which appends to them) writes them
/// into the cache. When the 4-marker budget has room, a 5m breakpoint on that
/// final user turn caches them now, and the next request reads them.
/// Mirrors `markFinalToolResults` in claude.js:380-389.
fn mark_final_tool_results(body: &mut Value) -> bool {
    let eligible = {
        let Some(messages) = body.get("messages").and_then(Value::as_array) else {
            return false;
        };
        let Some(last) = messages.last() else {
            return false;
        };
        if last.get("role").and_then(Value::as_str) != Some("user") {
            return false;
        }
        let Some(content) = last.get("content").and_then(Value::as_array) else {
            return false;
        };
        content
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            && !content.iter().any(|b| b.get("cache_control").is_some())
            && count_cache_control_blocks(body) < 4
    };
    if !eligible {
        return false;
    }
    let Some(last) = body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .and_then(|m| m.last_mut())
    else {
        return false;
    };
    mark_last_cacheable_block(last)
}

/// Re-anchor cache breakpoints on a Claude passthrough body (same policy as
/// prepareClaudeRequest): last tool + last system block at 1h, last assistant
/// at 5m. Client markers point at pre-normalization offsets, so they are
/// dropped. Must run LAST, after every step that reshapes system/tools/
/// messages. Mirrors `anchorClaudeCache` in claude.js:343-410.
pub fn anchor_claude_cache(body: &mut Value) {
    if body.as_object().is_none() {
        return;
    }

    // Invalid markers first, whatever the budget: Anthropic rejects a tool
    // carrying BOTH defer_loading and cache_control (#3567).
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        for t in tools.iter_mut() {
            if t.get("defer_loading").and_then(Value::as_bool) == Some(true) {
                if let Some(o) = t.as_object_mut() {
                    o.remove("cache_control");
                }
            }
        }
    }

    // Head anchors first, before any budget guard: the 1h TTL on
    // system/tools is the point of re-anchoring.
    if let Some(system) = body.get_mut("system").and_then(Value::as_array_mut) {
        let last = system.len().wrapping_sub(1);
        for (i, block) in system.iter_mut().enumerate() {
            let Some(block_obj) = block.as_object_mut() else {
                continue;
            };
            if i == last {
                block_obj.insert(
                    "cache_control".to_string(),
                    json!({"type": CACHE_CONTROL_5M, "ttl": CACHE_CONTROL_1H_TTL}),
                );
            } else {
                block_obj.remove("cache_control");
            }
        }
    }

    let last_tool = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|t| t.as_slice())
        .and_then(last_cacheable_tool_index);
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        let last = last_tool;
        for (i, tool) in tools.iter_mut().enumerate() {
            let Some(tool_obj) = tool.as_object_mut() else {
                continue;
            };
            if Some(i) == last {
                tool_obj.insert(
                    "cache_control".to_string(),
                    json!({"type": CACHE_CONTROL_5M, "ttl": CACHE_CONTROL_1H_TTL}),
                );
            } else {
                tool_obj.remove("cache_control");
            }
        }
    }

    // Budget guard AFTER the head anchors: at >= 4 markers the client spent
    // the rest of the budget — trim instead of re-anchoring the tail.
    if count_cache_control_blocks(&*body) >= 4 {
        cap_cache_control_blocks(body);
        return;
    }

    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        let mut anchored = false;
        for msg in messages.iter_mut().rev() {
            let is_array = msg.get("content").and_then(Value::as_array).is_some();
            if !is_array {
                continue;
            }
            // Strip stale client markers on every message content block.
            if let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) {
                for block in content.iter_mut() {
                    if let Some(o) = block.as_object_mut() {
                        o.remove("cache_control");
                    }
                }
            }
            // Prefer the last assistant turn: it ends a completed exchange.
            if anchored || msg.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            anchored = mark_last_cacheable_block(msg);
        }

        // First turn has no assistant yet — anchor the final message instead.
        if !anchored {
            for msg in messages.iter_mut().rev() {
                if mark_last_cacheable_block(msg) {
                    break;
                }
            }
        }
    }

    // ...and a tool loop's final tool results, so the next step reads them
    // (claude.js:461).
    mark_final_tool_results(body);
}

// ─── trailing user turn / prefill ───────────────────────────────────

/// Placeholder text for the restored trailing user turn.
/// Mirrors `TRAILING_USER_PLACEHOLDER` in claude.js:352.
const TRAILING_USER_PLACEHOLDER: &str = "Continue.";

/// Role the client's conversation actually ended on, in the source format's
/// own shape — not every source uses `messages[]` (Gemini/Antigravity:
/// `contents[]`, Responses/Codex: `input[]`). Only an explicit trailing
/// `model`/`assistant` turn is real prefill and must reach
/// [`ensure_trailing_user_turn`] as `"assistant"`; every other tail
/// (including no role, e.g. a function output) stays `None` so the
/// emptied-turn fix still applies.
/// Mirrors `detectClientLastRole` in open-sse/translator/index.js:60-66.
pub fn detect_client_last_role(body: &Value) -> Option<&str> {
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        return messages
            .last()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);
    }
    let items = body
        .get("contents")
        .and_then(Value::as_array)
        .or_else(|| body.get("input").and_then(Value::as_array))?;
    let role = items.last()?.get("role")?.as_str()?;
    if role == "assistant" || role == "model" {
        Some("assistant")
    } else {
        None
    }
}

/// Newer Claude models reject a body that ends on an assistant turn ("does not
/// support assistant message prefill"). Cleanup passes delete messages left
/// empty, so a trailing user turn that was empty (or held only dropped blocks)
/// silently turns the previous assistant turn into the last one. Restore a
/// user turn only when the client did not itself end on assistant (real
/// prefill is its choice).
/// Mirrors `ensureTrailingUserTurn` in claude.js:355-360 and the post-prepare
/// call in translator/index.js:153.
pub fn ensure_trailing_user_turn(messages: &mut Vec<Value>, original_last_role: Option<&str>) {
    if original_last_role == Some("assistant") {
        return;
    }
    let ends_on_assistant = messages
        .last()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        == Some("assistant");
    if !ends_on_assistant {
        return;
    }
    messages.push(json!({
        "role": "user",
        "content": [{"type": "text", "text": TRAILING_USER_PLACEHOLDER}]
    }));
}

// ─── prepareClaudeRequest ───────────────────────────────────────────

/// Prepare a request body for a Claude-format endpoint.
///
/// - Drop `output_config` for providers with the quirk (MiniMax).
/// - Clamp `max_tokens` to [`DEFAULT_MAX_TOKENS`] (64k).
/// - Clean `cache_control` on system, messages, and tools.
/// - Filter empty messages; fix tool_use / tool_result ordering.
/// - Handle thinking blocks (signature validation for native Claude,
///   default-signature injection for `anthropic-compatible`).
/// - Apply cloaking for OAuth tokens.
pub fn prepare_claude_request(
    body: &mut Value,
    provider: &str,
    api_key: Option<&str>,
    client_headers: Option<&std::collections::HashMap<String, String>>,
    connection_id: Option<&str>,
) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };

    // ── quirk: drop output_config for MiniMax ──
    if provider_drops_output_config(provider) {
        obj.remove("output_config");
    }

    // ── per-model capability rules (9router claude.js parity, bead
    // openproxy-4d5h.45) ──
    // Resolved once: drives the max_tokens ceiling, the thinking-off
    // substitution and the forced-tool_choice downgrade below.
    let model_id = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let model_caps =
        crate::core::combo::capabilities::get_capabilities_for_model(provider, &model_id);

    // Models whose API rejects thinking "disabled" (Sonnet 5.5 takes
    // "between_tools" in its place). Runs on every Claude-bound body, so
    // OpenAI clients, native passthrough and provider-level "off" overrides
    // are all covered.
    if let Some(off_type) = model_caps.thinking_off_type {
        let is_disabled = obj
            .get("thinking")
            .and_then(|t| t.get("type"))
            .and_then(Value::as_str)
            == Some("disabled");
        if is_disabled {
            if let Some(t) = obj.get_mut("thinking").and_then(Value::as_object_mut) {
                t.insert("type".to_string(), json!(off_type));
            }
            // between_tools only accepts effort up to high.
            let effort = obj
                .get("output_config")
                .and_then(|o| o.get("effort"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if matches!(effort.as_deref(), Some("xhigh") | Some("max")) {
                if let Some(o) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
                    o.insert("effort".to_string(), json!("high"));
                }
            }
        }
    }
    // Opus/Sonnet 5.5 reject forced tool_choice (any/tool) with a 400 —
    // downgrade to auto, preserving disable_parallel_tool_use.
    if !model_caps.forced_tool_choice {
        let forced = obj
            .get("tool_choice")
            .and_then(|t| t.get("type"))
            .and_then(Value::as_str)
            .map(|t| t == "any" || t == "tool")
            .unwrap_or(false);
        if forced {
            let disable_parallel = obj
                .get("tool_choice")
                .and_then(|t| t.get("disable_parallel_tool_use"))
                .cloned();
            let mut auto = serde_json::Map::new();
            auto.insert("type".to_string(), json!("auto"));
            if let Some(d) = disable_parallel {
                auto.insert("disable_parallel_tool_use".to_string(), d);
            }
            obj.insert("tool_choice".to_string(), Value::Object(auto));
        }
    }

    // ── clamp max_tokens to model-aware ceiling ──
    // 9router claude.js: `modelCaps.maxOutput || DEFAULT_MAX_TOKENS` — the
    // capabilities matrix (1M-context Claude rows publish 128000) replaces
    // the old opus/sonnet name heuristic so dotted 5.x ids clamp correctly.
    let ceiling: u64 = if model_caps.max_output > 0 {
        model_caps.max_output
    } else {
        DEFAULT_MAX_TOKENS as u64
    };
    if let Some(max_tokens) = obj.get("max_tokens").and_then(Value::as_u64) {
        if max_tokens > ceiling {
            obj.insert("max_tokens".to_string(), json!(ceiling));
        }
    }

    // ── thinking budget reconciliation (9router claude.js parity) ──
    // If the thinking budget is not strictly below max_tokens, Claude 400s —
    // raise max_tokens to budget + 1024 (capped at the ceiling) and shrink
    // the budget to max(1024, max_tokens - 1024).
    if obj
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        == Some("enabled")
    {
        if let (Some(budget_tokens), Some(max_tokens)) = (
            obj.get("thinking")
                .and_then(|t| t.get("budget_tokens"))
                .and_then(Value::as_u64),
            obj.get("max_tokens").and_then(Value::as_u64),
        ) {
            if budget_tokens >= max_tokens {
                let new_max = (budget_tokens + 1024).min(ceiling);
                obj.insert("max_tokens".to_string(), json!(new_max));
                if budget_tokens >= new_max {
                    if let Some(v) = obj
                        .get_mut("thinking")
                        .and_then(Value::as_object_mut)
                        .and_then(|t| t.get_mut("budget_tokens"))
                    {
                        *v = json!(1024u64.max(new_max - 1024));
                    }
                }
            }
        }
    }

    // ── 1. System: strip all cache_control, add to last block ──
    if let Some(system) = obj.get_mut("system").and_then(Value::as_array_mut) {
        let len = system.len();
        for (i, block) in system.iter_mut().enumerate() {
            if let Some(block_obj) = block.as_object_mut() {
                block_obj.remove("cache_control");
                if i == len - 1 {
                    block_obj.insert(
                        "cache_control".to_string(),
                        json!({"type": "ephemeral", "ttl": "1h"}),
                    );
                }
            }
        }
    }

    // ── 2. Messages ──
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        let len = messages.len();
        // Role the client actually ended on, before filtering can drop an
        // emptied trailing turn (claude.js:563 `originalLastRole`).
        let original_last_role = messages
            .last()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .map(str::to_string);

        // Pass 1: remove cache_control + filter empty messages
        let mut filtered: Vec<Value> = Vec::with_capacity(len);
        for (i, msg) in messages.drain(..).enumerate() {
            let mut msg = msg;
            // Remove cache_control from content blocks
            if let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) {
                for block in content.iter_mut() {
                    if let Some(block_obj) = block.as_object_mut() {
                        block_obj.remove("cache_control");
                    }
                }
            }

            // Keep final assistant even if empty, otherwise check valid content
            let is_final_assistant =
                i == len - 1 && msg.get("role").and_then(Value::as_str) == Some("assistant");
            if is_final_assistant || has_valid_content(&msg) {
                filtered.push(msg);
            }
        }

        // Pass 1.5: fix tool_use / tool_result ordering
        filtered = fix_tool_use_ordering(filtered);

        // Newer Claude models 400 on a body ending in an assistant turn —
        // restore a trailing user turn unless the client itself ended on
        // assistant (explicit prefill, claude.js:588).
        ensure_trailing_user_turn(&mut filtered, original_last_role.as_deref());

        // Re-insert messages (we need to work with them for pass 2)
        *messages = filtered;
    }

    // Check if thinking is enabled AND last message is from user
    // (separate from the mutable borrow above). 9router 633c82f5: DeepSeek
    // models behind opencode-go's /messages transport carry
    // `thinking.type "adaptive"` (claude-adaptive wire), which also counts
    // as thinking-enabled for the tool_use pass-back below.
    let thinking_type = obj
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str);
    let deepseek_served = provider == "deepseek"
        || (provider == "opencode-go"
            && crate::core::utils::tool_deduper::is_deepseek_model_pub(&model_id));
    let last_msg_is_user = obj
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|msgs| msgs.last())
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        == Some("user");
    let thinking_enabled = last_msg_is_user
        && (thinking_type == Some("enabled")
            || (deepseek_served && thinking_type == Some("adaptive")));
    let needs_thinking_tool_use = thinking_enabled && last_msg_is_user;

    // Pass 2 (reverse): cache_control on last assistant + thinking handling
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        let mut last_assistant_processed = false;
        let is_claude_native = provider == "claude" || provider == "anthropic";
        let is_anthropic_compatible =
            is_claude_native || provider.starts_with("anthropic-compatible");

        for msg in messages.iter_mut().rev() {
            if msg.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };

            // Add cache_control to last non-thinking block of first (from end) assistant with content
            if !last_assistant_processed && !content.is_empty() {
                for block in content.iter_mut().rev() {
                    let t = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if t != "thinking" && t != "redacted_thinking" {
                        if let Some(block_obj) = block.as_object_mut() {
                            block_obj
                                .insert("cache_control".to_string(), json!({"type": "ephemeral"}));
                        }
                        break;
                    }
                }
                last_assistant_processed = true;
            }

            // Handle thinking blocks for Anthropic endpoint
            if is_anthropic_compatible {
                let mut has_tool_use = false;
                let mut has_thinking = false;

                let mut kept: Vec<Value> = Vec::with_capacity(content.len());
                for block in content.drain(..) {
                    let t = block.get("type").and_then(Value::as_str).unwrap_or("");
                    let is_thinking = t == "thinking" || t == "redacted_thinking";
                    if is_thinking {
                        has_thinking = true;
                        if is_claude_native {
                            // Preserve valid signatures, drop invalid blocks
                            let sig = block.get("signature").and_then(Value::as_str).unwrap_or("");
                            if !sig.is_empty() {
                                kept.push(block);
                            }
                            // else: drop invalid thinking blocks
                        } else {
                            // anthropic-compatible: replace with default signature
                            let mut b = block;
                            if let Some(block_obj) = b.as_object_mut() {
                                block_obj.insert(
                                    "signature".to_string(),
                                    Value::String(DEFAULT_THINKING_CLAUDE_SIGNATURE.to_string()),
                                );
                            }
                            kept.push(b);
                        }
                        continue;
                    }
                    if t == "tool_use" {
                        has_tool_use = true;
                    }
                    kept.push(block);
                }
                *content = kept;

                // Add thinking block if thinking enabled + has tool_use but no thinking
                if needs_thinking_tool_use && !has_thinking && has_tool_use {
                    content.insert(
                        0,
                        json!({
                            "type": "thinking",
                            "thinking": ".",
                            "signature": DEFAULT_THINKING_CLAUDE_SIGNATURE
                        }),
                    );
                }
            }
        }
    }

    // ── 3. Tools ──
    if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
        // Filter built-in tools for non-Anthropic providers
        if provider != "claude" && provider != "anthropic" {
            *tools = tools
                .drain(..)
                .filter(|tool| {
                    let t = tool.get("type").and_then(Value::as_str).unwrap_or("");
                    t.is_empty() || t == "function"
                })
                .map(|tool| {
                    // Fold `function.{name,description,parameters}` → top-level Claude shape
                    if let Some(func) = tool.get("function") {
                        let name = func
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let description = func
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let input_schema = func
                            .get("parameters")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                        return json!({
                            "name": name,
                            "description": description,
                            "input_schema": input_schema
                        });
                    }
                    // Remove `type` field from native Claude tools
                    let mut t = tool;
                    if let Some(t_obj) = t.as_object_mut() {
                        t_obj.remove("type");
                    }
                    t
                })
                .collect();
        }

        // Rebuild tools with cache_control on the last cacheable one.
        // Skip tools with `defer_loading: true` — Anthropic rejects cache_control
        // on deferred tools (#3567). Mirrors lastCacheableToolIndex in claude.js:19-25.
        let cacheable_idx = last_cacheable_tool_index(tools);
        let mut rebuilt: Vec<Value> = Vec::with_capacity(tools.len());
        for (i, tool) in tools.drain(..).enumerate() {
            let mut t = tool;
            if let Some(t_obj) = t.as_object_mut() {
                t_obj.remove("cache_control");
                if Some(i) == cacheable_idx {
                    t_obj.insert(
                        "cache_control".to_string(),
                        json!({"type": "ephemeral", "ttl": "1h"}),
                    );
                }
            }
            rebuilt.push(t);
        }
        *tools = rebuilt;

        // Remove tools array and tool_choice if empty after filtering
        if tools.is_empty() {
            obj.remove("tools");
            obj.remove("tool_choice");
        }
    }

    // A tool loop's final tool results: cached now, so the next step reads
    // them (claude.js:736 `markFinalToolResults`, 4-marker budget inside).
    mark_final_tool_results(body);

    // ── 4. Cloaking for OAuth tokens ──
    if let Some(api_key) = api_key {
        if (provider == "claude"
            || provider == "anthropic"
            || provider.starts_with("anthropic-compatible"))
            && !api_key.is_empty()
        {
            // 9router claude.js:614 takes the session id from the session
            // MANAGER, per request: `sessionId || resolveSessionId({...})`.
            // It was never meant to come from the header cache — that was a
            // global, so the fake user_id carried whichever client called
            // last. `generateFakeUserID` falls back to a random uuid when
            // this is empty, so the derivation is best-effort by design.
            //
            // The headers/connectionId inputs 9router passes are not in scope
            // in this function's signature; the body-derived id is the part
            // that matters for per-request consistency, and threading the other
            // two is a wider change than this removal.
            // Seeded from the request body rather than from a global.
            //
            // 9router reads `resolveSessionId({headers: rawHeaders, body,
            // connectionId, scope: "claude"})` (claude.js:614), but
            // prepare_claude_request has no headers parameter and neither does
            // translate_request_with_strip, so the header half of that seed is
            // not reachable from here without widening two APIs. Hashing the
            // body is the reachable part of the same idea: per-request, so no
            // cross-client bleed, and stable for a repeated identical request.
            //
            // KNOWN LIMIT, stated rather than hidden: a real conversation's body
            // grows each turn, so this id changes per turn. 9router has the
            // same property whenever it cannot find a session id upstream of
            // this call — generateFakeUserID falls back to a fresh random uuid.
            // Threading rawHeaders in is the real fix and is filed separately.
            let session_id = crate::core::utils::session_manager::resolve_session_identity(
                client_headers,
                Some(body),
                connection_id,
                "claude",
            )
            .session_id;
            // apply_cloaking takes &Value, returns Value — we need to rebuild
            let cloned = body.clone();
            let cloaked = apply_cloaking(&cloned, api_key, Some(session_id.as_str()));
            *body = cloaked;
        }
    }
}

// ─── fixToolUseOrdering ──────────────────────────────────────────────

/// Fix tool_use / tool_result ordering for Claude API.
///
/// 1. Assistant message with tool_use: remove text blocks AFTER the first
///    tool_use (Claude doesn't allow text after tool_use).
/// 2. Merge consecutive same-role messages.
fn fix_tool_use_ordering(messages: Vec<Value>) -> Vec<Value> {
    if messages.is_empty() {
        return messages;
    }

    // Pass 1: Fix assistant messages — remove text after tool_use
    let mut fixed: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages {
        let role = msg
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let content = msg.get("content");
        let has_tool_use = content
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            })
            .unwrap_or(false);

        if role == "assistant" && has_tool_use {
            if let Some(Value::Array(arr)) = content {
                let mut new_content: Vec<Value> = Vec::new();
                let mut found_tool_use = false;
                for block in arr {
                    let t = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if t == "tool_use" {
                        found_tool_use = true;
                        new_content.push(block.clone());
                    } else if t == "thinking" || t == "redacted_thinking" {
                        new_content.push(block.clone());
                    } else if !found_tool_use {
                        // Keep text blocks BEFORE tool_use
                        new_content.push(block.clone());
                    }
                    // Skip text blocks AFTER tool_use
                }
                let mut m = msg.clone();
                if let Some(m_obj) = m.as_object_mut() {
                    m_obj.insert("content".to_string(), Value::Array(new_content));
                }
                fixed.push(m);
            } else {
                fixed.push(msg);
            }
        } else {
            fixed.push(msg);
        }
    }

    // Pass 2: Merge consecutive same-role messages
    let mut merged: Vec<Value> = Vec::with_capacity(fixed.len());
    for msg in fixed {
        let role = msg
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let last = merged.last_mut();
        if let Some(last) = last {
            let last_role = last.get("role").and_then(Value::as_str).unwrap_or("");
            if last_role == role {
                // Merge content arrays
                let last_content = last
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let msg_content = msg
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();

                let mut last_content = last_content;
                let mut msg_content = msg_content;

                // Put tool_result first, then other content
                let tool_results: Vec<Value> = last_content
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                    .cloned()
                    .chain(
                        msg_content
                            .iter()
                            .filter(|b| {
                                b.get("type").and_then(Value::as_str) == Some("tool_result")
                            })
                            .cloned(),
                    )
                    .collect();
                let other: Vec<Value> =
                    last_content
                        .into_iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) != Some("tool_result"))
                        .chain(msg_content.into_iter().filter(|b| {
                            b.get("type").and_then(Value::as_str) != Some("tool_result")
                        }))
                        .collect();

                let merged_content: Vec<Value> = tool_results.into_iter().chain(other).collect();
                if let Some(last_obj) = last.as_object_mut() {
                    last_obj.insert("content".to_string(), Value::Array(merged_content));
                }
                continue;
            }
        }
        // Ensure content is an array
        let content = msg
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| {
                if let Some(s) = msg.get("content").and_then(Value::as_str) {
                    vec![json!({"type": "text", "text": s})]
                } else {
                    Vec::new()
                }
            });
        let mut m = msg.clone();
        if let Some(m_obj) = m.as_object_mut() {
            m_obj.insert("content".to_string(), Value::Array(content));
        }
        merged.push(m);
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ─── normalize_claude_passthrough ──────────────────────────────

    #[test]
    fn passthrough_downgrades_adaptive_thinking_on_haiku() {
        let mut body = json!({
            "model": "claude-sonnet-haiku-4.7",
            "thinking": {"type": "adaptive"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        normalize_claude_passthrough(&mut body, "claude-sonnet-haiku-4.7");
        assert_eq!(
            body["thinking"]["type"], "enabled",
            "adaptive → enabled on Haiku"
        );
        assert_eq!(body["thinking"]["budget_tokens"], 10000);
    }

    #[test]
    fn passthrough_keeps_adaptive_thinking_on_haiku_5_plus() {
        // #5183: Haiku 5+ accepts ONLY adaptive — no downgrade, effort kept.
        for model in [
            "claude-haiku-5.5",
            "claude-haiku-5-5",
            "claude-haiku-5.5-20260101",
            "github/claude-haiku-5.5",
        ] {
            let mut body = json!({
                "model": model,
                "thinking": {"type": "adaptive"},
                "output_config": {"effort": "high"},
                "messages": [{"role": "user", "content": "hi"}]
            });
            normalize_claude_passthrough(&mut body, model);
            assert_eq!(
                body["thinking"]["type"], "adaptive",
                "adaptive kept on {model}"
            );
            assert_eq!(
                body["output_config"]["effort"], "high",
                "effort kept on {model}"
            );
        }
    }

    #[test]
    fn passthrough_downgrades_adaptive_thinking_on_haiku_below_5() {
        // Haiku <5 and unversioned ids keep the enabled/10000 downgrade.
        for model in [
            "claude-haiku-4-5",
            "claude-haiku-4-5-20251001",
            "claude-haiku-4.5",
            "claude-3-5-haiku",
            "claude-4.5-haiku",
            "claude-sonnet-haiku-4.7",
            "claude-haiku",
        ] {
            let mut body = json!({
                "model": model,
                "thinking": {"type": "adaptive"},
                "output_config": {"effort": "high"},
                "messages": [{"role": "user", "content": "hi"}]
            });
            normalize_claude_passthrough(&mut body, model);
            assert_eq!(
                body["thinking"]["type"], "enabled",
                "adaptive → enabled on {model}"
            );
            assert_eq!(body["thinking"]["budget_tokens"], 10000, "{model}");
            assert!(
                body.get("output_config").is_none()
                    || body["output_config"].get("effort").is_none(),
                "effort stripped on {model}"
            );
        }
    }

    #[test]
    fn passthrough_non_haiku_untouched_by_version_gate() {
        // Non-haiku models never hit the downgrade path.
        let mut body = json!({
            "model": "claude-opus-4.7",
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "low"},
            "messages": []
        });
        normalize_claude_passthrough(&mut body, "claude-opus-4.7");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "low");
    }

    #[test]
    fn passthrough_strips_effort_on_haiku() {
        let mut body = json!({
            "model": "claude-sonnet-haiku-4.7",
            "output_config": {"effort": "high", "other": "x"},
            "messages": []
        });
        normalize_claude_passthrough(&mut body, "claude-sonnet-haiku-4.7");
        // 9router parity: only remove effort, keep other fields
        assert!(
            body.get("output_config").is_some(),
            "output_config kept when other fields remain"
        );
        assert!(
            body["output_config"].get("effort").is_none(),
            "effort field removed"
        );
        assert_eq!(
            body["output_config"]["other"], "x",
            "other fields preserved"
        );

        // Remove output_config entirely when only effort was present
        let mut body2 = json!({
            "output_config": {"effort": "high"},
            "messages": []
        });
        normalize_claude_passthrough(&mut body2, "claude-sonnet-haiku");
        assert!(
            body2.get("output_config").is_none(),
            "output_config removed when only effort"
        );

        // Keep output_config when present but no effort field
        let mut body3 = json!({
            "output_config": {"other": "x"},
            "messages": []
        });
        normalize_claude_passthrough(&mut body3, "claude-sonnet-haiku");
        assert!(
            body3.get("output_config").is_some(),
            "output_config kept when no effort"
        );
    }

    #[test]
    fn passthrough_folds_system_message_into_prev_user_turn() {
        // 9router claude.js:230-258 folds mid-conversation system messages
        // into the neighbouring turn (prefix-cache stable), not body.system.
        // Array content avoids the step-3 string→block normalization.
        let mut body = json!({
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "system", "content": "reminder"},
                {"role": "user", "content": [{"type": "text", "text": "yo"}]}
            ]
        });
        normalize_claude_passthrough(&mut body, "claude-sonnet-4");
        assert!(body.get("system").is_none());
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        let blocks = msgs[0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "folded: {blocks:?}");
        assert_eq!(blocks[1]["text"], "reminder");
    }

    #[test]
    fn passthrough_drops_invalid_signature_thinking_blocks() {
        // JS step 5 (claude.js:260-290): thinking with a non-Claude signature
        // is dropped; with thinking enabled + tool_use a placeholder is added.
        let mut body = json!({
            "thinking": {"type": "enabled", "budget_tokens": 1000},
            "messages": [{
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "x", "signature": "bogus"},
                    {"type": "tool_use", "id": "toolu_1", "name": "f", "input": {}}
                ]
            }]
        });
        normalize_claude_passthrough(&mut body, "claude-sonnet-4");
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert!(
            content
                .iter()
                .all(|b| b.get("signature").and_then(Value::as_str) != Some("bogus")),
            "foreign signature dropped: {content:?}"
        );
        assert!(
            content.iter().any(|b| b["type"] == "thinking"),
            "placeholder thinking injected: {content:?}"
        );
    }

    #[test]
    fn anchor_claude_cache_pins_head_and_caps_at_four() {
        // anchorClaudeCache (claude.js:343-410): last system + last tool at
        // 1h; over-budget (>=4) trims instead of re-anchoring the tail.
        let mut body = json!({
            "system": [
                {"type": "text", "text": "a", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "b"}
            ],
            "tools": [{"name": "f", "cache_control": {"type": "ephemeral"}}],
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "r1", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "r2", "cache_control": {"type": "ephemeral"}}
                ]}
            ]
        });
        anchor_claude_cache(&mut body);
        assert_eq!(body["system"][1]["cache_control"]["ttl"], "1h");
        assert_eq!(body["tools"][0]["cache_control"]["ttl"], "1h");
        let total = count_cache_control_blocks(&body);
        assert!(total <= 4, "budget capped at 4, got {total}");
    }

    #[test]
    fn select_anthropic_beta_gates_heavy_flags() {
        let no_thinking = json!({});
        let base = crate::core::executor::select_anthropic_beta("claude-haiku-4-5", &no_thinking);
        assert!(base.contains("claude-code-20250219"));
        assert!(!base.contains("advanced-tool-use-2025-11-20"));
        let heavy = crate::core::executor::select_anthropic_beta("claude-sonnet-4-6", &no_thinking);
        assert!(heavy.contains("advanced-tool-use-2025-11-20"));
        assert!(heavy.contains("effort-2025-11-24"));
    }

    // ─── prepare_claude_request ────────────────────────────────────

    #[test]
    fn prepare_drops_output_config_for_minimax() {
        let mut body = json!({
            "output_config": {"effort": "high"},
            "messages": []
        });
        prepare_claude_request(&mut body, "minimax", None, None, None);
        assert!(body.get("output_config").is_none(), "output_config dropped");
    }

    #[test]
    fn prepare_clamps_max_tokens() {
        let mut body = json!({
            "max_tokens": 999999,
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);
    }

    #[test]
    fn claude_format_reconciles_budget_after_clamp() {
        let mut body = json!({
            "model": "claude-sonnet-4.6",
            "max_tokens": 128000,
            "thinking": {"type": "enabled", "budget_tokens": 128000},
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        // budget + 1024 capped at the sonnet ceiling (128000)
        assert_eq!(body["max_tokens"], 128000);
        // budget shrunk to max_tokens - 1024
        assert_eq!(body["thinking"]["budget_tokens"], 126976);
    }

    #[test]
    fn sonnet_5_5_disabled_thinking_becomes_between_tools() {
        // Bead openproxy-4d5h.45 / upstream claude.js:515 — Sonnet 5.5
        // rejects thinking.type "disabled"; substitute "between_tools" and
        // clamp effort above high.
        let mut body = json!({
            "model": "claude-sonnet-5.5",
            "max_tokens": 32000,
            "thinking": {"type": "disabled"},
            "output_config": {"effort": "xhigh"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "github", None, None, None);
        assert_eq!(body["thinking"]["type"], "between_tools");
        assert_eq!(body["output_config"]["effort"], "high");
    }

    #[test]
    fn opus_5_5_forced_tool_choice_downgrades_to_auto() {
        // Bead openproxy-4d5h.45 — Opus/Sonnet 5.5 400 on forced tool use.
        for model in ["claude-opus-5.5", "claude-sonnet-5-5"] {
            let mut body = json!({
                "model": model,
                "max_tokens": 32000,
                "tool_choice": {"type": "any", "disable_parallel_tool_use": true},
                "messages": [{"role": "user", "content": "hi"}]
            });
            prepare_claude_request(&mut body, "github", None, None, None);
            assert_eq!(body["tool_choice"]["type"], "auto", "{model}");
            assert_eq!(
                body["tool_choice"]["disable_parallel_tool_use"],
                json!(true),
                "{model}"
            );
        }
        // Models without the flag keep forced tool choice untouched.
        let mut body = json!({
            "model": "claude-sonnet-4.5",
            "max_tokens": 32000,
            "tool_choice": {"type": "any"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "github", None, None, None);
        assert_eq!(body["tool_choice"]["type"], "any");
    }

    #[test]
    fn prepare_leaves_reasonable_max_tokens() {
        let mut body = json!({
            "max_tokens": 32000,
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        assert_eq!(body["max_tokens"], 32000);
    }

    #[test]
    fn prepare_adds_cache_control_to_last_system_block() {
        let mut body = json!({
            "system": [
                {"type": "text", "text": "block1"},
                {"type": "text", "text": "block2"}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let sys = body["system"].as_array().unwrap();
        assert!(
            sys[0].get("cache_control").is_none(),
            "first block no cache_control"
        );
        assert!(
            sys[1].get("cache_control").is_some(),
            "last block has cache_control"
        );
        assert_eq!(sys[1]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn prepare_filters_empty_messages_but_keeps_final_assistant() {
        let mut body = json!({
            "messages": [
                {"role": "user", "content": ""},
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": []}
            ]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2, "empty user removed, final assistant kept");
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
    }

    #[test]
    fn prepare_strips_cache_control_from_messages() {
        let mut body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "hi", "cache_control": {"type": "ephemeral"}}
                ]
            }]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        assert!(body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none());
    }

    #[test]
    fn prepare_adds_cache_control_to_last_non_thinking() {
        let mut body = json!({
            "thinking": {"type": "enabled", "budget_tokens": 1000},
            "messages": [
                {"role": "user", "content": "think hard"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "hmm"},
                    {"type": "text", "text": "answer"}
                ]}
            ]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let content = body["messages"][1]["content"].as_array().unwrap();
        // The non-thinking (text) block should have cache_control
        let text_block = content.iter().find(|b| b["type"] == "text").unwrap();
        assert!(
            text_block.get("cache_control").is_some(),
            "last text gets cache_control"
        );
    }

    #[test]
    fn prepare_filter_builtin_tools_for_non_claude() {
        let mut body = json!({
            "tools": [
                {"name": "web_search_20250305", "type": "built_in"},
                {"name": "my_custom_tool", "description": "x", "input_schema": {"type": "object"}}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "minimax", None, None, None);
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1, "built-in tool should be filtered");
        assert_eq!(tools[0]["name"], "my_custom_tool");
    }

    #[test]
    fn prepare_adds_tool_cache_control_to_last() {
        let mut body = json!({
            "tools": [
                {"name": "a", "description": "x", "input_schema": {"type": "object"}},
                {"name": "b", "description": "y", "input_schema": {"type": "object"}}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let tools = body["tools"].as_array().unwrap();
        assert!(tools[0].get("cache_control").is_none());
        assert!(tools[1].get("cache_control").is_some());
    }

    #[test]
    fn prepare_removes_tools_when_empty() {
        let mut body = json!({
            "tools": [],
            "tool_choice": {"type": "auto"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "minimax", None, None, None);
        assert!(body.get("tools").is_none(), "empty tools removed");
        assert!(body.get("tool_choice").is_none(), "tool_choice removed");
    }

    // ─── ensure_trailing_user_turn / detect_client_last_role ───────

    #[test]
    fn prepare_restores_trailing_user_after_empty_tail_dropped() {
        // Client ended on user, but the trailing user turn was empty and got
        // filtered — the previous assistant turn must not become last
        // (claude.js:311-319 + 588; newer Claude models 400 on that shape).
        let mut body = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
                {"role": "user", "content": ""}
            ]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(
            msgs.len(),
            3,
            "emptied user dropped, placeholder user appended"
        );
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(
            msgs[2]["content"][0]["text"], "Continue.",
            "placeholder user turn restored"
        );
    }

    #[test]
    fn prepare_preserves_explicit_trailing_assistant_prefill() {
        // An explicit trailing assistant turn IS intentional prefill — only
        // an assistant tail produced by cleanup gets a user turn appended.
        let mut body = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "text", "text": "partial"}]}
            ]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2, "prefill preserved, no user turn appended");
        assert_eq!(msgs[1]["role"], "assistant");
    }

    #[test]
    fn ensure_trailing_user_turn_is_noop_when_last_is_user() {
        let mut msgs = vec![
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "a"}),
            json!({"role": "user", "content": "next"}),
        ];
        ensure_trailing_user_turn(&mut msgs, Some("user"));
        assert_eq!(msgs.len(), 3);
    }

    #[test]
    fn detect_client_last_role_reads_messages_shape() {
        let body = json!({"messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "a"}
        ]});
        assert_eq!(detect_client_last_role(&body), Some("assistant"));
        let body = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(detect_client_last_role(&body), Some("user"));
    }

    #[test]
    fn detect_client_last_role_reads_contents_and_input_shapes() {
        // Gemini/Antigravity contents[]: role "model" is the assistant turn.
        let gemini = json!({"contents": [
            {"role": "user", "parts": [{"text": "hi"}]},
            {"role": "model", "parts": [{"text": "prefill"}]}
        ]});
        assert_eq!(detect_client_last_role(&gemini), Some("assistant"));

        // Responses/Codex input[]: role "assistant" is the prefill turn.
        let responses = json!({"input": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "prefill"}
        ]});
        assert_eq!(detect_client_last_role(&responses), Some("assistant"));

        // A tail with no role (e.g. function_call_output) is NOT prefill.
        let tool_tail = json!({"input": [
            {"role": "user", "content": "hi"},
            {"type": "function_call_output", "call_id": "c1", "output": "r"}
        ]});
        assert_eq!(detect_client_last_role(&tool_tail), None);

        // Non-assistant contents tail (user) is not prefill either.
        let user_tail = json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]});
        assert_eq!(detect_client_last_role(&user_tail), None);
    }

    #[test]
    fn contents_shaped_prefill_survives_ensure_trailing_user_turn() {
        // The prefill arrives via contents[] (Gemini shape); after translation
        // it is an assistant tail in messages[], and the detected client last
        // role must keep ensure_trailing_user_turn from appending a user turn.
        let source = json!({"contents": [
            {"role": "user", "parts": [{"text": "hi"}]},
            {"role": "model", "parts": [{"text": "prefill"}]}
        ]});
        let client_last_role = detect_client_last_role(&source);
        assert_eq!(client_last_role, Some("assistant"));

        let mut messages = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "prefill"}]}),
        ];
        ensure_trailing_user_turn(&mut messages, client_last_role);
        assert_eq!(messages.len(), 2, "contents[] prefill preserved");
        assert_eq!(messages[1]["role"], "assistant");
    }

    #[test]
    fn input_shaped_prefill_survives_ensure_trailing_user_turn() {
        // Same guarantee for the Responses input[] shape.
        let source = json!({"input": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "prefill"}
        ]});
        let client_last_role = detect_client_last_role(&source);
        let mut messages = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "prefill"}]}),
        ];
        ensure_trailing_user_turn(&mut messages, client_last_role);
        assert_eq!(messages.len(), 2, "input[] prefill preserved");
    }

    // ─── fixToolUseOrdering ────────────────────────────────────────

    #[test]
    fn remove_text_after_tool_use() {
        let msgs = vec![json!({"role": "assistant", "content": [
            {"type": "text", "text": "before"},
            {"type": "tool_use", "id": "tu1", "name": "x", "input": {}},
            {"type": "text", "text": "after tool use"}
        ]})];
        let result = fix_tool_use_ordering(msgs);
        let content = result[0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2, "text after tool_use removed");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "tool_use");
    }

    #[test]
    fn merge_consecutive_same_role() {
        let msgs = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "a"}]}),
            json!({"role": "user", "content": [{"type": "text", "text": "b"}]}),
        ];
        let result = fix_tool_use_ordering(msgs);
        assert_eq!(result.len(), 1, "consecutive users merged");
        let content = result[0]["content"].as_array().unwrap();
        // tool_results first, so both texts should be after tool_results
        assert_eq!(content.len(), 2);
    }

    #[test]
    fn merge_tool_result_first() {
        let msgs = vec![
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu1", "content": "result"},
                {"type": "text", "text": "follow-up"}
            ]}),
            json!({"role": "user", "content": [
                {"type": "text", "text": "more"}
            ]}),
        ];
        let result = fix_tool_use_ordering(msgs);
        assert_eq!(result.len(), 1);
        let content = result[0]["content"].as_array().unwrap();
        // tool_result should come before other content
        assert_eq!(content[0]["type"], "tool_result");
    }

    #[test]
    fn do_not_merge_different_roles() {
        let msgs = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "hello"}]}),
        ];
        let result = fix_tool_use_ordering(msgs);
        assert_eq!(result.len(), 2);
    }

    // ─── defer_loading cache breakpoint ─────────────────────────────

    #[test]
    fn last_cacheable_tool_index_skips_deferred() {
        let tools = vec![
            json!({"name": "a", "defer_loading": true}),
            json!({"name": "b"}),
            json!({"name": "c", "defer_loading": true}),
        ];
        assert_eq!(last_cacheable_tool_index(&tools), Some(1));
    }

    #[test]
    fn last_cacheable_tool_index_all_deferred() {
        let tools = vec![
            json!({"name": "a", "defer_loading": true}),
            json!({"name": "b", "defer_loading": true}),
        ];
        assert_eq!(last_cacheable_tool_index(&tools), None);
    }

    #[test]
    fn prepare_skips_deferred_tool_for_cache_control() {
        let mut body = json!({
            "tools": [
                {"name": "a", "description": "x", "input_schema": {"type": "object"}},
                {"name": "b", "description": "y", "input_schema": {"type": "object"}, "defer_loading": true}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let tools = body["tools"].as_array().unwrap();
        // tool "a" (index 0) is last cacheable → gets cache_control
        assert!(
            tools[0].get("cache_control").is_some(),
            "first tool gets cache_control"
        );
        // tool "b" (index 1) has defer_loading → no cache_control
        assert!(
            tools[1].get("cache_control").is_none(),
            "deferred tool skips cache_control"
        );
    }

    // ─── [1m] context marker ────────────────────────────────────────

    #[test]
    fn strip_model_context_marker_basic() {
        assert_eq!(
            strip_model_context_marker("claude-opus-5[1m]"),
            ("claude-opus-5".to_string(), Some("1m"))
        );
        assert_eq!(
            strip_model_context_marker("claude-opus-5[1M]"),
            ("claude-opus-5".to_string(), Some("1m"))
        );
        assert_eq!(
            strip_model_context_marker("claude-sonnet-4"),
            ("claude-sonnet-4".to_string(), None)
        );
    }

    // ─── server_tool_use foreign id drop ────────────────────────────

    #[test]
    fn is_valid_srvtoolu_id_valid() {
        assert!(is_valid_srvtoolu_id("srvtoolu_abc123"));
        assert!(is_valid_srvtoolu_id("srvtoolu_1"));
    }

    #[test]
    fn is_valid_srvtoolu_id_invalid() {
        assert!(!is_valid_srvtoolu_id("srvtoolu_"));
        assert!(!is_valid_srvtoolu_id("foreign_tool_xyz"));
        assert!(!is_valid_srvtoolu_id(""));
    }

    #[test]
    fn passthrough_drops_foreign_server_tool_use() {
        let mut body = json!({
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [
                    {"type": "server_tool_use", "id": "srvtoolu_valid1"},
                    {"type": "server_tool_use", "id": "foreign_xyz"}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "srvtoolu_valid1", "content": "ok"},
                    {"type": "tool_result", "tool_use_id": "foreign_xyz", "content": "orphaned"}
                ]}
            ]
        });
        normalize_claude_passthrough(&mut body, "claude-sonnet-4");
        let assistant = &body["messages"][1];
        let content = assistant["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "foreign server_tool_use dropped");
        assert_eq!(content[0]["id"], "srvtoolu_valid1");

        let user = &body["messages"][2];
        let user_content = user["content"].as_array().unwrap();
        assert_eq!(user_content.len(), 1, "orphaned tool_result dropped");
        assert_eq!(user_content[0]["tool_use_id"], "srvtoolu_valid1");
    }

    // ─── has_valid_content IMAGE/DOCUMENT ────────────────────────────

    #[test]
    fn has_valid_content_image_block() {
        let msg = json!({"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "data": "abc"}}
        ]});
        assert!(
            has_valid_content(&msg),
            "image block should be valid content"
        );
    }

    #[test]
    fn has_valid_content_document_block() {
        let msg = json!({"role": "user", "content": [
            {"type": "document", "source": {"type": "base64", "data": "abc"}, "media_type": "application/pdf"}
        ]});
        assert!(
            has_valid_content(&msg),
            "document block should be valid content"
        );
    }
}

#[cfg(test)]
mod no_global_identity_tests {
    use super::*;
    use serde_json::json;

    /// The cloaked `metadata.user_id` is a JSON string
    /// ({device_id, account_uuid, session_id}). Only `session_id` is the part
    /// the removed cache fed — device_id and account_uuid are derived inside
    /// `generate_fake_user_id` and are not touched by this change.
    fn session_id_of(body: &Value) -> String {
        let raw = body
            .pointer("/metadata/user_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| {
                v.get("session_id")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_default()
    }

    fn has_user_id(body: &Value) -> bool {
        body.pointer("/metadata/user_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    }

    fn claude_body(user: &str) -> Value {
        json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": user}],
        })
    }

    /// THE LEAK. `claude_header_cache` was a single process-wide
    /// `OnceLock<RwLock<Option<HashMap>>>`, written by whichever client last
    /// looked like Claude Code and replayed onto EVERY other client's request.
    /// 9router deleted it for exactly this reason in 13ed1456: "leaking one
    /// client's headers ... onto another client/account sharing the same
    /// server."
    ///
    /// The cloaked `user_id` embedded that shared session id, so client B's
    /// request carried client A's identity upstream. This asserts the two now
    /// differ, which is the property the global destroyed.
    ///
    /// Uses an OAuth-shaped key because `apply_cloaking` is a no-op otherwise,
    /// so a non-OAuth key would make this pass vacuously.
    #[test]
    fn two_clients_do_not_share_one_cloaked_identity() {
        let key = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut alice = claude_body("alice is asking about billing");
        let mut bob = claude_body("bob is asking about something else entirely");

        let mut a_hdrs = std::collections::HashMap::new();
        a_hdrs.insert(
            "x-claude-code-session-id".to_string(),
            "session-alice".to_string(),
        );
        let mut b_hdrs = std::collections::HashMap::new();
        b_hdrs.insert(
            "x-claude-code-session-id".to_string(),
            "session-bob".to_string(),
        );
        prepare_claude_request(
            &mut alice,
            "claude",
            Some(key),
            Some(&a_hdrs),
            Some("conn-a"),
        );
        prepare_claude_request(&mut bob, "claude", Some(key), Some(&b_hdrs), Some("conn-b"));

        let a = session_id_of(&alice);
        let b = session_id_of(&bob);
        assert!(has_user_id(&alice), "cloaking must have applied: {alice}");
        assert!(has_user_id(&bob), "cloaking must have applied: {bob}");
        assert!(!a.is_empty(), "session id must be present: {alice}");
        assert_ne!(
            a, b,
            "two clients shared one cloaked identity — the global cache is back"
        );
    }

    /// The session id is derived PER REQUEST, so the same body cloaked twice is
    /// stable (9router: `sessionId || resolveSessionId({headers, body, ...})`).
    /// Non-determinism here would be a different bug — a fingerprint that
    /// changes every turn — so it is pinned in the other direction.
    #[test]
    fn the_same_request_cloaks_to_the_same_identity() {
        let key = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut first = claude_body("same question");
        let mut second = claude_body("same question");
        prepare_claude_request(&mut first, "claude", Some(key), None, Some("conn-1"));
        prepare_claude_request(&mut second, "claude", Some(key), None, Some("conn-1"));
        // Only the session_id is asserted stable. device_id/account_uuid are
        // generated upstream of this change and are out of scope here; pinning
        // them would be asserting behaviour this commit does not own.
        assert_eq!(session_id_of(&first), session_id_of(&second));
    }

    /// A non-OAuth key must not be cloaked at all — the guard that would
    /// otherwise make the test above pass for the wrong reason.
    #[test]
    fn a_non_oauth_key_is_not_cloaked() {
        let mut body = claude_body("plain apikey user");
        prepare_claude_request(&mut body, "claude", Some("sk-ant-api03-plain"), None, None);
        assert!(
            body.pointer("/metadata/user_id").is_none(),
            "a non-OAuth key must pass through untouched: {body}"
        );
    }

    /// THE MISSING HALF, now covered. The body-hash seed was a stopgap for
    /// exactly this: the real input is the caller's own session header, which
    /// is what 9router reads (claude.js:614). Same body, different client
    /// session header, different cloaked identity — the per-request property
    /// the body hash could NOT provide, because the body was identical.
    #[test]
    fn the_callers_session_header_drives_the_cloaked_identity() {
        let key = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut a = claude_body("identical conversation body");
        let mut b = claude_body("identical conversation body");
        let mut ha = std::collections::HashMap::new();
        ha.insert("x-claude-code-session-id".to_string(), "sess-A".to_string());
        let mut hb = std::collections::HashMap::new();
        hb.insert("x-claude-code-session-id".to_string(), "sess-B".to_string());

        prepare_claude_request(&mut a, "claude", Some(key), Some(&ha), Some("conn"));
        prepare_claude_request(&mut b, "claude", Some(key), Some(&hb), Some("conn"));

        assert_ne!(
            session_id_of(&a),
            session_id_of(&b),
            "identical bodies under different client sessions must not cloak identically"
        );
    }

    /// And the same client's session is stable across turns, which is the
    /// fingerprint-consistency property 9router's comment calls out: the
    /// session_id inside user_id must line up with the outgoing header.
    #[test]
    fn one_clients_session_is_stable_across_differing_bodies() {
        let key = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut h = std::collections::HashMap::new();
        h.insert(
            "x-claude-code-session-id".to_string(),
            "sess-stable".to_string(),
        );
        let mut turn1 = claude_body("turn one");
        let mut turn2 = claude_body("turn one, and then some more");
        prepare_claude_request(&mut turn1, "claude", Some(key), Some(&h), Some("conn"));
        prepare_claude_request(&mut turn2, "claude", Some(key), Some(&h), Some("conn"));
        assert_eq!(
            session_id_of(&turn1),
            session_id_of(&turn2),
            "a growing conversation must keep one session id"
        );
    }

    // ─── container_upload user turn (bead .21) ─────────────────────

    #[test]
    fn user_turn_with_only_container_upload_survives() {
        // claude.js hasValidContent CONTENTFUL_BLOCKS (#4316): a user turn
        // whose only block is a container_upload file reference is valid
        // input and must not be dropped as empty.
        let mut body = json!({
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
                {"role": "user", "content": [
                    {"type": "container_upload", "file_id": "file_123"}
                ]}
            ]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(
            msgs.len(),
            3,
            "container_upload turn must be kept: {msgs:?}"
        );
        assert_eq!(msgs[2]["content"][0]["type"], "container_upload");
    }

    #[test]
    fn whitespace_only_user_turn_still_dropped() {
        let mut body = json!({
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
                {"role": "user", "content": [{"type": "text", "text": "   "}]}
            ]
        });
        prepare_claude_request(&mut body, "claude", None, None, None);
        // The emptied user turn is dropped; ensureTrailingUserTurn then
        // restores a placeholder because the body would otherwise end on
        // the assistant turn.
        let msgs = body["messages"].as_array().unwrap();
        assert!(
            msgs.iter().all(|m| {
                m["content"]
                    .as_array()
                    .map(|c| !c.is_empty())
                    .unwrap_or(true)
            }),
            "no message may keep an empty content array: {msgs:?}"
        );
        assert_eq!(msgs.last().unwrap()["role"], "user");
    }

    // ─── final tool results breakpoint (bead .22) ───────────────────

    fn tool_loop_body() -> Value {
        json!({
            "system": [{"type": "text", "text": "sys"}],
            "tools": [{"name": "f", "description": "d", "input_schema": {"type": "object"}}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "go"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t1", "name": "f", "input": {}},
                    {"type": "text", "text": "calling"}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "done"}
                ]}
            ]
        })
    }

    #[test]
    fn anchor_claude_cache_marks_final_tool_results() {
        // claude.js markFinalToolResults: a trailing user turn of tool_result
        // blocks gets a 5m breakpoint when the 4-marker budget allows.
        let mut body = tool_loop_body();
        anchor_claude_cache(&mut body);
        let last = &body["messages"][2]["content"][0];
        assert_eq!(last["type"], "tool_result");
        assert_eq!(
            last["cache_control"]["type"], "ephemeral",
            "final tool results must carry the 5m breakpoint: {last}"
        );
        assert!(count_cache_control_blocks(&body) <= 4);
    }

    #[test]
    fn prepare_claude_request_marks_final_tool_results() {
        let mut body = tool_loop_body();
        prepare_claude_request(&mut body, "claude", None, None, None);
        let msgs = body["messages"].as_array().unwrap();
        let last = msgs.last().unwrap();
        assert_eq!(last["role"], "user");
        let marked = last["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["cache_control"]["type"] == "ephemeral");
        assert!(marked, "final tool results must be cached: {last}");
        assert!(count_cache_control_blocks(&body) <= 4);
    }

    #[test]
    fn final_tool_results_respects_marker_budget() {
        // Already at the 4-marker cap → no fifth breakpoint on the tail.
        let mut body = tool_loop_body();
        body["messages"][2]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
        // Push the count to the cap with client markers elsewhere.
        body["messages"][0]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
        body["messages"][1]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
        body["messages"][1]["content"][1]["cache_control"] = json!({"type": "ephemeral"});
        // 4 markers already (system+tool anchors make 2 more → over cap,
        // the guard trims; the point is the tail never gains a NEW one
        // beyond what the budget allows).
        anchor_claude_cache(&mut body);
        assert!(count_cache_control_blocks(&body) <= 4);
    }
}
