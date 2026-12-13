//! Simulation ("mock") engine — OpenProxy extra, no 9Router oracle
//! (`docs/uiux-spec/feature-matrix.md`: "Simulation/mock mode: not
//! present in this 9router snapshot (OpenProxy extra)";
//! `docs/behavioral-spec/08-differences/known-deviations.md` D-27:
//! engine kept off by default).
//!
//! Semantics are taken from the web consumers, the only contract:
//! - `web/src/components/providers/SimulationModeToggle.tsx` reads
//!   `GET /api/mock/status` -> `{simulationEnabled, forcedAll,
//!   providers: {<providerId>: {configured, effective, reason,
//!   simulationSupported}}}` and writes `PUT /api/providers/<id>
//!   {mode: "real"|"mock"}` ("Mock executes locally with no API key;
//!   Real forwards to the provider"; mode-only writes need no
//!   connection row). Banner reasons it renders: `OPENPROXY_DEV_MOCK`
//!   (env) and `settings-force` (settings).
//! - `web/src/components/providers/ProvidersPageClient.tsx` force-all
//!   writes `PATCH /api/settings {devMockAll: bool}` ("Force all
//!   supported providers to mock (dev only). Same as
//!   OPENPROXY_DEV_MOCK=1") and badges providers whose status entry
//!   has `effective === "mock"`.
//! - `web/src/shared/components/ModelSelectModal.tsx` badges by the
//!   same status map.
//!
//! Precedence (highest first): `OPENPROXY_DEV_MOCK` env force >
//! settings `devMockAll` force > per-provider configured mode >
//! default `real`. When nothing is forced/configured the effective
//! mode is `real` and callers must not change behavior at all.
//!
//! Simulated completions are deterministic for a given
//! (provider, model, messages) triple, never call an upstream, and
//! are unmistakably marked: `simulated: true` + a `simulation`
//! metadata object in the body, `[simulated]` in the content, a
//! `chatcmpl-sim-…` id, `system_fingerprint: "openproxy-simulation"`,
//! and the [`SIMULATED_HEADER`] response header (applied by the
//! server seam). Usage numbers are local estimates (chars/4), not
//! provider-reported counts.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

/// Settings key written by the providers page force-all checkbox
/// (`PATCH /api/settings {devMockAll}`).
pub const DEV_MOCK_ALL_KEY: &str = "devMockAll";
/// Settings key holding the per-provider configured modes:
/// `{<providerId>: "real"|"mock"}` (written by the mode-only
/// `PUT /api/providers/<id> {mode}` handler in the server crate).
pub const PROVIDER_MODES_KEY: &str = "providerModes";
/// Env var that forces every provider to mock (dev only).
pub const DEV_MOCK_ENV: &str = "OPENPROXY_DEV_MOCK";
/// Response header marking a simulated completion.
pub const SIMULATED_HEADER: &str = "x-openproxy-simulated";
/// Response header naming the provider that was simulated.
pub const SIMULATION_PROVIDER_HEADER: &str = "x-openproxy-simulation-provider";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Real,
    Mock,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Real => "real",
            Mode::Mock => "mock",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "real" => Some(Mode::Real),
            "mock" => Some(Mode::Mock),
            _ => None,
        }
    }
}

/// Why a provider's effective mode is what it is. The `reason`
/// strings are the web contract (`SimulationModeToggle` special-cases
/// `OPENPROXY_DEV_MOCK` and `settings-force`; `default` is its
/// fallback label).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Default,
    ProviderMode,
    SettingsForce,
    EnvForce,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Default => "default",
            Reason::ProviderMode => "provider-mode",
            Reason::SettingsForce => "settings-force",
            Reason::EnvForce => "OPENPROXY_DEV_MOCK",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectiveMode {
    pub configured: Mode,
    pub effective: Mode,
    pub reason: Reason,
}

impl EffectiveMode {
    pub fn is_mock(self) -> bool {
        self.effective == Mode::Mock
    }

    /// Status-map entry shape consumed by the web UI.
    pub fn to_json(self) -> Value {
        json!({
            "configured": self.configured.as_str(),
            "effective": self.effective.as_str(),
            "reason": self.reason.as_str(),
            "simulationSupported": true,
        })
    }
}

/// Truthiness for `OPENPROXY_DEV_MOCK`: `1/true/yes/on`
/// (case-insensitive, trimmed) force mock; everything else
/// (including unset, `0`, `false`) does not.
pub fn env_force_all_from(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// Read [`DEV_MOCK_ENV`] from the process environment.
pub fn env_force_all() -> bool {
    env_force_all_from(std::env::var(DEV_MOCK_ENV).ok().as_deref())
}

/// Simulation configuration resolved from the settings record plus
/// the env force flag. Pure: callers own IO (settings read, env).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimulationConfig {
    pub env_force: bool,
    pub settings_force: bool,
    pub provider_modes: BTreeMap<String, Mode>,
}

impl SimulationConfig {
    pub fn from_settings(settings: &Value, env_force: bool) -> Self {
        let settings_force = settings
            .get(DEV_MOCK_ALL_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut provider_modes = BTreeMap::new();
        if let Some(map) = settings.get(PROVIDER_MODES_KEY).and_then(Value::as_object) {
            for (provider, mode) in map {
                if let Some(mode) = mode.as_str().and_then(Mode::parse) {
                    provider_modes.insert(provider.clone(), mode);
                }
            }
        }
        Self {
            env_force,
            settings_force,
            provider_modes,
        }
    }

    /// Force-all is on (env or settings) — the `forcedAll` status
    /// field the providers page banner/checkbox renders.
    pub fn forced_all(&self) -> bool {
        self.env_force || self.settings_force
    }

    pub fn configured(&self, provider: &str) -> Mode {
        self.provider_modes
            .get(provider)
            .copied()
            .unwrap_or(Mode::Real)
    }

    pub fn effective(&self, provider: &str) -> EffectiveMode {
        let configured = self.configured(provider);
        if self.env_force {
            EffectiveMode {
                configured,
                effective: Mode::Mock,
                reason: Reason::EnvForce,
            }
        } else if self.settings_force {
            EffectiveMode {
                configured,
                effective: Mode::Mock,
                reason: Reason::SettingsForce,
            }
        } else if self.provider_modes.contains_key(provider) {
            EffectiveMode {
                configured,
                effective: configured,
                reason: Reason::ProviderMode,
            }
        } else {
            EffectiveMode {
                configured,
                effective: Mode::Real,
                reason: Reason::Default,
            }
        }
    }

    pub fn is_mock(&self, provider: &str) -> bool {
        self.effective(provider).is_mock()
    }
}

/// Build the `GET /api/mock/status` body for a provider universe of
/// `(id, alias)` pairs. Entries are keyed by provider id (what
/// `SimulationModeToggle`/`ProvidersPageClient` look up); a distinct
/// alias that does not collide with another provider's id also gets
/// an entry so alias-keyed consumers badge correctly. Configured
/// providers outside the universe are included too, so a mode set
/// for a custom/removed provider is never silently invisible.
///
/// `simulationEnabled: true` means the engine is compiled in (this
/// module) — the web UI hides the toggles when it is false.
pub fn status_json(universe: &[(String, String)], config: &SimulationConfig) -> Value {
    let ids: std::collections::BTreeSet<&str> =
        universe.iter().map(|(id, _)| id.as_str()).collect();
    let mut providers = Map::new();
    for (id, alias) in universe {
        let entry = config.effective(id).to_json();
        providers.insert(id.clone(), entry.clone());
        if alias != id && !ids.contains(alias.as_str()) {
            providers.insert(alias.clone(), entry);
        }
    }
    for provider in config.provider_modes.keys() {
        providers
            .entry(provider.clone())
            .or_insert_with(|| config.effective(provider).to_json());
    }
    json!({
        "simulationEnabled": true,
        "forcedAll": config.forced_all(),
        "providers": Value::Object(providers),
    })
}

/// Headers the server seam must attach to a simulated response.
pub fn simulated_headers(provider: &str) -> [(&'static str, String); 2] {
    [
        (SIMULATED_HEADER, "true".to_string()),
        (SIMULATION_PROVIDER_HEADER, provider.to_string()),
    ]
}

// ---------------------------------------------------------------------
// Deterministic simulated completions (OpenAI chat-completions shape)
// ---------------------------------------------------------------------

fn estimate_tokens(text: &str) -> u64 {
    // chars/4 heuristic, at least 1 for non-empty text.
    let chars = text.chars().count() as u64;
    if chars == 0 { 0 } else { (chars / 4).max(1) }
}

/// Plain text of one message `content` (string, or parts array with
/// `text` fields; non-text parts contribute nothing).
fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Last user message text in an OpenAI `messages` array, if any.
pub fn last_user_text(messages: &Value) -> Option<String> {
    messages.as_array()?.iter().rev().find_map(|m| {
        if m.get("role").and_then(Value::as_str) == Some("user") {
            let text = content_text(m.get("content"));
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        } else {
            None
        }
    })
}

fn prompt_text(messages: &Value) -> String {
    match messages.as_array() {
        Some(list) => list
            .iter()
            .map(|m| content_text(m.get("content")))
            .collect::<Vec<_>>()
            .join("\n"),
        None => String::new(),
    }
}

/// Deterministic completion id: same provider/model/messages always
/// produce the same id (no randomness, no clock).
fn simulated_id(provider: &str, model: &str, messages: &Value) -> String {
    simulated_id_with_prefix("chatcmpl-sim-", provider, model, messages)
}

fn simulated_id_with_prefix(prefix: &str, provider: &str, model: &str, messages: &Value) -> String {
    let mut hasher = Sha1::new();
    hasher.update(provider.as_bytes());
    hasher.update(b"\0");
    hasher.update(model.as_bytes());
    hasher.update(b"\0");
    hasher.update(
        serde_json::to_string(messages)
            .unwrap_or_default()
            .as_bytes(),
    );
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}

/// The simulated assistant text: clearly marked, echoes the last
/// user message (truncated) so a human can tell what was asked.
/// Tool calls are never fabricated — a tools request still gets a
/// plain text reply saying so.
pub fn simulated_content(provider: &str, model: &str, request: &Value) -> String {
    let messages = request.get("messages").cloned().unwrap_or(Value::Null);
    let echo = match last_user_text(&messages) {
        Some(text) => {
            let trimmed = text.trim();
            let excerpt: String = trimmed.chars().take(200).collect();
            let ellipsis = if trimmed.chars().count() > 200 {
                "…"
            } else {
                ""
            };
            format!(" You said: \"{excerpt}{ellipsis}\"")
        }
        None => String::new(),
    };
    let tools_note = if request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty())
    {
        " (Simulation mode does not emit tool calls.)"
    } else {
        ""
    };
    format!(
        "[simulated] Mock response from {provider}/{model} — generated locally by OpenProxy simulation mode, no upstream provider was called.{echo}{tools_note}"
    )
}

fn usage_json(prompt: &str, completion: &str) -> Value {
    let prompt_tokens = estimate_tokens(prompt);
    let completion_tokens = estimate_tokens(completion);
    json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens + completion_tokens,
    })
}

fn simulation_meta(provider: &str) -> Value {
    json!({
        "mode": "mock",
        "provider": provider,
        "upstreamCalled": false,
        "usageEstimated": true,
    })
}

/// Non-streaming simulated `chat.completion`. `model` is echoed as
/// given (the server seam passes the model part of the requested
/// `provider/model`). `created_unix` is supplied by the caller so
/// the core stays deterministic under test.
pub fn simulate_chat_completion(
    provider: &str,
    model: &str,
    request: &Value,
    created_unix: i64,
) -> Value {
    let messages = request.get("messages").cloned().unwrap_or(Value::Null);
    let content = simulated_content(provider, model, request);
    json!({
        "id": simulated_id(provider, model, &messages),
        "object": "chat.completion",
        "created": created_unix,
        "model": model,
        "system_fingerprint": "openproxy-simulation",
        "simulated": true,
        "simulation": simulation_meta(provider),
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content.clone()},
            "finish_reason": "stop",
        }],
        "usage": usage_json(&prompt_text(&messages), &content),
    })
}

/// Streaming simulated completion as an SSE body: role chunk,
/// content chunks (word-sized, deterministic), finish chunk
/// (with `usage` when `stream_options.include_usage` is set, per
/// OpenAI), then `[DONE]`. Every chunk carries `simulated: true`.
pub fn simulate_chat_sse(
    provider: &str,
    model: &str,
    request: &Value,
    created_unix: i64,
) -> String {
    let messages = request.get("messages").cloned().unwrap_or(Value::Null);
    let content = simulated_content(provider, model, request);
    let id = simulated_id(provider, model, &messages);
    let chunk = |delta: Value, finish_reason: Value| {
        json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created_unix,
            "model": model,
            "system_fingerprint": "openproxy-simulation",
            "simulated": true,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
        })
    };
    let mut out = String::new();
    let mut push = |v: &Value| {
        out.push_str("data: ");
        out.push_str(&serde_json::to_string(v).unwrap_or_default());
        out.push_str("\n\n");
    };
    push(&chunk(
        json!({"role": "assistant", "content": ""}),
        Value::Null,
    ));
    for piece in word_pieces(&content) {
        push(&chunk(json!({"content": piece}), Value::Null));
    }
    let mut finish = chunk(json!({}), json!("stop"));
    if request
        .get("stream_options")
        .and_then(|o| o.get("include_usage"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        finish["usage"] = usage_json(&prompt_text(&messages), &content);
    }
    push(&finish);
    out.push_str("data: [DONE]\n\n");
    out
}

/// Word-sized pieces that reassemble to the exact content.
fn word_pieces(content: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let split = match rest.char_indices().skip(1).find(|(_, c)| *c == ' ') {
            Some((i, _)) => i + 1, // include the space in this piece
            None => rest.len(),
        };
        let (piece, tail) = rest.split_at(split.min(rest.len()));
        pieces.push(piece.to_string());
        rest = tail;
    }
    pieces
}

// ---------------------------------------------------------------------
// Deterministic simulated Anthropic Messages shape (/v1/messages)
// ---------------------------------------------------------------------

/// Prompt text of an Anthropic Messages request: `system` (string or
/// text blocks) plus every message's text content.
fn anthropic_prompt_text(request: &Value) -> String {
    let mut parts = Vec::new();
    let system = content_text(request.get("system"));
    if !system.is_empty() {
        parts.push(system);
    }
    let messages = request.get("messages").cloned().unwrap_or(Value::Null);
    let prompt = prompt_text(&messages);
    if !prompt.is_empty() {
        parts.push(prompt);
    }
    parts.join("\n")
}

/// Non-streaming simulated Anthropic `message`. Marked like chat:
/// `simulated: true` + `simulation` metadata + `[simulated]` text +
/// `msg_sim-…` id (server seam adds the simulated headers).
pub fn simulate_anthropic_message(
    provider: &str,
    model: &str,
    request: &Value,
    _created_unix: i64,
) -> Value {
    let messages = request.get("messages").cloned().unwrap_or(Value::Null);
    let content = simulated_content(provider, model, request);
    json!({
        "id": simulated_id_with_prefix("msg_sim-", provider, model, &messages),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": content.clone()}],
        "stop_reason": "end_turn",
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": estimate_tokens(&anthropic_prompt_text(request)),
            "output_tokens": estimate_tokens(&content),
        },
        "simulated": true,
        "simulation": simulation_meta(provider),
    })
}

/// Streaming simulated Anthropic message as an SSE body:
/// `message_start`, `content_block_start`, word-sized
/// `content_block_delta` (`text_delta`), `content_block_stop`,
/// `message_delta` (`end_turn` + output usage), `message_stop`.
/// Every event data object carries `simulated: true`.
pub fn simulate_anthropic_message_sse(
    provider: &str,
    model: &str,
    request: &Value,
    created_unix: i64,
) -> String {
    let message = simulate_anthropic_message(provider, model, request, created_unix);
    let content = message["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mut start_message = message.clone();
    start_message["content"] = json!([]);
    start_message["stop_reason"] = Value::Null;
    start_message["usage"]["output_tokens"] = json!(1);
    let mut out = String::new();
    let mut push = |event: &str, mut data: Value| {
        data["simulated"] = json!(true);
        out.push_str(&format!(
            "event: {event}\ndata: {}\n\n",
            serde_json::to_string(&data).unwrap_or_default()
        ));
    };
    push(
        "message_start",
        json!({"type": "message_start", "message": start_message}),
    );
    push(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""},
        }),
    );
    for piece in word_pieces(&content) {
        push(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": piece},
            }),
        );
    }
    push(
        "content_block_stop",
        json!({"type": "content_block_stop", "index": 0}),
    );
    push(
        "message_delta",
        json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": Value::Null},
            "usage": {"output_tokens": message["usage"]["output_tokens"]},
        }),
    );
    push("message_stop", json!({"type": "message_stop"}));
    out
}

// ---------------------------------------------------------------------
// Deterministic simulated OpenAI Responses shape (/v1/responses)
// ---------------------------------------------------------------------

/// Text of one Responses `input` item content (string, or parts with
/// `text` — `input_text`/`output_text`/`text` all carry it there).
fn responses_item_text(item: &Value) -> String {
    match item.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => item
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

/// (prompt text, last user text) of a Responses request: `input` is
/// a string or an item array; `instructions` counts as prompt.
fn responses_prompt(request: &Value) -> (String, Option<String>) {
    let mut parts = Vec::new();
    if let Some(instructions) = request.get("instructions").and_then(Value::as_str)
        && !instructions.is_empty()
    {
        parts.push(instructions.to_string());
    }
    let mut last_user: Option<String> = None;
    match request.get("input") {
        Some(Value::String(s)) => {
            if !s.trim().is_empty() {
                last_user = Some(s.clone());
            }
            parts.push(s.clone());
        }
        Some(Value::Array(items)) => {
            for item in items {
                let text = responses_item_text(item);
                if text.is_empty() {
                    continue;
                }
                // Bare message items default to the user role.
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                if role == "user" {
                    last_user = Some(text.clone());
                }
                parts.push(text);
            }
        }
        _ => {}
    }
    (parts.join("\n"), last_user)
}

fn responses_content(provider: &str, model: &str, request: &Value) -> String {
    let (_, last_user) = responses_prompt(request);
    // Reuse the chat content builder (echo + tools note) over a
    // synthetic one-message request.
    let synthetic = json!({
        "messages": [{"role": "user", "content": last_user.unwrap_or_default()}],
        "tools": request.get("tools").cloned().unwrap_or(Value::Null),
    });
    simulated_content(provider, model, &synthetic)
}

/// Non-streaming simulated Responses object. Marked like chat:
/// `simulated: true` + `simulation` metadata + `[simulated]` text +
/// `resp_sim-…` id (server seam adds the simulated headers).
pub fn simulate_responses_object(
    provider: &str,
    model: &str,
    request: &Value,
    created_unix: i64,
) -> Value {
    let input = request.get("input").cloned().unwrap_or(Value::Null);
    let content = responses_content(provider, model, request);
    let (prompt, _) = responses_prompt(request);
    let input_tokens = estimate_tokens(&prompt);
    let output_tokens = estimate_tokens(&content);
    json!({
        "id": simulated_id_with_prefix("resp_sim-", provider, model, &input),
        "object": "response",
        "created_at": created_unix,
        "status": "completed",
        "error": Value::Null,
        "incomplete_details": Value::Null,
        "instructions": request.get("instructions").cloned().unwrap_or(Value::Null),
        "model": model,
        "output": [{
            "type": "message",
            "id": simulated_id_with_prefix("msg_sim-", provider, model, &input),
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": content.clone(),
                "annotations": [],
            }],
        }],
        "output_text": content,
        "parallel_tool_calls": true,
        "tool_choice": "auto",
        "tools": [],
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": output_tokens,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": input_tokens + output_tokens,
        },
        "metadata": {},
        "simulated": true,
        "simulation": simulation_meta(provider),
    })
}

/// Streaming simulated Responses object as an SSE body, in the
/// canonical event order: `response.created`, `response.in_progress`,
/// `response.output_item.added`, `response.content_part.added`,
/// word-sized `response.output_text.delta`,
/// `response.output_text.done`, `response.content_part.done`,
/// `response.output_item.done`, `response.completed`. Every event
/// carries `sequence_number` and `simulated: true`; deltas
/// reassemble to the completed object's `output_text`.
pub fn simulate_responses_sse(
    provider: &str,
    model: &str,
    request: &Value,
    created_unix: i64,
) -> String {
    let completed = simulate_responses_object(provider, model, request, created_unix);
    let content = completed["output_text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let item = completed["output"][0].clone();
    let part = item["content"][0].clone();
    let mut in_progress = completed.clone();
    in_progress["status"] = json!("in_progress");
    in_progress["output"] = json!([]);
    in_progress["output_text"] = json!("");
    in_progress["usage"] = Value::Null;

    let mut out = String::new();
    let mut seq = 0u64;
    let mut push = |event: &str, mut data: Value| {
        data["type"] = json!(event);
        data["sequence_number"] = json!(seq);
        seq += 1;
        data["simulated"] = json!(true);
        out.push_str(&format!(
            "event: {event}\ndata: {}\n\n",
            serde_json::to_string(&data).unwrap_or_default()
        ));
    };
    push("response.created", json!({"response": in_progress.clone()}));
    push("response.in_progress", json!({"response": in_progress}));
    let mut added_item = item.clone();
    added_item["status"] = json!("in_progress");
    added_item["content"] = json!([]);
    push(
        "response.output_item.added",
        json!({"output_index": 0, "item": added_item}),
    );
    let mut added_part = part.clone();
    added_part["text"] = json!("");
    push(
        "response.content_part.added",
        json!({"item_id": item["id"], "output_index": 0, "content_index": 0, "part": added_part}),
    );
    for piece in word_pieces(&content) {
        push(
            "response.output_text.delta",
            json!({
                "item_id": item["id"],
                "output_index": 0,
                "content_index": 0,
                "delta": piece,
                "logprobs": [],
            }),
        );
    }
    push(
        "response.output_text.done",
        json!({
            "item_id": item["id"],
            "output_index": 0,
            "content_index": 0,
            "text": content,
            "logprobs": [],
        }),
    );
    push(
        "response.content_part.done",
        json!({"item_id": item["id"], "output_index": 0, "content_index": 0, "part": part}),
    );
    push(
        "response.output_item.done",
        json!({"output_index": 0, "item": item}),
    );
    push("response.completed", json!({"response": completed}));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(v: Value) -> SimulationConfig {
        SimulationConfig::from_settings(&v, false)
    }

    #[test]
    fn default_is_real_with_default_reason() {
        let cfg = settings(json!({}));
        let eff = cfg.effective("openai");
        assert_eq!(eff.configured, Mode::Real);
        assert_eq!(eff.effective, Mode::Real);
        assert_eq!(eff.reason, Reason::Default);
        assert!(!cfg.forced_all());
        assert!(!cfg.is_mock("openai"));
    }

    #[test]
    fn per_provider_mode_persisted_shape() {
        let cfg = settings(
            json!({"providerModes": {"claude": "mock", "openai": "real", "bad": "bogus"}}),
        );
        let eff = cfg.effective("claude");
        assert_eq!(eff.configured, Mode::Mock);
        assert_eq!(eff.effective, Mode::Mock);
        assert_eq!(eff.reason, Reason::ProviderMode);
        // Explicit real is still provider-mode, not default.
        assert_eq!(cfg.effective("openai").reason, Reason::ProviderMode);
        assert_eq!(cfg.effective("openai").effective, Mode::Real);
        // Invalid stored values are ignored, never mock.
        assert_eq!(cfg.effective("bad").effective, Mode::Real);
        assert!(!cfg.forced_all());
    }

    #[test]
    fn settings_force_overrides_configured_real() {
        let cfg = settings(json!({"devMockAll": true, "providerModes": {"openai": "real"}}));
        let eff = cfg.effective("openai");
        assert_eq!(eff.configured, Mode::Real);
        assert_eq!(eff.effective, Mode::Mock);
        assert_eq!(eff.reason, Reason::SettingsForce);
        assert_eq!(eff.reason.as_str(), "settings-force");
        assert!(cfg.forced_all());
        // Non-bool devMockAll does not force.
        assert!(!settings(json!({"devMockAll": "yes"})).forced_all());
    }

    #[test]
    fn env_force_wins_over_settings_and_configured() {
        let cfg = SimulationConfig::from_settings(
            &json!({"devMockAll": true, "providerModes": {"openai": "real"}}),
            true,
        );
        let eff = cfg.effective("openai");
        assert_eq!(eff.effective, Mode::Mock);
        assert_eq!(eff.reason.as_str(), "OPENPROXY_DEV_MOCK");
        assert!(cfg.forced_all());
    }

    #[test]
    fn env_truthiness() {
        for on in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(env_force_all_from(Some(on)), "{on}");
        }
        for off in ["", "0", "false", "no", "off", "2"] {
            assert!(!env_force_all_from(Some(off)), "{off}");
        }
        assert!(!env_force_all_from(None));
    }

    #[test]
    fn status_shape_matches_web_contract() {
        let universe = vec![
            ("openai".to_string(), "openai".to_string()),
            ("claude".to_string(), "cc".to_string()),
            ("glm".to_string(), "glm".to_string()),
            // Alias colliding with another id must not clobber it.
            ("glm-cn".to_string(), "glm".to_string()),
        ];
        let cfg = settings(json!({"providerModes": {"claude": "mock", "custom-x": "mock"}}));
        let status = status_json(&universe, &cfg);
        assert_eq!(status["simulationEnabled"], json!(true));
        assert_eq!(status["forcedAll"], json!(false));
        let providers = status["providers"].as_object().unwrap();
        assert_eq!(providers["openai"]["configured"], json!("real"));
        assert_eq!(providers["openai"]["effective"], json!("real"));
        assert_eq!(providers["openai"]["reason"], json!("default"));
        assert_eq!(providers["openai"]["simulationSupported"], json!(true));
        assert_eq!(providers["claude"]["effective"], json!("mock"));
        // Alias entry mirrors the id entry.
        assert_eq!(providers["cc"], providers["claude"]);
        // Colliding alias did not overwrite glm's own entry.
        assert_eq!(providers["glm"]["effective"], json!("real"));
        // Configured provider outside the universe is still reported.
        assert_eq!(providers["custom-x"]["effective"], json!("mock"));
    }

    fn request() -> Value {
        json!({
            "model": "openai/gpt-4o",
            "messages": [
                {"role": "system", "content": "be terse"},
                {"role": "user", "content": "hello simulation"},
            ],
        })
    }

    #[test]
    fn completion_is_marked_deterministic_and_echoes() {
        let a = simulate_chat_completion("openai", "gpt-4o", &request(), 1_700_000_000);
        let b = simulate_chat_completion("openai", "gpt-4o", &request(), 1_700_000_000);
        assert_eq!(a, b);
        assert_eq!(a["object"], json!("chat.completion"));
        assert_eq!(a["model"], json!("gpt-4o"));
        assert_eq!(a["created"], json!(1_700_000_000));
        assert_eq!(a["simulated"], json!(true));
        assert_eq!(a["simulation"]["upstreamCalled"], json!(false));
        assert_eq!(a["simulation"]["provider"], json!("openai"));
        assert!(a["id"].as_str().unwrap().starts_with("chatcmpl-sim-"));
        let content = a["choices"][0]["message"]["content"].as_str().unwrap();
        assert!(content.starts_with("[simulated]"), "{content}");
        assert!(content.contains("hello simulation"), "{content}");
        assert_eq!(a["choices"][0]["finish_reason"], json!("stop"));
        let usage = &a["usage"];
        assert!(usage["prompt_tokens"].as_u64().unwrap() > 0);
        assert_eq!(
            usage["total_tokens"].as_u64().unwrap(),
            usage["prompt_tokens"].as_u64().unwrap() + usage["completion_tokens"].as_u64().unwrap()
        );
        // Different input -> different id.
        let other = simulate_chat_completion(
            "openai",
            "gpt-4o",
            &json!({"messages": [{"role": "user", "content": "different"}]}),
            1_700_000_000,
        );
        assert_ne!(a["id"], other["id"]);
    }

    #[test]
    fn completion_handles_parts_no_user_and_tools() {
        let parts = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "part one "},
            {"type": "image_url", "image_url": {"url": "x"}},
            {"type": "text", "text": "part two"},
        ]}]});
        let c = simulate_chat_completion("claude", "sonnet", &parts, 0);
        let content = c["choices"][0]["message"]["content"].as_str().unwrap();
        assert!(content.contains("part one part two"), "{content}");

        let empty = simulate_chat_completion("claude", "sonnet", &json!({"messages": []}), 0);
        assert_eq!(empty["usage"]["prompt_tokens"], json!(0));
        assert!(
            empty["choices"][0]["message"]["content"]
                .as_str()
                .unwrap()
                .starts_with("[simulated]")
        );

        let tools = json!({
            "messages": [{"role": "user", "content": "call it"}],
            "tools": [{"type": "function", "function": {"name": "f"}}],
        });
        let c = simulate_chat_completion("openai", "gpt-4o", &tools, 0);
        assert!(c["choices"][0]["message"].get("tool_calls").is_none());
        assert!(
            c["choices"][0]["message"]["content"]
                .as_str()
                .unwrap()
                .contains("does not emit tool calls")
        );
    }

    #[test]
    fn sse_reassembles_to_completion_content() {
        let mut req = request();
        req["stream"] = json!(true);
        req["stream_options"] = json!({"include_usage": true});
        let sse = simulate_chat_sse("openai", "gpt-4o", &req, 1_700_000_000);
        assert!(sse.ends_with("data: [DONE]\n\n"));
        let mut text = String::new();
        let mut saw_finish = false;
        let mut saw_usage = false;
        for line in sse.lines().filter(|l| l.starts_with("data: {")) {
            let chunk: Value = serde_json::from_str(&line["data: ".len()..]).unwrap();
            assert_eq!(chunk["object"], json!("chat.completion.chunk"));
            assert_eq!(chunk["simulated"], json!(true));
            assert_eq!(chunk["model"], json!("gpt-4o"));
            let choice = &chunk["choices"][0];
            if let Some(piece) = choice["delta"]["content"].as_str() {
                text.push_str(piece);
            }
            if choice["finish_reason"] == json!("stop") {
                saw_finish = true;
                saw_usage = chunk.get("usage").is_some();
            }
        }
        assert!(saw_finish && saw_usage);
        let completion = simulate_chat_completion("openai", "gpt-4o", &req, 1_700_000_000);
        assert_eq!(
            text,
            completion["choices"][0]["message"]["content"]
                .as_str()
                .unwrap()
        );
        // Without include_usage the finish chunk carries no usage.
        let plain = simulate_chat_sse("openai", "gpt-4o", &request(), 0);
        assert!(!plain.contains("\"usage\""));
    }

    fn sse_events(sse: &str) -> Vec<(String, Value)> {
        sse.split("\n\n")
            .filter(|b| !b.trim().is_empty())
            .map(|block| {
                let mut event = String::new();
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(e) = line.strip_prefix("event: ") {
                        event = e.to_string();
                    }
                    if let Some(d) = line.strip_prefix("data: ") {
                        data = d.to_string();
                    }
                }
                (event, serde_json::from_str(&data).unwrap())
            })
            .collect()
    }

    #[test]
    fn anthropic_message_shape_marked_and_echoes() {
        let req = json!({
            "model": "claude/sonnet",
            "system": [{"type": "text", "text": "be terse"}],
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "hello messages"},
            ]}],
            "max_tokens": 128,
        });
        let a = simulate_anthropic_message("claude", "sonnet", &req, 1_700_000_000);
        let b = simulate_anthropic_message("claude", "sonnet", &req, 1_700_000_000);
        assert_eq!(a, b);
        assert!(a["id"].as_str().unwrap().starts_with("msg_sim-"));
        assert_eq!(a["type"], json!("message"));
        assert_eq!(a["role"], json!("assistant"));
        assert_eq!(a["model"], json!("sonnet"));
        assert_eq!(a["stop_reason"], json!("end_turn"));
        assert_eq!(a["stop_sequence"], Value::Null);
        assert_eq!(a["simulated"], json!(true));
        assert_eq!(a["simulation"]["upstreamCalled"], json!(false));
        let text = a["content"][0]["text"].as_str().unwrap();
        assert_eq!(a["content"][0]["type"], json!("text"));
        assert!(text.starts_with("[simulated]"), "{text}");
        assert!(text.contains("hello messages"), "{text}");
        assert!(a["usage"]["input_tokens"].as_u64().unwrap() > 0);
        assert!(a["usage"]["output_tokens"].as_u64().unwrap() > 0);
    }

    #[test]
    fn anthropic_sse_event_order_and_reassembly() {
        let req = json!({"messages": [{"role": "user", "content": "stream please"}]});
        let sse = simulate_anthropic_message_sse("claude", "sonnet", &req, 0);
        let events = sse_events(&sse);
        let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names.first(), Some(&"message_start"));
        assert_eq!(names.get(1), Some(&"content_block_start"));
        assert_eq!(names.last(), Some(&"message_stop"));
        assert_eq!(names[names.len() - 2], "message_delta");
        assert_eq!(names[names.len() - 3], "content_block_stop");
        let mut text = String::new();
        for (name, data) in &events {
            assert_eq!(data["type"], json!(name));
            assert_eq!(data["simulated"], json!(true));
            if name == "content_block_delta" {
                assert_eq!(data["delta"]["type"], json!("text_delta"));
                text.push_str(data["delta"]["text"].as_str().unwrap());
            }
            if name == "message_delta" {
                assert_eq!(data["delta"]["stop_reason"], json!("end_turn"));
                assert!(data["usage"]["output_tokens"].as_u64().unwrap() > 0);
            }
        }
        let message = simulate_anthropic_message("claude", "sonnet", &req, 0);
        assert_eq!(text, message["content"][0]["text"].as_str().unwrap());
        assert_eq!(events[0].1["message"]["id"], message["id"]);
        assert_eq!(events[0].1["message"]["content"], json!([]));
    }

    #[test]
    fn responses_object_shape_marked_and_echoes() {
        for input in [
            json!("hello responses"),
            json!([{"role": "user", "content": [
                {"type": "input_text", "text": "hello responses"},
            ]}]),
        ] {
            let req = json!({"model": "openai/gpt-4o", "input": input, "instructions": "be terse"});
            let a = simulate_responses_object("openai", "gpt-4o", &req, 1_700_000_000);
            let b = simulate_responses_object("openai", "gpt-4o", &req, 1_700_000_000);
            assert_eq!(a, b);
            assert!(a["id"].as_str().unwrap().starts_with("resp_sim-"));
            assert_eq!(a["object"], json!("response"));
            assert_eq!(a["status"], json!("completed"));
            assert_eq!(a["created_at"], json!(1_700_000_000));
            assert_eq!(a["model"], json!("gpt-4o"));
            assert_eq!(a["simulated"], json!(true));
            assert_eq!(a["simulation"]["provider"], json!("openai"));
            let text = a["output_text"].as_str().unwrap();
            assert!(text.starts_with("[simulated]"), "{text}");
            assert!(text.contains("hello responses"), "{text}");
            assert_eq!(a["output"][0]["type"], json!("message"));
            assert_eq!(a["output"][0]["content"][0]["type"], json!("output_text"));
            assert_eq!(a["output"][0]["content"][0]["text"], a["output_text"]);
            let usage = &a["usage"];
            assert_eq!(
                usage["total_tokens"].as_u64().unwrap(),
                usage["input_tokens"].as_u64().unwrap() + usage["output_tokens"].as_u64().unwrap()
            );
        }
    }

    #[test]
    fn responses_sse_event_order_and_reassembly() {
        let req = json!({"input": "stream responses", "stream": true});
        let sse = simulate_responses_sse("openai", "gpt-4o", &req, 7);
        let events = sse_events(&sse);
        let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            &names[..4],
            [
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.content_part.added",
            ]
        );
        assert_eq!(
            &names[names.len() - 4..],
            [
                "response.output_text.done",
                "response.content_part.done",
                "response.output_item.done",
                "response.completed",
            ]
        );
        let mut text = String::new();
        for (i, (name, data)) in events.iter().enumerate() {
            assert_eq!(data["type"], json!(name));
            assert_eq!(data["sequence_number"], json!(i));
            assert_eq!(data["simulated"], json!(true));
            if name == "response.output_text.delta" {
                text.push_str(data["delta"].as_str().unwrap());
            }
        }
        let completed = simulate_responses_object("openai", "gpt-4o", &req, 7);
        assert_eq!(text, completed["output_text"].as_str().unwrap());
        let last = &events.last().unwrap().1;
        assert_eq!(last["response"], completed);
        assert_eq!(events[0].1["response"]["status"], json!("in_progress"));
        assert_eq!(events[0].1["response"]["id"], completed["id"]);
    }

    #[test]
    fn headers_mark_simulation() {
        let headers = simulated_headers("claude");
        assert_eq!(headers[0], (SIMULATED_HEADER, "true".to_string()));
        assert_eq!(
            headers[1],
            (SIMULATION_PROVIDER_HEADER, "claude".to_string())
        );
    }
}
