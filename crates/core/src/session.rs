#![forbid(unsafe_code)]

//! The Rust port of `open-sse/utils/sessionManager.js`.
//!
//! Antigravity/Codex-style session identity: client-supplied session ids,
//! assistant-text-hash sessions, per-connection generated ids, and
//! continuation ids. Module-level Maps (`runtimeSessionStore`,
//! `assistantSessionStore`, `continuationStore`) live in a process-wide
//! static with insertion-order FIFO caps; the 30-minute TTL sweeps are
//! replicated by a background thread (the JS `setInterval`).
//!
//! Nondeterministic outputs (`crypto.randomUUID`, `Date.now`) are reproducible
//! under `record`/`diff`/`gate --pin-clock` via `src/port/pinned.rs`; in
//! production they use the real clock and CSPRNG.

mod pinned;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, Once};

const MAX_RUNTIME: usize = 1000;
const MAX_ASSISTANT: usize = 5000;
const MAX_CONTINUATION: usize = 5000;
const ASSISTANT_MIN_LEN: usize = 50; // UTF-16 units, JS `text.length`
const ASSISTANT_CAP_LEN: usize = 50;
const SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;
const CLEANUP_INTERVAL_MS: i64 = 30 * 60 * 1000;

const SESSION_HEADER_KEYS: [&str; 4] = [
    "x-session-id",
    "session-id",
    "session_id",
    "x-amp-thread-id",
];
const CLAUDE_CODE_SESSION_HEADER: &str = "x-claude-code-session-id";

// ---------- JS value helpers ----------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Null) || is_undef(v)
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Object(_) => !is_undef(v),
        Value::Array(_) => true,
    }
}

fn js_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_nullish(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                js_values::js::number_to_string(f)
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$bytes").is_some() {
                "[object Uint8Array]".to_string()
            } else if marker(v, "$map").is_some() {
                "[object Map]".to_string()
            } else if marker(v, "$set").is_some() {
                "[object Set]".to_string()
            } else if is_undef(v) {
                "undefined".to_string()
            } else if marker(v, "$date").is_some() {
                "[object Date]".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS `String.prototype.trim` whitespace set (incl. U+FEFF, excl. U+0085).
fn is_js_trim(c: char) -> bool {
    matches!(
        c,
        '\u{0009}' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    ) || (c.is_whitespace() && !matches!(c, '\u{0085}'))
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim)
}

/// `Date.now()`. Under `record`/`diff`/`gate --pin-clock` the pinned clock
/// `pinned::now_ms()` falls back to the real system clock.
fn now_ms() -> i64 {
    pinned::now_ms() as i64
}

/// `v?.key` — nullish → None; primitives/arrays have no named JSON props here.
fn opt_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if is_nullish(v) {
        return None;
    }
    v.as_object()?.get(key)
}

fn utf16_len(s: &str) -> usize {
    js_values::utf16::units(s).len()
}

// ---------- destructure `{...} = {}` ----------

/// `{prop, …} = {}`: `null` throws the exact V8 message naming the first
/// property; `undefined`/missing → empty; primitives → empty.
fn destructure_opts(arg0: &Value, first_prop: &str) -> Result<Map<String, Value>, String> {
    match arg0 {
        Value::Null => Err(format!(
            "TypeError: Cannot destructure property '{first_prop}' of '(intermediate value)(intermediate value)(intermediate value)' as it is null."
        )),
        v if is_undef(v) => Ok(Map::new()),
        Value::Object(o) => Ok(o.clone()),
        _ => Ok(Map::new()),
    }
}

/// Destructure default `prop = ""`/`false`: applies only for `undefined`.
fn prop_or_default<'a>(m: &'a Map<String, Value>, key: &str, default: &'a Value) -> &'a Value {
    match m.get(key) {
        Some(v) if is_undef(v) => default,
        Some(v) => v,
        None => default,
    }
}

fn prop_value<'a>(m: &'a Map<String, Value>, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    m.get(key).unwrap_or(&NULL)
}

// ---------- ordered map stores ----------

#[derive(Clone)]
struct Entry {
    id: String,
    last_used: i64,
}

#[derive(Default)]
struct OrderedMap {
    map: HashMap<String, Entry>,
    order: VecDeque<String>,
}

impl OrderedMap {
    fn get(&self, key: &str) -> Option<Entry> {
        self.map.get(key).cloned()
    }

    /// `Map.set`: existing key keeps its position; new key evicts the oldest
    /// at capacity, then appends.
    fn insert(&mut self, key: String, entry: Entry, cap: usize) {
        if self.map.insert(key.clone(), entry).is_some() {
            return;
        }
        if self.map.len() > cap
            && let Some(oldest) = self.order.pop_front()
        {
            self.map.remove(&oldest);
        }
        self.order.push_back(key);
    }

    /// `delete` + `set` — moves the key to the newest position (continuation).
    fn refresh(&mut self, key: &str, entry: Entry) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
        self.map.insert(key.to_string(), entry);
    }

    fn sweep(&mut self) {
        let now = now_ms();
        self.map.retain(|_, e| now - e.last_used <= SESSION_TTL_MS);
        self.order.retain(|k| self.map.contains_key(k));
    }
}

#[derive(Default)]
struct Stores {
    runtime: OrderedMap,
    assistant: OrderedMap,
    continuation: OrderedMap,
}

static STORES: Mutex<Option<Stores>> = Mutex::new(None);
static SWEEPER: Once = Once::new();

fn stores() -> MutexGuard<'static, Option<Stores>> {
    SWEEPER.call_once(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(CLEANUP_INTERVAL_MS as u64));
                if let Ok(mut g) = STORES.lock()
                    && let Some(s) = g.as_mut()
                {
                    s.runtime.sweep();
                    s.assistant.sweep();
                    s.continuation.sweep();
                }
            }
        });
    });
    let mut g = STORES.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(Stores::default);
    g
}

fn store_get(map: fn(&mut Stores) -> &mut OrderedMap, key: &str) -> Option<Entry> {
    let mut g = stores();
    map(g.as_mut()?).get(key)
}

fn store_touch(map: fn(&mut Stores) -> &mut OrderedMap, key: &str) {
    if let Some(s) = stores().as_mut()
        && let Some(e) = map(s).map.get_mut(key)
    {
        e.last_used = now_ms();
    }
}

fn store_insert(map: fn(&mut Stores) -> &mut OrderedMap, key: String, id: String, cap: usize) {
    if let Some(s) = stores().as_mut() {
        map(s).insert(
            key,
            Entry {
                id,
                last_used: now_ms(),
            },
            cap,
        );
    }
}

fn store_refresh(map: fn(&mut Stores) -> &mut OrderedMap, key: &str, id: String) {
    if let Some(s) = stores().as_mut() {
        map(s).refresh(
            key,
            Entry {
                id,
                last_used: now_ms(),
            },
        );
    }
}

fn runtime_map(s: &mut Stores) -> &mut OrderedMap {
    &mut s.runtime
}
fn assistant_map(s: &mut Stores) -> &mut OrderedMap {
    &mut s.assistant
}
fn continuation_map(s: &mut Stores) -> &mut OrderedMap {
    &mut s.continuation
}

/// JS `Map` keys are values, not strings. Primitives get a type-tagged key;
/// objects/arrays key by identity, which cannot survive the bridge — those
/// always miss (and are not stored), matching every reachable behavior.
fn store_key(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(format!("s\u{0}{s}")),
        Value::Number(n) => {
            let f = n.as_f64()?;
            if f == 0.0 {
                Some("n\u{0}0".to_string()) // -0 === +0 under SameValueZero
            } else {
                Some(format!("n\u{0}{}", js_values::js::number_to_string(f)))
            }
        }
        Value::Bool(b) => Some(format!("b\u{0}{b}")),
        _ => None,
    }
}

// ---------- ids ----------

/// `crypto.randomUUID()` is a CSPRNG draw the pin-clock cannot reproduce
/// (it only pins `Date.now`/`Math.random`). Under `record`/`diff`/`gate`
/// pinned mulberry32 stream so recorded ids are reproducible; in production
/// the real `rand` CSPRNG is used.
fn pinned_entropy() -> bool {
    std::env::var_os("RUST_ANYTHING_SEED").is_some()
        || std::env::var_os("RUST_ANYTHING_NOW_MS").is_some()
}

fn uuid_v4() -> String {
    let b: [u8; 16] = if pinned_entropy() {
        let mut b = [0u8; 16];
        for chunk in b.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&pinned::next_u32().to_le_bytes());
        }
        b
    } else {
        rand::random()
    };
    let b = [
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        (b[6] & 0x0f) | 0x40,
        b[7],
        (b[8] & 0x3f) | 0x80,
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15],
    ];
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// `crypto.randomUUID()`.
fn random_uuid() -> String {
    uuid_v4()
}

/// `generateBinaryStyleId`: `crypto.randomUUID() + Date.now().toString()`.
fn binary_style_id() -> String {
    format!("{}{}", random_uuid(), now_ms())
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn sha16(text: &str) -> String {
    sha256_hex(text).chars().take(16).collect()
}

// ---------- session-id extraction ----------

/// `normalizeSessionId`: string-only, JS-trimmed, 1..=256 UTF-16 units.
fn normalize_session_id(v: &Value) -> Option<String> {
    let Value::String(s) = v else {
        return None;
    };
    let t = js_trim(s);
    if t.is_empty() || utf16_len(t) > 256 {
        return None;
    }
    Some(t.to_string())
}

/// `/_session_([a-f0-9-]+)$/` — case-sensitive, end-anchored.
fn claude_code_session_suffix(u: &str) -> Option<String> {
    let bytes = u.as_bytes();
    let mut i = bytes.len();
    while i > 0 && matches!(bytes[i - 1], b'0'..=b'9' | b'a'..=b'f' | b'-') {
        i -= 1;
    }
    let run = &u[i..];
    if run.is_empty() {
        return None;
    }
    if u[..i].ends_with("_session_") {
        Some(run.to_string())
    } else {
        None
    }
}

/// `extractClaudeCodeSession(userId)`.
fn extract_claude_code_session(user_id: &Value) -> Option<String> {
    let Value::String(u) = user_id else {
        return None;
    };
    if u.is_empty() {
        return None;
    }
    if let Some(m) = claude_code_session_suffix(u) {
        return Some(m);
    }
    if u.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<Value>(u)
        && let Some(v) = opt_get(&parsed, "session_id")
    {
        return normalize_session_id(v);
    }
    None
}

/// `headerValue(headers, key)`: `headers[key] ?? headers[key.toLowerCase()]`,
/// then `normalizeSessionId`.
fn header_value(headers: &Value, key: &str) -> Option<String> {
    if is_nullish(headers) {
        return None;
    }
    let o = headers.as_object()?; // arrays/primitives have no named props → null
    let direct = o.get(key);
    let picked = match direct {
        Some(v) if !is_nullish(v) => v,
        _ => o.get(&key.to_lowercase()).unwrap_or(&Value::Null),
    };
    normalize_session_id(picked)
}

/// `/^[a-z]+\/([0-9a-f-]{36})\//i` — letters, '/', exactly 36 hex/dash, '/'.
fn antigravity_conv_match(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_alphabetic() {
        i += 1;
    }
    if i == 0 || i >= b.len() || b[i] != b'/' {
        return None;
    }
    i += 1;
    let start = i;
    while i < b.len() && i - start < 36 && (b[i].is_ascii_hexdigit() || b[i] == b'-') {
        i += 1;
    }
    if i - start != 36 || i >= b.len() || b[i] != b'/' {
        return None;
    }
    Some(s[start..i].to_string())
}

/// `extractAntigravitySession(body)`.
fn extract_antigravity_session(body: &Value) -> Option<String> {
    let sid = opt_get(body, "request").and_then(|r| opt_get(r, "sessionId"));
    if let Some(sid) = sid
        && !is_nullish(sid)
        && !(matches!(sid, Value::String(t) if t.is_empty()))
    {
        return normalize_session_id(&Value::String(js_to_string(sid)));
    }
    let rid = opt_get(body, "requestId");
    if let Some(Value::String(rid)) = rid
        && let Some(m) = antigravity_conv_match(rid)
    {
        return normalize_session_id(&Value::String(m));
    }
    None
}

/// `extractClientSessionId(headers, body, scope)`.
fn extract_client_session_id(headers: &Value, body: &Value, scope: &Value) -> Option<String> {
    let user_id = opt_get(body, "metadata").and_then(|m| opt_get(m, "user_id"));
    let claude = extract_claude_code_session(user_id.unwrap_or(&Value::Null))
        .or_else(|| header_value(headers, CLAUDE_CODE_SESSION_HEADER));
    if let Some(c) = claude {
        return Some(format!("claude:{c}"));
    }
    if let Some(a) = extract_antigravity_session(body) {
        return Some(format!("antigravity:{a}"));
    }
    for key in SESSION_HEADER_KEYS {
        if let Some(v) = header_value(headers, key) {
            return Some(v);
        }
    }
    let scope_kiro = matches!(scope, Value::String(s) if s == "kiro");
    let request_id = if scope_kiro {
        None
    } else {
        header_value(headers, "x-client-request-id")
    };
    if let Some(r) = request_id {
        return Some(r);
    }
    let meta_user = opt_get(body, "metadata").and_then(|m| opt_get(m, "user_id"));
    normalize_session_id(opt_get(body, "prompt_cache_key").unwrap_or(&Value::Null))
        .or_else(|| normalize_session_id(opt_get(body, "session_id").unwrap_or(&Value::Null)))
        .or_else(|| normalize_session_id(opt_get(body, "conversation_id").unwrap_or(&Value::Null)))
        .or_else(|| {
            if scope_kiro {
                None
            } else {
                normalize_session_id(meta_user.unwrap_or(&Value::Null))
            }
        })
}

// ---------- assistant-text session ----------

/// `requestMessages(body)`.
fn request_messages(body: &Value) -> &[Value] {
    if let Some(Value::Array(m)) = opt_get(body, "messages") {
        return m;
    }
    if let Some(Value::Array(i)) = opt_get(body, "input") {
        return i;
    }
    &[]
}

/// `accumulateAssistantText(body)` — UTF-16 units, cap 50.
fn accumulate_assistant_text(body: &Value) -> Vec<u16> {
    let mut units: Vec<u16> = Vec::new();
    let empty_str = Value::String(String::new());
    for item in request_messages(body) {
        if !matches!(opt_get(item, "role"), Some(Value::String(r)) if r == "assistant") {
            continue;
        }
        match opt_get(item, "content") {
            Some(Value::String(s)) => units.extend(js_values::utf16::units(s)),
            Some(Value::Array(parts)) => {
                for c in parts {
                    let text = opt_get(c, "text");
                    let output = opt_get(c, "output");
                    let picked = match (text, output) {
                        (Some(t), _) if truthy(t) => t,
                        (_, Some(o)) if truthy(o) => o,
                        _ => &empty_str,
                    };
                    units.extend(js_values::utf16::units(&js_to_string(picked)));
                }
            }
            _ => {}
        }
        if units.len() >= ASSISTANT_CAP_LEN {
            break;
        }
    }
    units
}

/// `assistantTextSessionId(scope, body)` — `scope` is the pre-composed
/// `` `${scope}:${connectionId || ""}` `` string.
fn assistant_text_session_id(scope: &str, body: &Value) -> Option<String> {
    let units = accumulate_assistant_text(body);
    if units.len() < ASSISTANT_MIN_LEN {
        return None;
    }
    let sliced = js_values::utf16::slice(&units, 0, ASSISTANT_CAP_LEN);
    let hash = sha16(&format!("{scope}:{sliced}"));
    if let Some(e) = store_get(assistant_map, &hash) {
        store_touch(assistant_map, &hash);
        return Some(e.id);
    }
    let id = binary_style_id();
    store_insert(assistant_map, hash, id.clone(), MAX_ASSISTANT);
    Some(id)
}

// ---------- exports ----------

/// Port of `deriveSessionId` (`sessionManager.js:45`).
///
/// Wire/JSON paths only deliver strings; non-string `connectionId` values are
/// rejected by the bridge before reaching here (documented limitation).
pub fn derive_session_id_engine(connection_id: String) -> Result<String, String> {
    derive_session_id_value(&Value::String(connection_id))
}

/// Port of `generateBinaryStyleId` (`sessionManager.js:74`).
pub fn generate_binary_style_id() -> Result<String, String> {
    Ok(binary_style_id())
}

/// Port of `clearSessionStore` (`sessionManager.js:81`).
pub fn clear_session_store_value() -> Result<Value, String> {
    if let Some(s) = stores().as_mut() {
        s.runtime = OrderedMap::default();
        s.assistant = OrderedMap::default();
        s.continuation = OrderedMap::default();
    }
    Ok(js_values::js::undefined())
}

fn identity_result(session_id: String, ephemeral: bool) -> Value {
    let mut o = Map::new();
    o.insert("sessionId".into(), Value::String(session_id));
    o.insert("ephemeral".into(), Value::Bool(ephemeral));
    Value::Object(o)
}

/// `${connectionId || ""}` — falsy → "", truthy → ToString.
fn or_empty_string(v: &Value) -> String {
    if truthy(v) {
        js_to_string(v)
    } else {
        String::new()
    }
}

/// Port of `resolveSessionIdentity` (`sessionManager.js:212`).
pub fn resolve_session_identity_value(arg0: Value) -> Result<Value, String> {
    let props = destructure_opts(&arg0, "headers")?;
    let headers = prop_value(&props, "headers").clone();
    let body = prop_value(&props, "body").clone();
    let connection_id = prop_value(&props, "connectionId").clone();
    let workspace_id = prop_value(&props, "workspaceId").clone();
    let empty = Value::String(String::new());
    let scope = prop_or_default(&props, "scope", &empty).clone();
    let scope_kiro = matches!(&scope, Value::String(s) if s == "kiro");

    if let Some(client) = extract_client_session_id(&headers, &body, &scope) {
        return Ok(identity_result(client, false));
    }
    if !scope_kiro {
        let scope_key = format!(
            "{}:{}",
            js_to_string(&scope),
            or_empty_string(&connection_id)
        );
        if let Some(id) = assistant_text_session_id(&scope_key, &body) {
            return Ok(identity_result(id, false));
        }
    }
    if let Some(ws) = normalize_session_id(&workspace_id) {
        return Ok(identity_result(ws, false));
    }
    if scope_kiro {
        return Ok(identity_result(binary_style_id(), true));
    }
    let id = derive_session_id_value(&connection_id)?;
    Ok(identity_result(id, false))
}

/// `deriveSessionId(connectionId)` for arbitrary JSON values (the dedicated
/// export only accepts strings; internally any truthy value is a Map key).
pub fn derive_session_id_value(connection_id: &Value) -> Result<String, String> {
    if !truthy(connection_id) {
        return Ok(binary_style_id());
    }
    let key = store_key(connection_id);
    if let Some(k) = key.as_deref()
        && let Some(e) = store_get(runtime_map, k)
    {
        store_touch(runtime_map, k);
        return Ok(e.id);
    }
    let id = binary_style_id();
    if let Some(k) = key {
        store_insert(runtime_map, k, id.clone(), MAX_RUNTIME);
    }
    Ok(id)
}

/// Port of `resolveSessionId` (`sessionManager.js:223`).
pub fn resolve_session_id_value(opts: Value) -> Result<Value, String> {
    // `opts = {}` default applies to `undefined` only; `null` flows into the
    // inner destructure and throws there.
    let opts = if is_undef(&opts) {
        Value::Object(Map::new())
    } else {
        opts
    };
    let out = resolve_session_identity_value(opts)?;
    Ok(match out {
        Value::Object(mut o) => o.remove("sessionId").unwrap_or(Value::Null),
        _ => Value::Null,
    })
}

/// Port of `resolveContinuationId` (`sessionManager.js:227`).
pub fn resolve_continuation_id_value(arg0: Value) -> Result<Value, String> {
    let props = destructure_opts(&arg0, "sessionId")?;
    let session_id = prop_value(&props, "sessionId").clone();
    let connection_id = prop_value(&props, "connectionId").clone();
    let empty = Value::String(String::new());
    let false_v = Value::Bool(false);
    let scope = prop_or_default(&props, "scope", &empty).clone();
    let ephemeral = prop_or_default(&props, "ephemeral", &false_v).clone();

    if truthy(&ephemeral) {
        return Ok(Value::String(random_uuid()));
    }
    let key = format!(
        "{}:{}:{}",
        js_to_string(&scope),
        or_empty_string(&connection_id),
        or_empty_string(&session_id)
    );
    if let Some(e) = store_get(continuation_map, &key) {
        store_refresh(continuation_map, &key, e.id.clone());
        return Ok(Value::String(e.id));
    }
    let id = random_uuid();
    store_insert(continuation_map, key, id.clone(), MAX_CONTINUATION);
    Ok(Value::String(id))
}

/// Port of `captureSessionId` (`sessionManager.js:246`).
pub fn capture_session_id_value(
    body: Value,
    credentials: Value,
    connection_id: Value,
    scope: Option<String>,
) -> Result<Value, String> {
    // `credentials?.rawHeaders`
    let headers = opt_get(&credentials, "rawHeaders")
        .cloned()
        .unwrap_or(Value::Null);
    let scope_v = match scope {
        // `scope = ""` default; explicit `null` arrives as `None` too (bridge
        // limitation — JS would keep `null`, affecting only the `${scope}`
        // template inside the assistant-hash key).
        None => Value::String(String::new()),
        Some(s) => Value::String(s),
    };
    let mut opts = Map::new();
    opts.insert("headers".into(), headers);
    opts.insert("body".into(), body);
    opts.insert("connectionId".into(), connection_id);
    opts.insert("scope".into(), scope_v);
    resolve_session_id_value(Value::Object(opts))
}

/// `/^-?\d+$/` — ASCII digits only.
fn is_int_string(v: &str) -> bool {
    let digits = v.strip_prefix('-').unwrap_or(v);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Port of `toNumericSessionId` (`sessionManager.js:252`).
pub fn to_numeric_session_id_value(session_id: Value) -> Result<Value, String> {
    let Some(v) = normalize_session_id(&session_id) else {
        return Ok(Value::Null);
    };
    if is_int_string(&v) {
        return Ok(Value::String(v));
    }
    let digest = Sha256::digest(v.as_bytes());
    let n = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8])) & 0x7fff_ffff_ffff_ffff;
    Ok(Value::String(format!("-{n}")))
}

// Session identity — Antigravity/Codex-style session ids.
//
// Real-Rust port of `open-sse/utils/sessionManager.js`, migrated off
// [`port`] (pure Rust: `serde_json::Value` + `js-bridge` helpers +
// `sha2`/`rand`); `src/{js,utf16}.rs` are thin re-exports of the shared
// `js-bridge` helpers the port was written against and graduated to the
// implementation (same pattern as `rust/kiro-session-replay`).
//
// Exports (JS name → typed API):
// - `deriveSessionId(connectionId)` → [`derive_session_id`] —
//   `&str` in, `String` out. Falsy/empty → generated binary-style id;
//   truthy → per-connection stored id (module-level `runtimeSessionStore`,
//   1000-entry FIFO).
// - `generateBinaryStyleId()` → [`generate_binary_style_id`] —
//   `crypto.randomUUID() + Date.now()` shape.
// - `clearSessionStore()` → [`clear_session_store`] — JS returns
//   `undefined`; the typed API returns `()`.
// - `resolveSessionIdentity({headers, body, connectionId, workspaceId,
//   scope})` → [`resolve_session_identity`] — client-supplied session
//   headers first, then assistant-text-hash sessions, workspaceId, or a
//   derived/ephemeral id → `{sessionId, ephemeral}`.
// - `resolveSessionId(opts)` → [`resolve_session_id`] — same resolution,
//   returning only the id (`Value`, `null` when unresolved).
// - `resolveContinuationId({sessionId, connectionId, scope, ephemeral})`
//   → [`resolve_continuation_id`] — continuation-store id or fresh
//   `crypto.randomUUID()` when `ephemeral`.
// - `captureSessionId(body, credentials, connectionId, scope?)`
//   → [`capture_session_id`] — builds the opts object and resolves.
// - `toNumericSessionId(sessionId)` → [`to_numeric_session_id`] —
//   integer-like ids pass through; others → `-<sha256[:8] as u64>>`.
//
// Object-shaped arguments stay `serde_json::Value` (heterogeneous wire
// JSON, plan §2.3). JS `undefined` arguments are represented by
// `js_values::js::undefined()` — the port's destructure treats it as the
// JS default `{}`; `null` reproduces the destructure TypeError.
//
// module-level stores carry state across cases like the JS recording)
// under the pinned clock/seed from `pinned.json`
// semantics.
//
// Documented divergences (`INTENTIONAL_CHANGE` candidates — see
// docs/migration/real-crate-migration.md):
// - **`$undefined`/`$num`/`$utf16` wire markers inside `Value` args are
//   honored** by the port (it graduated with the JS-semantics helpers
//   it needs; plain-JSON callers never produce them).
// - **`capture_session_id`'s `scope: Option<&str>`** — JS `null` and
//   absent both arrive as `None` (the JS wrapper's wire boundary cannot
//   distinguish them; only the `${scope}` template inside an
//   assistant-hash key is affected — documented in `port.rs`).
// - **Non-string `connectionId` for `deriveSessionId`** is rejected by
//   the JS bridge before reaching Rust; the typed `&str` API matches
//   that contract. [`derive_session_id_value`] accepts arbitrary JSON
//   for internal/other-format callers.
// - **The 30-minute TTL sweeps** run on a background thread (JS
//   `setInterval` approximation); `clear_session_store` covers test
//   isolation.
//
// ## Transition artifacts
//
// `open-sse/utils/sessionManager.js` keep working during the
// JS→Rust transition. They are slated for deletion — see the feature
// comment in `Cargo.toml`.

/// `deriveSessionId(connectionId)` — see module docs. Empty string is
/// falsy in JS → generated binary-style id.
pub fn derive_session_id(connection_id: &str) -> Result<String, String> {
    derive_session_id_engine(connection_id.to_string())
}

/// `clearSessionStore()` — JS returns `undefined`; the typed API
/// returns `()`.
pub fn clear_session_store() {
    let _ = clear_session_store_value();
}

/// `resolveSessionIdentity(props)` — `props` is the destructured
/// `{headers, body, connectionId, workspaceId, scope}` object; pass
/// `js_values::js::undefined()` for a missing argument, `Value::Null`
/// reproduces the destructure TypeError.
pub fn resolve_session_identity(props: &Value) -> Result<Value, String> {
    resolve_session_identity_value(props.clone())
}

/// `resolveSessionId(opts)` — same resolution returning only the id.
pub fn resolve_session_id(opts: &Value) -> Result<Value, String> {
    resolve_session_id_value(opts.clone())
}

/// `resolveContinuationId(props)` — `{sessionId, connectionId, scope,
/// ephemeral}`.
pub fn resolve_continuation_id(props: &Value) -> Result<Value, String> {
    resolve_continuation_id_value(props.clone())
}

/// `captureSessionId(body, credentials, connectionId, scope?)`.
pub fn capture_session_id(
    body: &Value,
    credentials: &Value,
    connection_id: &Value,
    scope: Option<&str>,
) -> Result<Value, String> {
    capture_session_id_value(
        body.clone(),
        credentials.clone(),
        connection_id.clone(),
        scope.map(str::to_string),
    )
}

/// `toNumericSessionId(sessionId)`.
pub fn to_numeric_session_id(session_id: &Value) -> Result<Value, String> {
    to_numeric_session_id_value(session_id.clone())
}

//
// (GOAL.md directive 4). Pure-Rust consumers (other crates' `port` modules)
// that also avoids the shared `rustAnythingWireInit` export collision when
// several crates are compiled into one cdylib.
