//! The Rust port of `src/sse/services/antigravityQuota.js`.
//!
//! Two pure exports are ported: `getAntigravityModelFamily` and
//! `getAntigravityModelQuota`. `clearAntigravityStrikes`,
//! `getAntigravityQuotaCache`, `refreshAntigravityQuota` and
//! `handleAntigravityQuotaError` stay not-wired: they mutate the module-level
//! `quotaCache`/`strikeCounts`/`strikeBlocks`/`lastRefreshAt`/`inflightRefresh`
//! Maps, call `resolveConnectionProxyConfig`/`getAntigravityUsage` (network)
//! and return Promises — none of which cross the wire.
//!
//! Fidelity notes:
//! - `Date.now()` inside `getAntigravityModelQuota` reads
//!   `pinned::now_ms()` (see `src/port/pinned.rs`).
//! - `new Date(v).getTime()` uses the V8 date parser in `src/port/time.rs`;
//!   a BigInt `resetAt` throws the V8 TypeError, like the original.
//! - JS string indexing is UTF-16 (`src/utf16.rs`); property lookups compare
//!   keys in UTF-16 units so lone-surrogate strings still match.

mod pinned;
mod time;

use serde_json::{Map, Value};

use js_values::utf16;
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

/// `obj[key]` for the JSON-representable subset, with `key` in UTF-16 units:
/// objects answer own properties (keys compared as UTF-16 so lone surrogates
/// match), arrays answer `"length"` and canonical indices, like JS.
fn prop(v: &Value, key: &[u16]) -> Option<Value> {
    match v {
        Value::Object(o) => o
            .iter()
            .find(|(k, _)| k.encode_utf16().eq(key.iter().copied()))
            .map(|(_, v)| v.clone()),
        Value::Array(items) => {
            if key == utf16::units("length").as_slice() {
                return Some(js_values::js::number(items.len() as f64));
            }
            // Canonical array index: ASCII digits, no leading zeros (except
            // "0" itself), value < 2^32-1.
            let is_digit = |u: &u16| *u >= b'0' as u16 && *u <= b'9' as u16;
            let all_digits = !key.is_empty() && key.iter().all(is_digit);
            let value = key.iter().fold(0u64, |n, u| {
                n.saturating_mul(10)
                    .saturating_add(u.saturating_sub(b'0' as u16) as u64)
            });
            let canonical =
                all_digits && (key.len() == 1 || key[0] != b'0' as u16) && value < u32::MAX as u64;
            if canonical {
                return items.get(value as usize).cloned();
            }
            None
        }
        _ => None,
    }
}

/// JS whitespace set shared by `\s`, `trim()` and the regex `\s*$`.
const JS_WS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_ws(u: u16) -> bool {
    JS_WS.contains(&u)
}

/// JS `String.prototype.trim()` on UTF-16 units.
fn js_trim(units: &[u16]) -> Vec<u16> {
    let start = units
        .iter()
        .position(|u| !is_js_ws(*u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_js_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    units[start..end.max(start)].to_vec()
}

/// `String(v)` for the object/array subset that `new Date(v)` can reach through
/// ToPrimitive — arrays join with ",", the rest print their JS tag.
fn js_object_to_string(v: &Value) -> String {
    match v {
        Value::Array(items) => {
            let mut out = String::new();
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if !is_nullish(x) {
                    out.push_str(&match js_typeof(x) {
                        "string" => String::from_utf16_lossy(
                            &js_values::js::string_units(x).unwrap_or_default(),
                        ),
                        "number" => js_values::js::number_to_string(
                            js_values::js::as_number(x).unwrap_or(f64::NAN),
                        ),
                        "boolean" => {
                            if matches!(x, Value::Bool(true)) {
                                "true".into()
                            } else {
                                "false".into()
                            }
                        }
                        "bigint" => marker(x, "$bigint")
                            .and_then(|b| b.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        _ => js_object_to_string_nested(x),
                    });
                }
            }
            out
        }
        _ => js_object_to_string_nested(v),
    }
}

fn js_object_to_string_nested(v: &Value) -> String {
    if marker(v, "$date").is_some() {
        // String(dateObj) is a locale string; only reached nested in arrays.
        return "Invalid Date".into();
    }
    if marker(v, "$map").is_some() {
        return "[object Map]".into();
    }
    if marker(v, "$set").is_some() {
        return "[object Set]".into();
    }
    if let Some(b) = marker(v, "$bigint").and_then(|b| b.as_str()) {
        return b.to_string();
    }
    if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
        let bytes = marker(v, "$bytes")
            .or_else(|| marker(v, "$buffer"))
            .and_then(|b| b.as_array())
            .cloned()
            .unwrap_or_default();
        return bytes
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
            .join(",");
    }
    "[object Object]".into()
}

/// `new Date(v).getTime()` → epoch ms, NaN when invalid. BigInt throws.
fn js_date_get_time(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "number" => Ok(time::time_clip(
            js_values::js::as_number(v).unwrap_or(f64::NAN),
        )),
        "string" => Ok(time::js_date_parse_units(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "undefined" => Ok(f64::NAN),
        "object" => {
            if v.is_null() {
                return Ok(0.0);
            }
            if let Some(n) = js_values::js::as_number(v) {
                return Ok(time::time_clip(n));
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(time::js_date_parse_units(&units));
            }
            if let Some(d) = marker(v, "$date").and_then(|d| d.as_str()) {
                return Ok(if d == "Invalid" {
                    f64::NAN
                } else {
                    time::js_date_parse_str(d)
                });
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Cannot convert a BigInt value to a number".into());
            }
            // Other objects → ToPrimitive → string → parse.
            Ok(time::js_date_parse_str(&js_object_to_string(v)))
        }
        _ => Ok(f64::NAN),
    }
}

/// `remainingPercentage` as a JS number, including the corpus's
/// `{"$num": "-5"}` framing for ordinary finite numbers (which
/// `js_values::js::as_number` does not accept — it only knows the
/// NaN/Infinity/-0 markers). `None` when not a JS number at all.
fn rp_number(v: &Value) -> Option<f64> {
    js_values::js::as_number(v).or_else(|| {
        marker(v, "$num")
            .and_then(|s| s.as_str())
            .and_then(|s| s.parse::<f64>().ok())
    })
}

/// `{...c, resetMs}`: own enumerable string-keyed props of `c` plus `resetMs`.
fn spread_with_reset_ms(c: &Value, reset_ms: f64) -> Value {
    let mut out = Map::new();
    match c {
        Value::Object(o) => {
            for (k, v) in o {
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Array(items) => {
            // {...[a,b]} → {"0":a,"1":b}; "length" is non-enumerable.
            for (i, v) in items.iter().enumerate() {
                out.insert(i.to_string(), v.clone());
            }
        }
        _ => {}
    }
    out.insert("resetMs".into(), js_values::js::number(reset_ms));
    Value::Object(out)
}

/// Port of `getAntigravityModelFamily` (`src/sse/services/antigravityQuota.js:55`).
pub fn get_antigravity_model_family_value(
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // if (!model || typeof model !== "string") return null;
    if !js_truthy(&model) || js_typeof(&model) != "string" {
        return Ok(Value::Null);
    }
    let units = js_values::js::string_units(&model).unwrap_or_default();
    // (model.includes("/") ? model.slice(model.indexOf("/") + 1) : model).toLowerCase()
    let clean_units = match utf16::index_of(&units, &utf16::units("/"), 0) {
        Some(i) => utf16::slice(&units, i + 1, units.len()),
        None => utf16::slice(&units, 0, units.len()),
    };
    let clean = clean_units.to_lowercase();
    let cu = clean.as_str();
    if cu.starts_with("claude-") || cu.starts_with("gpt-") || cu == "claude" {
        return Ok(Value::String("claude_gpt".into()));
    }
    if (cu.starts_with("gemini-") && cu.contains("argon")) || cu == "gemini_argon" {
        return Ok(Value::String("gemini_argon".into()));
    }
    if (cu.starts_with("gemini-") && !cu.contains("image")) || cu == "gemini" {
        return Ok(Value::String("gemini".into()));
    }
    Ok(Value::Null)
}

/// Port of `getAntigravityModelQuota` (`src/sse/services/antigravityQuota.js:75`).
pub fn get_antigravity_model_quota_value(
    quotas: serde_json::Value,
    model: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // if (!quotas || typeof quotas !== "object" || !model) return null;
    if !js_truthy(&quotas) || js_typeof(&quotas) != "object" || !js_truthy(&model) {
        return Ok(Value::Null);
    }

    // cleanModel units: strip "provider/" prefix, trailing "(...)" group, trim.
    let clean_units: Vec<u16> = if js_typeof(&model) == "string" {
        let units = js_values::js::string_units(&model).unwrap_or_default();
        let after_prefix = match utf16::index_of(&units, &utf16::units("/"), 0) {
            Some(i) => utf16::slice(&units, i + 1, units.len()),
            None => utf16::slice(&units, 0, units.len()),
        };
        let up = utf16::units(&after_prefix);
        // .replace(/\([^()]+\)\s*$/, ""): the only possible match runs from the
        // LAST "(" to the end — every earlier "(" either has a paren inside its
        // [^()]+ span or leaves non-space after its ")".
        let mut end = up.len();
        while end > 0 && is_js_ws(up[end - 1]) {
            end -= 1;
        }
        let mut stripped: &[u16] = &up[..end];
        if end > 0
            && up[end - 1] == b')' as u16
            && let Some(open) = up[..end - 1].iter().rposition(|u| *u == b'(' as u16)
        {
            let inner = &up[open + 1..end - 1];
            if !inner.is_empty() && !inner.iter().any(|u| *u == b')' as u16 || *u == b'(' as u16) {
                stripped = &up[..open];
            }
        }
        js_trim(stripped)
    } else {
        Vec::new()
    };

    // getAntigravityModelFamily(cleanModel) — pass the real string so lone
    // surrogates survive into the family checks.
    let family_v = get_antigravity_model_family_value(js_values::js::utf16_string(&clean_units))?;
    let family = family_v.as_str().map(|s| s.to_string());

    // candidates: direct entry, tier aliases, family summary buckets.
    let mut candidates: Vec<Value> = Vec::new();
    let mut push_prop = |key: &[u16]| {
        if let Some(v) = prop(&quotas, key) {
            candidates.push(v);
        }
    };
    push_prop(&clean_units);
    let is = |s: &str| clean_units == utf16::units(s);
    if is("gemini-4-argon") {
        push_prop(&utf16::units("gemini-4-argon-high"));
    }
    if is("claude-sonnet-5-5") {
        push_prop(&utf16::units("claude-sonnet-5-5-high"));
    }
    if is("claude-opus-5-5") {
        push_prop(&utf16::units("claude-opus-5-5-high"));
    }
    if is("gemini-3.8-flash") {
        push_prop(&utf16::units("gemini-3.8-flash-medium"));
    }
    if is("gemini-3.7-flash") {
        push_prop(&utf16::units("gemini-3.7-flash-medium"));
    }
    if is("gemini-3.6-flash") {
        push_prop(&utf16::units("gemini-3.6-flash-medium"));
    }
    match family.as_deref() {
        Some("claude_gpt") => {
            push_prop(&utf16::units("claude_gpt_session"));
            push_prop(&utf16::units("claude_gpt_weekly"));
        }
        Some("gemini_argon") => {
            push_prop(&utf16::units("gemini_argon_session"));
            push_prop(&utf16::units("gemini_argon_weekly"));
            // Ultra plans: argon shares the main Gemini bucket.
            let no_argon = prop(&quotas, &utf16::units("gemini_argon_session"))
                .is_none_or(|v| !js_truthy(&v))
                && prop(&quotas, &utf16::units("gemini_argon_weekly"))
                    .is_none_or(|v| !js_truthy(&v));
            if no_argon {
                push_prop(&utf16::units("gemini_session"));
                push_prop(&utf16::units("gemini_weekly"));
            }
        }
        Some("gemini") => {
            push_prop(&utf16::units("gemini_session"));
            push_prop(&utf16::units("gemini_weekly"));
        }
        _ => {}
    }

    if candidates.is_empty() {
        return Ok(Value::Null);
    }

    // const now = Date.now();
    let now = pinned::now_ms();

    // Exhausted buckets: object with numeric remainingPercentage <= 0 and an
    // unexpired (or absent) resetAt.
    let mut exhausted: Vec<(Value, f64)> = Vec::new();
    for c in &candidates {
        // c && typeof c === "object" && typeof c.remainingPercentage === "number"
        if !js_truthy(c) || js_typeof(c) != "object" {
            continue;
        }
        let Some(rp) = prop(c, &utf16::units("remainingPercentage")) else {
            continue;
        };
        // JS `!(rp <= 0)`: NaN and positives skip; zero/negatives proceed.
        let Some(rp_num) = rp_number(&rp) else {
            continue;
        };
        if rp_num.is_nan() || rp_num > 0.0 {
            continue;
        }
        match prop(c, &utf16::units("resetAt")) {
            Some(ra) if js_truthy(&ra) => {
                let reset_ms = js_date_get_time(&ra)?;
                if reset_ms > now {
                    exhausted.push((spread_with_reset_ms(c, reset_ms), reset_ms));
                }
            }
            _ => exhausted.push((spread_with_reset_ms(c, 0.0), 0.0)),
        }
    }

    if !exhausted.is_empty() {
        // exhausted.sort((a, b) => b.resetMs - a.resetMs) — stable.
        js_values::js::sort(&mut exhausted, |a, b| b.1 - a.1);
        let (primary, _) = &exhausted[0];
        let hundred = Value::from(1000);
        // primary.used ?? 1000 / primary.total ?? 1000 — nullish only.
        let used = match prop(primary, &utf16::units("used")) {
            Some(v) if !is_nullish(&v) => v,
            _ => hundred.clone(),
        };
        let total = match prop(primary, &utf16::units("total")) {
            Some(v) if !is_nullish(&v) => v,
            _ => hundred,
        };
        // resetAt: primary.resetAt — may be absent → JS undefined marker.
        let reset_at =
            prop(primary, &utf16::units("resetAt")).unwrap_or_else(js_values::js::undefined);
        // displayName || cleanModel — falsy → cleanModel (real string).
        let display_name = match prop(primary, &utf16::units("displayName")) {
            Some(v) if js_truthy(&v) => v,
            _ => js_values::js::utf16_string(&clean_units),
        };
        let mut out = Map::new();
        out.insert("used".into(), used);
        out.insert("total".into(), total);
        out.insert("remainingPercentage".into(), Value::from(0));
        out.insert("resetAt".into(), reset_at);
        out.insert("displayName".into(), display_name);
        return Ok(Value::Object(out));
    }

    // Most constrained available bucket: lowest remainingPercentage, stable.
    let mut valid: Vec<&Value> = candidates
        .iter()
        .filter(|c| {
            js_truthy(c)
                && js_typeof(c) == "object"
                && prop(c, &utf16::units("remainingPercentage"))
                    .is_some_and(|v| rp_number(&v).is_some())
        })
        .collect();
    if valid.is_empty() {
        return Ok(Value::Null);
    }
    js_values::js::sort(&mut valid, |a, b| {
        let na = prop(a, &utf16::units("remainingPercentage"))
            .and_then(|v| rp_number(&v))
            .unwrap_or(f64::NAN);
        let nb = prop(b, &utf16::units("remainingPercentage"))
            .and_then(|v| rp_number(&v))
            .unwrap_or(f64::NAN);
        na - nb
    });
    Ok(valid[0].clone())
}

// ---- typed wrappers (from former lib.rs) ----
// JS-semantics scaffold. Typed API delegates to the graduated
// plain dependency (`port.rs` uses `crate::js` helpers).
//
// Errors carry the JS message verbatim (`Err(String)`); test
// comparison is modulo the `TypeError: ` prefix and int/float
// normalization.

/// `get_antigravity_model_family` — delegates to the graduated `port::` implementation.
pub fn get_antigravity_model_family(model: &Value) -> Result<Value, String> {
    get_antigravity_model_family_value(model.clone())
}

/// `get_antigravity_model_quota` — delegates to the graduated `port::` implementation.
pub fn get_antigravity_model_quota(quotas: &Value, model: &Value) -> Result<Value, String> {
    get_antigravity_model_quota_value(quotas.clone(), model.clone())
}
