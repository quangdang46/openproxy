#![forbid(unsafe_code)]

//! OpenAI SSE config helpers — Gemini CLI UA, platform enum/UA,
//! Grok/Kiro thinking-effort resolution, model-info lookups,
//! Ollama/Xiaomi base-URL resolution, retry entries, TTS voices.
//!
//! Real-Rust port of the pure/sync exports of `open-sse/config/`,
//! the three `translator-concerns` helpers it needs (`parse_suffix`,
//! `extract_thinking`, `effort_to_budget`) are inlined below.
//!
//! API boundary: signatures are already close to typed (`Option`,
//! `String`, `Value`, `Option<f64>`); `Value` args keep wire markers
//! (`$utf16`, `$num`, `$undefined`, `$bigint`) so the recorded corpus
//! replays verbatim.
//!
//! API.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Error strings are `err.message`-only** (no `TypeError:`
//!   prefix), matching the recorded oracle.
//! - **`std::env::consts` stand in for Node's `process.platform` /
//!   `process.arch`** (`gemini_cli_user_agent`, platform enum/UA) —
//!   same values on supported targets.
//!
//! ## Transition artifacts
//!
//! during the JS→Rust transition. Slated for deletion — see
//! `Cargo.toml`.

use serde_json::{Map, Value, json};
use std::sync::LazyLock;

// ---- JS-semantics helpers (self-contained; mirror src/js.rs) -------------

/// JS `undefined` inside a structured value.
fn js_undefined() -> Value {
    serde_json::json!({ "$undefined": true })
}

/// Whether a structured value was `undefined`.
fn is_undefined(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// The UTF-16 code units of a string value, plain or `$utf16` marker.
fn string_units(value: &Value) -> Option<Vec<u16>> {
    match value {
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

/// A JS string from UTF-16 code units: plain string when well-formed,
fn utf16_string(units: &[u16]) -> Value {
    match String::from_utf16(units) {
        Ok(s) => Value::String(s),
        Err(_) => serde_json::json!({ "$utf16": units }),
    }
}

/// A number received from JS inside a structured value, plain or `$num`.
fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => match o.get("$num")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}

/// A JS number inside a structured value.
/// f64 → `Value` with JS `JSON.stringify` number semantics: integral
/// values serialize without a fraction (`2000`, not `2000.0`).
fn js_num_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

fn js_number(n: f64) -> Value {
    if n.is_nan() {
        serde_json::json!({ "$num": "NaN" })
    } else if n.is_infinite() {
        serde_json::json!({ "$num": if n > 0.0 { "Infinity" } else { "-Infinity" } })
    } else if n == 0.0 && n.is_sign_negative() {
        serde_json::json!({ "$num": "-0" })
    } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

/// JS `Number.prototype.toString()`.
fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 9007199254740992.0 {
        return (x as i64).to_string();
    }
    let json_s = serde_json::to_string(&x).unwrap_or_default();
    let (sign, json_s) = match json_s.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json_s.as_str()),
    };
    let (mantissa, exponent) = match json_s.find(['e', 'E']) {
        Some(i) => (&json_s[..i], json_s[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json_s, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all[lead..].trim_end_matches('0');
    let k = digits.len() as i64;
    let n = int.len() as i64 - lead as i64 + exponent;
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// JS value semantics over the wire representation.
// ---------------------------------------------------------------------------

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

/// Member access `v?.key` / `v.key`: primitives and null/undefined yield absent.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// Member access for `??` chains: null AND undefined are absent.
fn prop_nn<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !x.is_null() && !is_undef(x)),
        _ => None,
    }
}

/// The JS string a value carries (`typeof v === "string"`), plain or `$utf16`.
fn js_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => string_units(v).and_then(|u| String::from_utf16(&u).ok()),
    }
}

/// JS `String(v)` / template-literal coercion.
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = as_number(v) {
                    return number_to_string(x);
                }
                if let Some(u) = string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
                if o.contains_key("$map") {
                    return "[object Map]".to_string();
                }
                if o.contains_key("$set") {
                    return "[object Set]".to_string();
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// JS `Number(v)` / numeric coercion.
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_number_from_string(s),
        Value::Array(a) => {
            if a.is_empty() {
                return 0.0;
            }
            let joined = a
                .iter()
                .map(|x| {
                    if x.is_null() || is_undef(x) {
                        String::new()
                    } else {
                        js_to_string(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            js_number_from_string(&joined)
        }
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = as_number(v) {
                    return x;
                }
                if let Some(u) = string_units(v) {
                    return js_number_from_string(&String::from_utf16_lossy(&u));
                }
                if let Some(b) = o.get("$bigint").and_then(Value::as_str) {
                    return b.parse::<f64>().unwrap_or(f64::NAN);
                }
            }
            f64::NAN
        }
    }
}

/// `String.prototype.trim` whitespace set (JS adds U+FEFF to Unicode White_Space).
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS `Number(string)`.
fn js_number_from_string(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    let unsigned = t
        .strip_prefix('-')
        .or_else(|| t.strip_prefix('+'))
        .unwrap_or(t);
    let is_radix = unsigned.starts_with("0x")
        || unsigned.starts_with("0X")
        || unsigned.starts_with("0b")
        || unsigned.starts_with("0B")
        || unsigned.starts_with("0o")
        || unsigned.starts_with("0O");
    if is_radix && unsigned.len() != t.len() {
        return f64::NAN;
    }
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(bin, 2)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        u64::from_str_radix(oct, 8)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    } else {
        if body
            .chars()
            .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
        {
            return f64::NAN;
        }
        body.parse::<f64>().unwrap_or(f64::NAN)
    };
    if neg { -parsed } else { parsed }
}

/// `{...v}` object spread over the wire representation.
fn js_spread(v: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    match v {
        Value::Null => {}
        Value::Object(m) => {
            for (k, val) in m {
                out.insert(k.clone(), val.clone());
            }
        }
        Value::Array(a) => {
            for (i, val) in a.iter().enumerate() {
                out.insert(i.to_string(), val.clone());
            }
        }
        Value::String(s) => {
            // String exotic object: one enumerable index property per UTF-16 unit.
            for (i, u) in s.encode_utf16().enumerate() {
                out.insert(i.to_string(), utf16_string(&[u]));
            }
        }
        _ => {}
    }
    out
}

/// Property-key coercion for `obj[key]` / `TTS_MODELS_CONFIG[provider]`.
fn js_prop_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(_) => number_to_string(v.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(u) = string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
                if as_number(v).is_some() {
                    return number_to_string(as_number(v).unwrap());
                }
            }
            "[object Object]".to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// open-sse/config/appConstants.js
// ---------------------------------------------------------------------------

/// `GEMINI_CLI_VERSION` — `PROVIDERS["gemini-cli"].cliVersion`
/// (open-sse/providers/registry/gemini-cli.js:24).
const GEMINI_CLI_VERSION: &str = "0.34.0";

/// `ANTIGRAVITY_IDE_USER_AGENT` — open-sse/providers/shared.js:99-101.
/// Static fingerprint ("darwin/arm64" is part of the client identity, not the host).
const ANTIGRAVITY_IDE_USER_AGENT: &str = "antigravity/hub/2.24.0 darwin/arm64";

/// Node `os.arch()` name for this build target.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        "arm" => "arm",
        "powerpc64" => "ppc64",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        "loongarch64" => "loong64",
        other => other,
    }
}

/// Node `os.platform()` name for this build target.
fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        "ios" => "ios",
        other => other,
    }
}

/// `geminiCLIArch()` (appConstants.js:21-24): ia32 reports as "x86".
fn gemini_cli_arch() -> &'static str {
    let a = node_arch();
    if a == "ia32" { "x86" } else { a }
}

/// Port of `geminiCLIUserAgent` (`open-sse/config/appConstants.js:28`).
pub fn gemini_cli_user_agent(model: Option<String>) -> Result<serde_json::Value, String> {
    // `GeminiCLI/${GEMINI_CLI_VERSION}/${model || "unknown"} (${platform()}; ${geminiCLIArch()}; terminal)`
    let m = model
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    Ok(json!(format!(
        "GeminiCLI/{}/{} ({}; {}; terminal)",
        GEMINI_CLI_VERSION,
        m,
        node_platform(),
        gemini_cli_arch()
    )))
}

/// Port of `getPlatformEnum` (`open-sse/config/appConstants.js:65`).
pub fn get_platform_enum() -> Result<serde_json::Value, String> {
    let os = node_platform();
    let arch = node_arch();
    let v = if os == "darwin" {
        if arch == "arm64" { 2 } else { 1 }
    } else if os == "linux" {
        if arch == "arm64" { 4 } else { 3 }
    } else if os == "win32" {
        5
    } else {
        0
    };
    Ok(json!(v))
}

/// Port of `getPlatformUserAgent` (`open-sse/config/appConstants.js:74`).
pub fn get_platform_user_agent() -> Result<serde_json::Value, String> {
    Ok(json!(ANTIGRAVITY_IDE_USER_AGENT))
}

// ---------------------------------------------------------------------------
// open-sse/config/grokCli.js
// ---------------------------------------------------------------------------

/// Port of `supportsGrokCliReasoningEffort` (`open-sse/config/grokCli.js:10`).
pub fn supports_grok_cli_reasoning_effort(
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `/^grok-4\.5(?:$|-)/.test(String(model || ""))`
    let s = if js_truthy(&model) {
        js_to_string(&model)
    } else {
        String::new()
    };
    let b = s
        .strip_prefix("grok-4.5")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
    Ok(json!(b))
}

// ---------------------------------------------------------------------------
// open-sse/config/kiroConstants.js
// ---------------------------------------------------------------------------

const KIRO_THINKING_BUDGET_DEFAULT: f64 = 16000.0;
const KIRO_AGENTIC_SUFFIX: &str = "-agentic";
const KIRO_THINKING_SUFFIX: &str = "-thinking";

const KIRO_DEFAULT_PROFILE_ARN_BUILDER: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
const KIRO_DEFAULT_PROFILE_ARN_SOCIAL: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";

/// `/-\d{8}$/` on the lowercased id.
fn strip_anthropic_snapshot(id: &str) -> &str {
    let b = id.as_bytes();
    if b.len() >= 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(u8::is_ascii_digit) {
        &id[..id.len() - 9]
    } else {
        id
    }
}

/// Port of `resolveDefaultProfileArn` (`open-sse/config/kiroConstants.js:42`).
pub fn resolve_default_profile_arn(
    auth_method: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let social = js_str(&auth_method).is_some_and(|s| s == "google" || s == "github");
    Ok(json!(if social {
        KIRO_DEFAULT_PROFILE_ARN_SOCIAL
    } else {
        KIRO_DEFAULT_PROFILE_ARN_BUILDER
    }))
}

/// Port of `normalizeKiroUpstreamModelId` (`open-sse/config/kiroConstants.js:75`).
pub fn normalize_kiro_upstream_model_id(model: String) -> Result<String, String> {
    if model.is_empty() {
        return Ok(model);
    }
    let id = strip_anthropic_snapshot(&model.to_lowercase()).to_string();
    let has = |needle: &str| id.contains(needle);
    let any = |needles: &[&str]| needles.iter().any(|n| has(n));

    let out = if has("sonnet") {
        if any(&["5.5", "5-5"]) {
            "claude-sonnet-5.5"
        } else if any(&["4.6", "4-6"]) {
            "claude-sonnet-4.6"
        } else if has("sonnet-5") || has("sonnet.5") {
            "claude-sonnet-5"
        } else if any(&["4.5", "4-5"]) {
            "claude-sonnet-4.5"
        } else if has("sonnet-4") || has("sonnet.4") {
            "claude-sonnet-4"
        } else {
            "claude-sonnet-4.5"
        }
    } else if has("fable") {
        "claude-fable-5"
    } else if has("opus") {
        if any(&["5.5", "5-5"]) {
            "claude-opus-5.5"
        } else if has("opus-5") || has("opus.5") || has("opus 5") {
            "claude-opus-5"
        } else if any(&["4.8", "4-8"]) {
            "claude-opus-4.8"
        } else if any(&["4.7", "4-7"]) {
            "claude-opus-4.7"
        } else if any(&["4.5", "4-5"]) {
            "claude-opus-4.5"
        } else {
            "claude-opus-4.6"
        }
    } else if has("haiku") {
        if any(&["5.5", "5-5"]) {
            "claude-haiku-5.5"
        } else {
            "claude-haiku-4.5"
        }
    } else if id == "auto" {
        "auto"
    } else if has("deepseek") {
        "deepseek-3.2"
    } else if has("glm") {
        "glm-5"
    } else if has("minimax") {
        if any(&["2.5", "2-5"]) {
            "minimax-m2.5"
        } else {
            "minimax-m2.1"
        }
    } else if has("qwen") {
        "qwen3-coder-next"
    } else if has("kimi") {
        "kimi-k3"
    } else if has("gpt") {
        if has("terra") {
            "gpt-5.6-terra"
        } else if has("luna") {
            "gpt-5.6-luna"
        } else if has("sol") || any(&["5.6", "5-6"]) {
            "gpt-5.6-sol"
        } else {
            return Ok(model);
        }
    } else {
        return Ok(model);
    };
    Ok(out.to_string())
}

// ── inlined from translator-concerns (pure fns; verbatim port logic) ────────
// ponytail: inlined instead of depending on openproxy-translate (that would
// cycle: translate depends on core). Upgrade: none needed at these sizes.

static RE_SUFFIX_VALUE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^(.*)\(([^()]+)\)\s*$").unwrap());
static RE_DIGITS: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[0-9]+$").unwrap());

fn osc_level_to_budget(level: &str) -> Option<f64> {
    Some(match level {
        "none" => 0.0,
        "minimal" => 512.0,
        "low" => 1024.0,
        "medium" => 8192.0,
        "high" => 24576.0,
        "xhigh" => 32768.0,
        "max" => 128000.0,
        _ => return None,
    })
}

/// `effortToBudget` — falsy/unknown → JS `undefined`.
fn osc_effort_to_budget(effort: Value) -> Result<Value, String> {
    if !js_truthy(&effort) {
        return Ok(js_undefined());
    }
    let key = js_to_string(&effort).to_lowercase();
    Ok(match osc_level_to_budget(&key) {
        Some(b) => js_number(b),
        None => js_undefined(),
    })
}

/// Names inherited from `Object.prototype` — `LEVEL_TO_BUDGET[name]` is defined for them.
fn osc_is_object_proto_member(name: &str) -> bool {
    matches!(
        name,
        "constructor"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
    )
}

/// `parseSuffix(model)` → `{cleanModel, override}`.
fn osc_parse_suffix(model: Value) -> Result<Value, String> {
    let Some(s) = js_str(&model) else {
        return Ok(json!({ "cleanModel": model, "override": Value::Null }));
    };
    let Some(c) = RE_SUFFIX_VALUE.captures(&s) else {
        return Ok(json!({ "cleanModel": model, "override": Value::Null }));
    };
    let clean_model = js_trim(&c[1]).to_string();
    let raw = js_trim(&c[2]).to_lowercase();
    let override_v = if raw == "none" || raw == "off" {
        json!({ "mode": "none" })
    } else if raw == "auto" {
        json!({ "mode": "auto" })
    } else if raw == "ultra" {
        json!({ "mode": "level", "level": raw })
    } else if RE_DIGITS.is_match(&raw) {
        json!({ "mode": "budget", "budget": js_number(raw.parse::<f64>().unwrap_or(f64::NAN)) })
    } else if osc_level_to_budget(&raw).is_some() || osc_is_object_proto_member(&raw) {
        json!({ "mode": "level", "level": raw })
    } else {
        Value::Null
    };
    Ok(json!({ "cleanModel": clean_model, "override": override_v }))
}

fn osc_js_strict_eq(a: &Value, b: &Value) -> bool {
    if is_undef(a) || is_undef(b) {
        return is_undef(a) && is_undef(b);
    }
    match (as_number(a), as_number(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    match (js_str(a), js_str(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    a == b
}

/// `extractThinking(body)` — normalized `{mode, …}` or JS `null`.
fn osc_extract_thinking(body: Value) -> Result<Value, String> {
    if !js_truthy(&body) || !matches!(body, Value::Object(_)) {
        return Ok(Value::Null);
    }
    Ok(osc_extract_thinking_inner(&body).unwrap_or(Value::Null))
}

fn osc_extract_thinking_inner(body: &Value) -> Option<Value> {
    if let Some(oc) = prop(body, "output_config").and_then(|o| prop(o, "effort"))
        && let Some(s) = js_str(oc)
        && !s.is_empty()
    {
        let e = s.to_lowercase();
        return Some(if e == "none" || e == "off" {
            json!({ "mode": "none" })
        } else if e == "auto" {
            json!({ "mode": "auto" })
        } else {
            json!({ "mode": "level", "level": e })
        });
    }
    let effort = prop_nn(body, "reasoning_effort").cloned().or_else(|| {
        let r = prop(body, "reasoning")?;
        if matches!(r, Value::Object(_)) {
            prop_nn(r, "effort").cloned()
        } else {
            None
        }
    });
    if let Some(eff) = effort
        && let Some(s) = js_str(&eff)
        && !s.is_empty()
    {
        let e = s.to_lowercase();
        return Some(if e == "none" || e == "off" {
            json!({ "mode": "none" })
        } else if e == "auto" {
            json!({ "mode": "auto" })
        } else {
            json!({ "mode": "level", "level": e })
        });
    }
    if let Some(t) = prop(body, "thinking")
        && matches!(t, Value::Object(_))
    {
        let ty = prop(t, "type").and_then(js_str);
        match ty.as_deref() {
            Some("disabled") => return Some(json!({ "mode": "none" })),
            Some("adaptive") | Some("enabled") => {
                let budget = prop(t, "budget_tokens")
                    .map(js_to_number)
                    .unwrap_or(f64::NAN);
                return Some(if budget.is_finite() && budget > 0.0 {
                    json!({ "mode": "budget", "budget": budget })
                } else {
                    json!({ "mode": "auto" })
                });
            }
            _ => {}
        }
    }
    let tc = [
        prop(body, "thinkingConfig"),
        prop(body, "generationConfig").and_then(|g| prop(g, "thinkingConfig")),
        prop(body, "request")
            .and_then(|r| prop(r, "generationConfig"))
            .and_then(|g| prop(g, "thinkingConfig")),
    ]
    .into_iter()
    .flatten()
    .find(|v| js_truthy(v))
    .cloned();
    if let Some(tc) = tc
        && matches!(tc, Value::Object(_))
    {
        if let Some(tl) = prop(&tc, "thinkingLevel").and_then(js_str) {
            return Some(json!({ "mode": "level", "level": tl.to_lowercase() }));
        }
        let tb = prop(&tc, "thinkingBudget")
            .map(js_to_number)
            .unwrap_or(f64::NAN);
        if tb.is_finite() {
            return Some(if tb == 0.0 {
                json!({ "mode": "none" })
            } else if tb < 0.0 {
                json!({ "mode": "auto" })
            } else {
                json!({ "mode": "budget", "budget": tb })
            });
        }
    }
    if let Some(et) = prop(body, "enable_thinking") {
        if osc_js_strict_eq(et, &json!(false)) {
            return Some(json!({ "mode": "none" }));
        }
        if osc_js_strict_eq(et, &json!(true)) {
            let tb = prop(body, "thinking_budget")
                .map(js_to_number)
                .unwrap_or(f64::NAN);
            return Some(if tb.is_finite() && tb > 0.0 {
                json!({ "mode": "budget", "budget": tb })
            } else {
                json!({ "mode": "auto" })
            });
        }
    }
    None
}

/// Shared body of `resolveKiroModel` for a possibly-non-string value.
fn kiro_model_parts(model: &Value) -> (Value, bool, bool) {
    let mut agentic = false;
    let mut thinking = false;
    let mut current = model.clone();
    if let Some(s) = js_str(&current) {
        if s.ends_with(KIRO_AGENTIC_SUFFIX) {
            agentic = true;
            current = json!(s[..s.len() - KIRO_AGENTIC_SUFFIX.len()]);
        }
        if let Some(s2) = js_str(&current)
            && s2.ends_with(KIRO_THINKING_SUFFIX)
        {
            thinking = true;
            current = json!(s2[..s2.len() - KIRO_THINKING_SUFFIX.len()]);
        }
        if let Some(s3) = js_str(&current) {
            return (
                json!(normalize_kiro_upstream_model_id(s3.clone()).unwrap_or(s3)),
                agentic,
                thinking,
            );
        }
    }
    (current, agentic, thinking)
}

/// Port of `resolveKiroModelIntent` (`open-sse/config/kiroConstants.js:121`).
pub fn resolve_kiro_model_intent(model: serde_json::Value) -> Result<serde_json::Value, String> {
    let parsed = osc_parse_suffix(model)?;
    let clean = prop(&parsed, "cleanModel").cloned().unwrap_or(Value::Null);
    let override_v = prop(&parsed, "override").cloned().unwrap_or(Value::Null);
    let (upstream, agentic, thinking) = kiro_model_parts(&clean);
    Ok(json!({
        "model": clean,
        "upstream": upstream,
        "agentic": agentic,
        "thinking": thinking,
        "thinkingOverride": override_v,
    }))
}

/// Port of `applyKiroThinkingOverride` (`open-sse/config/kiroConstants.js:131`).
pub fn apply_kiro_thinking_override(
    body: serde_json::Value,
    r#override: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&r#override) {
        return Ok(body);
    }
    let mode = prop(&r#override, "mode").cloned();
    let mode_is_budget = js_str(&mode.clone().unwrap_or(Value::Null)).as_deref() == Some("budget");
    if mode_is_budget {
        let mut next = js_spread(&body);
        next.shift_remove("output_config");
        next.shift_remove("reasoning_effort");
        next.shift_remove("reasoning");
        let budget = prop(&r#override, "budget")
            .cloned()
            .unwrap_or_else(js_undefined);
        next.insert(
            "thinking".to_string(),
            json!({ "type": "enabled", "budget_tokens": budget }),
        );
        return Ok(Value::Object(next));
    }

    let mut next = js_spread(&body);
    // `body.output_config || {}` — throws on null/undefined body.
    if body.is_null() || is_undef(&body) {
        let kind = if is_undef(&body) { "undefined" } else { "null" };
        return Err(format!(
            "Cannot read properties of {kind} (reading 'output_config')"
        ));
    }
    let base = prop(&body, "output_config")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut oc = js_spread(&base);
    let effort = if js_str(&mode.clone().unwrap_or(Value::Null)).as_deref() == Some("level") {
        prop(&r#override, "level")
            .cloned()
            .unwrap_or_else(js_undefined)
    } else {
        mode.clone().unwrap_or_else(js_undefined)
    };
    oc.insert("effort".to_string(), effort);
    next.insert("output_config".to_string(), Value::Object(oc));
    Ok(Value::Object(next))
}

/// `pickHeader` (kiroConstants.js:444): object-form headers, case-insensitive.
fn pick_header<'a>(headers: &'a Value, name: &str) -> Option<&'a Value> {
    let m = headers.as_object()?;
    let lower = name.to_lowercase();
    m.iter()
        .find(|(k, _)| k.to_lowercase() == lower)
        .map(|(_, v)| v)
}

/// `containsThinkingModeTag` / `containsTagInText` (kiroConstants.js:459-478).
fn contains_tag_in_text(text: &str) -> bool {
    text.contains("<thinking_mode>")
        && (text.contains("<thinking_mode>enabled</thinking_mode>")
            || text.contains("<thinking_mode>interleaved</thinking_mode>"))
}

fn contains_thinking_mode_tag(body: &Value) -> bool {
    let messages = prop(body, "messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for msg in &messages {
        if !js_truthy(msg) {
            continue;
        }
        let role = prop(msg, "role").and_then(js_str);
        if role.as_deref() != Some("system") && role.as_deref() != Some("user") {
            continue;
        }
        match prop(msg, "content") {
            Some(Value::String(s)) if contains_tag_in_text(s) => return true,
            Some(Value::Array(parts)) => {
                for part in parts {
                    if let Some(t) = prop(part, "text").and_then(js_str)
                        && contains_tag_in_text(&t)
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(sys) = prop(body, "system").and_then(js_str)
        && contains_tag_in_text(&sys)
    {
        return true;
    }
    false
}

/// Port of `resolveKiroThinkingBudget` (`open-sse/config/kiroConstants.js:215`).
pub fn resolve_kiro_thinking_budget(
    body: serde_json::Value,
    headers: Option<serde_json::Value>,
    model: Option<String>,
) -> Result<Option<f64>, String> {
    let cfg = osc_extract_thinking(body.clone())?;
    if js_truthy(&cfg) {
        let mode = prop(&cfg, "mode").and_then(js_str).unwrap_or_default();
        if mode == "none" {
            return Ok(None);
        }
        if mode == "level" {
            let level = prop(&cfg, "level").and_then(js_str).unwrap_or_default();
            if level == "disabled" {
                return Ok(None);
            }
        }
        if mode == "budget" {
            let b = prop(&cfg, "budget").map(js_to_number).unwrap_or(f64::NAN);
            return Ok(Some(if b.is_nan() { f64::NAN } else { b }));
        }
        if mode == "level" {
            let level = prop(&cfg, "level").cloned().unwrap_or(Value::Null);
            let budget = osc_effort_to_budget(level)?;
            if is_undefined(&budget) {
                return Ok(Some(KIRO_THINKING_BUDGET_DEFAULT));
            }
            return Ok(Some(js_to_number(&budget)));
        }
        return Ok(Some(KIRO_THINKING_BUDGET_DEFAULT));
    }

    if let Some(h) = &headers
        && js_truthy(h)
        && let Some(beta) = pick_header(h, "anthropic-beta")
        && let Some(beta_s) = js_str(beta)
        && beta_s.to_lowercase().contains("interleaved-thinking")
    {
        return Ok(Some(KIRO_THINKING_BUDGET_DEFAULT));
    }

    if contains_thinking_mode_tag(&body) {
        return Ok(Some(KIRO_THINKING_BUDGET_DEFAULT));
    }

    if let Some(m) = &model
        && !m.is_empty()
    {
        let lower = m.to_lowercase();
        if lower.contains("thinking") || lower.contains("-reason") {
            return Ok(Some(KIRO_THINKING_BUDGET_DEFAULT));
        }
    }

    Ok(None)
}

/// `parseClaudeVersion` (kiroConstants.js:249).
fn parse_claude_version(model: &Value) -> Option<(i64, Option<i64>)> {
    let s = js_str(model)?;
    let normalized = s.to_lowercase().replace('-', ".");
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[/.])claude(?:[/.][a-z]+)*[/.](\d+)(?:[/.](\d+))?(?:[/.]|$)")
            .expect("kiro claude version regex")
    });
    let caps = RE.captures(&normalized)?;
    let major: i64 = caps.get(1)?.as_str().parse().ok()?;
    let minor = caps.get(2).and_then(|m| m.as_str().parse::<i64>().ok());
    Some((major, minor))
}

/// `kiroModelLacksXhigh` (kiroConstants.js:255).
fn kiro_model_lacks_xhigh(model: &Value) -> bool {
    match parse_claude_version(model) {
        None => true,
        Some((major, minor)) => major == 4 && minor.is_some_and(|m| m <= 6),
    }
}

/// The `body?.output_config?.effort ?? body?.reasoning_effort ?? …` extraction
/// shared by `extractKiroEffortLevel` and `extractKiroGptEffortLevel`.
fn kiro_effort_candidate(body: &Value) -> Option<Value> {
    if let Some(oc) = prop(body, "output_config")
        && let Some(e) = prop_nn(oc, "effort")
    {
        return Some(e.clone());
    }
    if let Some(e) = prop_nn(body, "reasoning_effort") {
        return Some(e.clone());
    }
    // `typeof body?.reasoning === "object"` — null counts, primitives don't.
    if let Some(r) = prop(body, "reasoning")
        && (r.is_null() || matches!(r, Value::Object(_) | Value::Array(_)))
        && let Some(e) = prop_nn(r, "effort")
    {
        return Some(e.clone());
    }
    None
}

/// Port of `extractKiroEffortLevel` (`open-sse/config/kiroConstants.js:257`).
pub fn extract_kiro_effort_level(
    body: serde_json::Value,
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let Some(effort) = kiro_effort_candidate(&body) else {
        return Ok(Value::Null);
    };
    let Some(s) = js_str(&effort) else {
        return Ok(Value::Null);
    };
    let normalized = s.to_lowercase();
    let out = if normalized == "none" || normalized == "off" || normalized == "disabled" {
        None
    } else if normalized == "xhigh" {
        Some(if kiro_model_lacks_xhigh(&model) {
            "high"
        } else {
            "xhigh"
        })
    } else if normalized == "max" {
        Some("max")
    } else if normalized == "low" || normalized == "medium" || normalized == "high" {
        Some(normalized.as_str())
    } else {
        None
    };
    Ok(out.map_or(Value::Null, |v| json!(v)))
}

/// `extractKiroGptEffortLevel` (kiroConstants.js:275) — not exported, inlined here.
fn extract_kiro_gpt_effort_level(body: &Value) -> Option<String> {
    let effort = kiro_effort_candidate(body)?;
    let s = js_str(&effort)?;
    let normalized = s.to_lowercase();
    if normalized == "max" {
        Some("xhigh".to_string())
    } else if normalized == "low"
        || normalized == "medium"
        || normalized == "high"
        || normalized == "xhigh"
    {
        Some(normalized)
    } else {
        None
    }
}

/// Port of `buildKiroAdditionalModelRequestFields` (`open-sse/config/kiroConstants.js:286`).
pub fn build_kiro_additional_model_request_fields(
    body: serde_json::Value,
    effort_path: Option<String>,
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // JS default `effortPath = "output_config"` applies on undefined; null and
    // every other non-"reasoning" value take the same branch anyway.
    let path = effort_path.unwrap_or_else(|| "output_config".to_string());
    let is_reasoning = path == "reasoning";
    let effort = if is_reasoning {
        extract_kiro_gpt_effort_level(&body)
    } else {
        match extract_kiro_effort_level(body.clone(), model)? {
            Value::Null => None,
            v => js_str(&v),
        }
    };
    let Some(effort) = effort else {
        return Ok(js_undefined());
    };
    if is_reasoning {
        return Ok(json!({ "reasoning": { "effort": effort } }));
    }
    Ok(json!({
        "thinking": { "type": "adaptive", "display": "summarized" },
        "output_config": { "effort": effort },
    }))
}

/// `/(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)/` on the dash→dot normalized id.
fn is_gpt56(normalized_dots: &str) -> bool {
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)").expect("kiro gpt56 regex")
    });
    RE.is_match(normalized_dots)
}

/// Port of `resolveKiroEffortPath` (`open-sse/config/kiroConstants.js:302`).
pub fn resolve_kiro_effort_path(model: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(s) = js_str(&model) else {
        return Ok(Value::Null);
    };
    let normalized = s.to_lowercase().replace('-', ".");
    if is_gpt56(&normalized) {
        return Ok(json!("reasoning"));
    }
    if !normalized.contains("claude") {
        return Ok(Value::Null);
    }
    let Some((major, minor)) = parse_claude_version(&model) else {
        return Ok(Value::Null);
    };
    let date_suffix_minor = minor.is_some_and(|m| m >= 1000);
    let unsupported = major < 4
        || (major == 4 && (minor.is_none() || minor.is_some_and(|m| m <= 5) || date_suffix_minor));
    if unsupported {
        Ok(Value::Null)
    } else {
        Ok(json!("output_config"))
    }
}

/// Port of `supportsKiroAdditionalModelRequestFields` (`open-sse/config/kiroConstants.js:321`).
pub fn supports_kiro_additional_model_request_fields(
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    Ok(json!(!resolve_kiro_effort_path(model)?.is_null()))
}

/// Port of `usesKiroNativeGptEffort` (`open-sse/config/kiroConstants.js:325`).
pub fn uses_kiro_native_gpt_effort(
    body: serde_json::Value,
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let path = resolve_kiro_effort_path(model)?;
    let is_reasoning = js_str(&path).as_deref() == Some("reasoning");
    Ok(json!(
        is_reasoning && extract_kiro_gpt_effort_level(&body).is_some()
    ))
}

/// Port of `buildKiroAdditionalModelRequestFieldsForModel` (`open-sse/config/kiroConstants.js:330`).
pub fn build_kiro_additional_model_request_fields_for_model(
    body: serde_json::Value,
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let path = resolve_kiro_effort_path(model.clone())?;
    if path.is_null() {
        return Ok(js_undefined());
    }
    let path_str = js_str(&path).unwrap_or_else(|| "output_config".to_string());
    build_kiro_additional_model_request_fields(body, Some(path_str), model)
}

/// Port of `isThinkingEnabled` (`open-sse/config/kiroConstants.js:345`).
pub fn is_thinking_enabled(
    body: serde_json::Value,
    headers: Option<serde_json::Value>,
    model: Option<String>,
) -> Result<bool, String> {
    Ok(resolve_kiro_thinking_budget(body, headers, model)?.is_some())
}

/// Port of `isAgenticModel` (`open-sse/config/kiroConstants.js:357`).
pub fn is_agentic_model(model: String) -> Result<bool, String> {
    Ok(model.ends_with(KIRO_AGENTIC_SUFFIX))
}

/// Port of `stripAgenticSuffix` (`open-sse/config/kiroConstants.js:367`).
pub fn strip_agentic_suffix(model: String) -> Result<String, String> {
    if model.ends_with(KIRO_AGENTIC_SUFFIX) {
        Ok(model[..model.len() - KIRO_AGENTIC_SUFFIX.len()].to_string())
    } else {
        Ok(model)
    }
}

/// Port of `isThinkingModel` (`open-sse/config/kiroConstants.js:384`).
pub fn is_thinking_model(model: String) -> Result<bool, String> {
    Ok(model.ends_with(KIRO_THINKING_SUFFIX))
}

/// Port of `stripThinkingSuffix` (`open-sse/config/kiroConstants.js:394`).
pub fn strip_thinking_suffix(model: String) -> Result<String, String> {
    if model.ends_with(KIRO_THINKING_SUFFIX) {
        Ok(model[..model.len() - KIRO_THINKING_SUFFIX.len()].to_string())
    } else {
        Ok(model)
    }
}

/// Port of `resolveKiroModel` (`open-sse/config/kiroConstants.js:415`).
pub fn resolve_kiro_model(model: String) -> Result<serde_json::Value, String> {
    let (upstream, agentic, thinking) = kiro_model_parts(&json!(model));
    Ok(json!({ "upstream": upstream, "agentic": agentic, "thinking": thinking }))
}

/// Port of `buildThinkingSystemPrefix` (`open-sse/config/kiroConstants.js:436`).
pub fn build_thinking_system_prefix(budget: Option<f64>) -> Result<serde_json::Value, String> {
    // `Math.max(1, Math.min(32000, Number(budget) || KIRO_THINKING_BUDGET_DEFAULT))`
    let n = budget.unwrap_or(f64::NAN);
    let raw = if n != 0.0 && !n.is_nan() {
        n
    } else {
        KIRO_THINKING_BUDGET_DEFAULT
    };
    let safe = raw.clamp(1.0, 32000.0);
    Ok(json!(format!(
        "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>{}</max_thinking_length>",
        number_to_string(safe)
    )))
}

// ---------------------------------------------------------------------------
// open-sse/config/models.js
// ---------------------------------------------------------------------------

/// Port of `getModelInfo` (`open-sse/config/models.js:11`).
/// `MODEL_INFO` is an empty object, so the result is always the default merge.
pub fn get_model_info(_model_id: serde_json::Value) -> Result<serde_json::Value, String> {
    Ok(json!({ "type": ["chat"], "contextWindow": 200000 }))
}

// ---------------------------------------------------------------------------
// open-sse/config/providers.js
// ---------------------------------------------------------------------------

/// `OLLAMA_LOCAL_DEFAULT_HOST` (providers.js:5).
const OLLAMA_LOCAL_DEFAULT_HOST: &str = "http://localhost:11434";

/// Port of `resolveOllamaLocalHost` (`open-sse/config/providers.js:7`).
pub fn resolve_ollama_local_host(
    credentials: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `credentials?.providerSpecificData?.baseUrl?.trim()`
    let raw = (|| -> Result<Option<String>, String> {
        let Some(psd) = prop(&credentials, "providerSpecificData") else {
            return Ok(None);
        };
        let Some(base) = prop_nn(psd, "baseUrl") else {
            return Ok(None);
        };
        if base.is_null() || is_undef(base) {
            return Ok(None);
        }
        match js_str(base) {
            Some(s) => Ok(Some(s)),
            // `baseUrl?.trim()` on a non-string primitive/object → TypeError.
            None => Err(
                "credentials?.providerSpecificData?.baseUrl?.trim is not a function".to_string(),
            ),
        }
    })()?;
    let trimmed = raw.map(|s| js_trim(&s).to_string());
    let chosen = match trimmed {
        Some(t) if !t.is_empty() => t,
        _ => OLLAMA_LOCAL_DEFAULT_HOST.to_string(),
    };
    // `.replace(/\/$/, "")` — strips a single trailing slash.
    let out = chosen
        .strip_suffix('/')
        .map(str::to_string)
        .unwrap_or(chosen);
    Ok(json!(out))
}

/// `XIAOMI_TOKENPLAN_REGIONS` / `XIAOMI_TOKENPLAN_DEFAULT_REGION` —
/// `PROVIDERS["xiaomi-tokenplan"].transport.regions` /
/// `.transport.defaultRegion` (open-sse/providers/registry/xiaomi-tokenplan.js:31-38).
fn xiaomi_regions() -> (&'static str, &'static str, &'static str) {
    ("sgp", "cn", "ams")
}

const XIAOMI_REGION_URLS: [(&str, &str); 3] = [
    ("sgp", "https://token-plan-sgp.xiaomimimo.com/v1"),
    ("cn", "https://token-plan-cn.xiaomimimo.com/v1"),
    ("ams", "https://token-plan-ams.xiaomimimo.com/v1"),
];

/// Port of `resolveXiaomiTokenplanBaseUrl` (`open-sse/config/providers.js:16`).
pub fn resolve_xiaomi_tokenplan_base_url(
    credentials: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = xiaomi_regions();
    let region = prop(&credentials, "providerSpecificData")
        .and_then(|psd| prop_nn(psd, "region"))
        .and_then(js_str);
    let url = region
        .as_deref()
        .and_then(|r| XIAOMI_REGION_URLS.iter().find(|(k, _)| *k == r))
        .map(|(_, u)| *u)
        .unwrap_or(XIAOMI_REGION_URLS[0].1);
    Ok(json!(url))
}

// ---------------------------------------------------------------------------
// open-sse/config/runtimeConfig.js
// ---------------------------------------------------------------------------

/// `RETRY_CONFIG.delayMs` (runtimeConfig.js:121-124).
const RETRY_DELAY_MS: f64 = 2000.0;

/// Port of `resolveRetryEntry` (`open-sse/config/runtimeConfig.js:136`).
pub fn resolve_retry_entry(entry: serde_json::Value) -> Result<serde_json::Value, String> {
    // `entry == null` — null or undefined.
    if entry.is_null() || is_undef(&entry) {
        return Ok(json!({ "attempts": 0, "delayMs": js_num_value(RETRY_DELAY_MS) }));
    }
    // `typeof entry === "number"` — $num markers count as numbers.
    if as_number(&entry).is_some() {
        return Ok(json!({
            "attempts": js_number(js_to_number(&entry)),
            "delayMs": js_num_value(RETRY_DELAY_MS),
        }));
    }
    // Object/array/primitive branch: `entry.attempts || 0`,
    // `entry.delayMs != null ? entry.delayMs : RETRY_CONFIG.delayMs`.
    let attempts = prop(&entry, "attempts")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!(0));
    let delay = prop_nn(&entry, "delayMs")
        .cloned()
        .unwrap_or_else(|| js_num_value(RETRY_DELAY_MS));
    Ok(json!({ "attempts": attempts, "delayMs": delay }))
}

// ---------------------------------------------------------------------------
// open-sse/config/ttsModels.js — TTS_MODELS_CONFIG embedded as data.
// ---------------------------------------------------------------------------

static TTS_CONFIG: LazyLock<Value> = LazyLock::new(|| {
    // Embedded verbatim from open-sse/config/ttsModels.js `TTS_MODELS_CONFIG`
    // (dumped via the module's own exports; pure data, no functions).
    serde_json::from_str(include_str!("tts_models_config.json"))
        .expect("embedded tts_models_config.json must be valid JSON")
});

/// Port of `getTtsVoicesForModel` (`open-sse/config/ttsModels.js:224`).
pub fn get_tts_voices_for_model(
    provider: serde_json::Value,
    model_id: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let cfg = prop(&TTS_CONFIG, &js_prop_key(&provider));
    let Some(cfg) = cfg else {
        return Ok(Value::Null);
    };
    let voices = prop(cfg, "voices").filter(|v| js_truthy(v));
    let Some(voices) = voices else {
        return Ok(Value::Null);
    };
    let model_key = js_prop_key(&model_id);
    let found = voices
        .as_object()
        .and_then(|m| m.get(&model_key))
        .filter(|v| js_truthy(v))
        .cloned()
        .or_else(|| prop(cfg, "allVoices").filter(|v| js_truthy(v)).cloned());
    Ok(found.unwrap_or(Value::Null))
}

/// Port of `buildTtsProviderModels` (`open-sse/config/ttsModels.js:231`).
pub fn build_tts_provider_models() -> Result<serde_json::Value, String> {
    let mut entries = Map::new();
    if let Some(obj) = TTS_CONFIG.as_object() {
        for (provider, cfg) in obj {
            if let Some(models) = prop(cfg, "models").filter(|v| js_truthy(v)) {
                entries.insert(format!("{provider}-tts-models"), models.clone());
            }
            if let Some(all_voices) = prop(cfg, "allVoices").filter(|v| js_truthy(v)) {
                entries.insert(format!("{provider}-tts-voices"), all_voices.clone());
            }
            if let Some(defaults) = prop(cfg, "defaults").filter(|v| js_truthy(v)) {
                entries.insert(provider.clone(), defaults.clone());
            }
        }
    }
    // Keep openai/openrouter tts-voices keys pointing at the full voice lists.
    if let Some(openai) = prop(&TTS_CONFIG, "openai")
        && let Some(v) = prop(openai, "allVoices").filter(|x| js_truthy(x))
    {
        entries.insert("openai-tts-voices".to_string(), v.clone());
    }
    if let Some(openrouter) = prop(&TTS_CONFIG, "openrouter")
        && let Some(v) = prop(openrouter, "allVoices").filter(|x| js_truthy(x))
    {
        entries.insert("openrouter-tts-voices".to_string(), v.clone());
    }
    Ok(Value::Object(entries))
}
