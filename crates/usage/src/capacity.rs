//! Capacity-adapter config/strategy shaping and history-strip planning (indices into the message list; the rebuild stays JS-side). `augmentModelsWithCapacityAdapter` stays JS-side (needs per-model capabilities).

use serde_json::{Map, Value};

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` for the marker-carrying wire values.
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

/// JS truthiness for wire values (marker-aware).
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

/// JS null/undefined.
fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss (JS boxes
/// primitives). Fixed field names never collide with `Object.prototype`
/// members.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `v?.key` — nullish → undefined; otherwise same as safe_prop.
fn opt_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if is_nullish(v) {
        None
    } else {
        safe_prop(v, key)
    }
}

/// UTF-16-unit equality against an ASCII literal.
fn units_is(u: &[u16], s: &str) -> bool {
    u.len() == s.len() && u.iter().copied().eq(s.encode_utf16())
}

/// `v === "literal"` for string literals (unit-faithful for `$utf16`).
fn is_str(v: &Value, s: &str) -> bool {
    js_values::js::string_units(v).is_some_and(|u| units_is(&u, s))
}

/// `String(v)` — enough fidelity for the coercions this module performs.
fn js_to_string(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "undefined".into(),
        "object" => {
            if v.is_null() {
                "null".into()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$date").is_some() {
                "Invalid Date".into()
            } else if marker(v, "$map").is_some() {
                "[object Map]".into()
            } else if marker(v, "$set").is_some() {
                "[object Set]".into()
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .unwrap_or_default()
                    .to_string()
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                bytes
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
                    .join(",")
            } else {
                match v {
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
                    Value::Object(_) => "[object Object]".into(),
                    _ => unreachable!(),
                }
            }
        }
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        }
        "boolean" => matches!(v, Value::Bool(true)).to_string(),
        "string" => String::from_utf16_lossy(&js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => unreachable!(),
    }
}

/// `ToNumber` for the JSON-representable subset (needed for
/// `contextWindow * 0.8 * 4` — strings/arrays/bools coerce).
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else if marker(v, "$date").is_some() {
                marker(v, "$date")
                    .and_then(|d| d.as_str())
                    .and_then(iso_to_epoch_ms)
                    .unwrap_or(f64::NAN)
            } else {
                js_str_to_number(&js_to_string(v))
            }
        }
        "number" => js_values::js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => js_str_to_number(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "bigint" => f64::NAN,
        _ => f64::NAN,
    }
}

/// JS `ToNumber(string)`: the whole trimmed string must be a valid literal.
/// Trimming uses the JS `\s` set (incl. U+FEFF, excl. U+0085) — applied on
/// UTF-16 units so lone surrogates can't corrupt the check.
fn js_str_to_number(s: &str) -> f64 {
    const JS_WS: &[u16] = &[
        0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
        0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
        0xfeff,
    ];
    let units: Vec<u16> = s.encode_utf16().collect();
    let is_ws = |u: u16| JS_WS.contains(&u);
    let start = units.iter().position(|u| !is_ws(*u)).unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    let t = String::from_utf16_lossy(&units[start..end.max(start)]);
    if t.is_empty() {
        return 0.0;
    }
    // JS accepts "Infinity" (exact case), hex 0x, binary 0b, octal 0o.
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(h) = t.strip_prefix(prefix) {
            if !h.is_empty() && h.chars().all(|c| c.is_digit(radix)) {
                return u128::from_str_radix(h, radix)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN);
            }
            return f64::NAN;
        }
    }
    if is_js_decimal_literal(&t) {
        t.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

fn is_js_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

/// `Date#toISOString()` → epoch ms, or `'Invalid'` → NaN.
fn iso_to_epoch_ms(s: &str) -> Option<f64> {
    if s == "Invalid" {
        return None;
    }
    // Minimal ISO-8601 parse: YYYY-MM-DD[T ]HH:MM:SS[.sss][Z|±HH:MM].
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |i: usize, n: usize| -> Option<i64> {
        let slice = s.get(i..i + n)?;
        if slice.bytes().all(|c| c.is_ascii_digit()) {
            slice.parse().ok()
        } else {
            None
        }
    };
    let year = num(0, 4)?;
    if b.get(4) != Some(&b'-') {
        return None;
    }
    let month = num(5, 2)?;
    if b.get(7) != Some(&b'-') {
        return None;
    }
    let day = num(8, 2)?;
    if !(b.get(10) == Some(&b'T') || b.get(10) == Some(&b' ')) {
        return None;
    }
    let hour = num(11, 2)?;
    if b.get(13) != Some(&b':') {
        return None;
    }
    let minute = num(14, 2)?;
    if b.get(16) != Some(&b':') {
        return None;
    }
    let second = num(17, 2)?;
    // Fractional seconds.
    let mut idx = 19;
    let mut frac_ms = 0.0f64;
    if b.get(idx) == Some(&b'.') {
        idx += 1;
        let start = idx;
        let mut digits = 0usize;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
            digits += 1;
        }
        if digits == 0 {
            return None;
        }
        let frac = s.get(start..idx)?.parse::<f64>().ok()?;
        frac_ms = frac / 10f64.powi(digits as i32) * 1000.0;
    }
    // Timezone.
    let mut tz_min = 0i64;
    match b.get(idx) {
        Some(b'Z') => idx += 1,
        Some(b'+') | Some(b'-') => {
            let sign = if b[idx] == b'-' { -1i64 } else { 1i64 };
            if idx + 6 > b.len() || b[idx + 3] != b':' {
                return None;
            }
            let th = s.get(idx + 1..idx + 3)?.parse::<i64>().ok()?;
            let tm = s.get(idx + 4..idx + 6)?.parse::<i64>().ok()?;
            tz_min = sign * (th * 60 + tm);
            idx += 6;
        }
        _ => return None,
    }
    if idx != b.len() {
        return None;
    }
    // Days-from-civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + minute * 60 + second - tz_min * 60;
    Some(secs as f64 * 1000.0 + frac_ms)
}

/// `SameValueZero` — for the `seen` Set in `getCapacityAdapterModels`.
/// Objects/arrays always compare by identity in JS; through the wire each
/// occurrence is a distinct value, so object-typed values never dedupe
/// (JSON inputs cannot express shared references anyway).
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("number", "number") => {
            let (x, y) = (
                js_values::js::as_number(a).unwrap_or(f64::NAN),
                js_values::js::as_number(b).unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        ("string", "string") => {
            let (x, y) = (
                js_values::js::string_units(a).unwrap_or_default(),
                js_values::js::string_units(b).unwrap_or_default(),
            );
            x == y
        }
        ("bigint", "bigint") => {
            marker(a, "$bigint").and_then(|m| m.as_str())
                == marker(b, "$bigint").and_then(|m| m.as_str())
        }
        ("undefined", "undefined") => true,
        // Remaining reachable pairs (caller never passes two object-typed
        // values): booleans, null, and mismatched types.
        _ => a == b,
    }
}

// ---- config helpers --------------------------------------------------------------

const CAPABILITY_KEYS: &[&str] = &["vision", "pdf", "audioInput", "videoInput"];
const HARD_CAPS: &[&str] = &["vision", "pdf", "audioInput", "videoInput"];
const DEFAULT_FALLBACK_MODEL: &str = "oc/mimo-v2.6-flash-free";
const LEGACY_FALLBACK_MODEL: &str = "oc/mimo-v2.5-free";
const CHARS_PER_TOKEN: f64 = 4.0;
const HEAD_KEEP: usize = 6;

/// `upgradeLegacyModel(m)` — strict `===` string check.
fn upgrade_legacy_model(m: &Value) -> Value {
    if is_str(m, LEGACY_FALLBACK_MODEL) {
        Value::String(DEFAULT_FALLBACK_MODEL.into())
    } else {
        m.clone()
    }
}

/// `entry.map(upgradeLegacyModel).filter(Boolean)` on an array.
fn map_upgrade_filter(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .map(upgrade_legacy_model)
        .filter(js_truthy)
        .collect()
}

/// `normalizeCapEntry(entry)` → `{enabled, roundRobin, models}`.
fn normalize_cap_entry(entry: &Value) -> Value {
    if let Value::Array(items) = entry {
        // Legacy array form: always enabled, fallback strategy.
        // `e?.model || e` — nullish e yields e itself (then filtered).
        let models: Vec<Value> = items
            .iter()
            .map(|e| {
                let m = opt_prop(e, "model").filter(|v| js_truthy(v));
                upgrade_legacy_model(m.unwrap_or(e))
            })
            .filter(js_truthy)
            .collect();
        let mut out = Map::new();
        out.insert("enabled".into(), Value::Bool(true));
        out.insert("roundRobin".into(), Value::Bool(false));
        out.insert("models".into(), Value::Array(models));
        return Value::Object(out);
    }
    // `entry && typeof entry === "object"` — functions can't cross the wire;
    // `$aliasproto` (Object.prototype) IS an object.
    if js_truthy(entry) && js_typeof(entry) == "object" {
        // `entry.enabled !== false` — only literal false disables.
        let enabled = !matches!(safe_prop(entry, "enabled"), Some(Value::Bool(false)));
        let round_robin = opt_prop(entry, "roundRobin").is_some_and(js_truthy);
        let models = match opt_prop(entry, "models") {
            Some(Value::Array(items)) => map_upgrade_filter(items),
            _ => Vec::new(),
        };

        let mut out = Map::new();
        out.insert("enabled".into(), Value::Bool(enabled));
        out.insert("roundRobin".into(), Value::Bool(round_robin));
        out.insert("models".into(), Value::Array(models));
        return Value::Object(out);
    }
    let mut out = Map::new();
    out.insert("enabled".into(), Value::Bool(false));
    out.insert("roundRobin".into(), Value::Bool(false));
    out.insert("models".into(), Value::Array(Vec::new()));
    Value::Object(out)
}

/// Whether a wire `Value::Object` is a codec marker (class instance /
/// special value) rather than a plain JS object. Single-key `$`-markers
/// expose no real own props to `obj[cap]` lookups.
fn is_marker_object(v: &Value) -> bool {
    let Some(o) = v.as_object() else {
        return false;
    };
    if o.len() != 1 {
        return false;
    }
    let Some(k) = o.keys().next() else {
        return false;
    };
    matches!(
        k.as_str(),
        "$undefined"
            | "$utf16"
            | "$num"
            | "$bigint"
            | "$date"
            | "$bytes"
            | "$buffer"
            | "$map"
            | "$set"
            | "$aliasproto"
            | "$utf16obj"
    )
}

/// `settings?.capacityAdapter?.[cap]`.
///
/// `cap === "__proto__"` is special: EVERY non-nullish JS value resolves
/// `["__proto__"]` to a prototype object (Object/Array/String/Number/Map/…
/// `.prototype`), which `normalizeCapEntry` treats as an enabled entry —
/// so any non-nullish `capacityAdapter` yields the default-model pool.
/// Other caps: plain objects → own prop; arrays → canonical index;
/// everything else → undefined (marker/class instances expose no such
/// props; other `Object.prototype` members are functions → normalize →
/// disabled, same as a miss).
fn capacity_adapter_entry(settings: &Value, cap: &str) -> Option<Value> {
    let adapter = opt_prop(settings, "capacityAdapter")?;
    if is_nullish(adapter) {
        return None;
    }
    // Own property wins — including an own "__proto__" data property
    // (defineProperty), which shadows the prototype-chain lookup.
    if let Value::Object(_) = adapter {
        if !is_marker_object(adapter)
            && let Some(o) = adapter.as_object()
            && let Some(v) = o.get(cap)
        {
            return Some(v.clone());
        }
    } else if let Value::Array(items) = adapter
        && let Some(i) = canonical_index_str(cap)
        && let Some(v) = items.get(i)
    {
        return Some(v.clone());
    }
    if cap == "__proto__" {
        return Some(serde_json::json!({ "$aliasproto": "__proto__" }));
    }
    match adapter {
        Value::Object(_) if !is_marker_object(adapter) => None, // own-prop miss → proto members are functions → disabled
        _ => None,
    }
}

/// `ToString(ToUint32(k)) === k && ToUint32(k) !== 2^32-1` on a String key.
fn canonical_index_str(key: &str) -> Option<usize> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    (n < u32::MAX as u64).then_some(n as usize)
}

fn cap_config(settings: &Value, cap: &str) -> Value {
    normalize_cap_entry(&capacity_adapter_entry(settings, cap).unwrap_or(Value::Null))
}

fn entry_field<'a>(entry: &'a Value, key: &str) -> Option<&'a Value> {
    safe_prop(entry, key)
}

fn entry_enabled(entry: &Value) -> bool {
    matches!(entry_field(entry, "enabled"), Some(Value::Bool(true)))
}

fn entry_round_robin(entry: &Value) -> bool {
    entry_field(entry, "roundRobin").is_some_and(js_truthy)
}

fn entry_models(entry: &Value) -> &[Value] {
    match entry_field(entry, "models") {
        Some(Value::Array(items)) => items,
        _ => &[],
    }
}

// ---- getCapacityAdapterConfig -------------------------------------------------------

/// `getCapacityAdapterConfig(cap, settings)`.
pub fn get_capacity_adapter_config(cap: Value, settings: Value) -> Result<Value, String> {
    let cap_key = js_to_string(&cap);
    let mut entry = cap_config(&settings, &cap_key);
    if entry_enabled(&entry) && entry_models(&entry).is_empty() {
        // `{ ...entry, models: [DEFAULT_FALLBACK_MODEL] }` — models keeps its
        // position (3rd key) since it already exists on entry.
        if let Value::Object(o) = &mut entry {
            o.insert(
                "models".into(),
                Value::Array(vec![Value::String(DEFAULT_FALLBACK_MODEL.into())]),
            );
        }
    }
    Ok(entry)
}

// ---- getCapacityAdapterModels ---------------------------------------------------------

/// The `models` pool `getCapacityAdapterConfig` exposes for an entry:
/// enabled pools with no models fall back to `[DEFAULT_FALLBACK_MODEL]`.
fn config_pool(entry: &Value) -> Vec<Value> {
    let models = entry_models(entry);
    if entry_enabled(entry) && models.is_empty() {
        vec![Value::String(DEFAULT_FALLBACK_MODEL.into())]
    } else {
        models.to_vec()
    }
}

/// `getCapacityAdapterModels(settings)` — enabled pools in CAPABILITY_KEYS
/// order, deduped by SameValueZero (primitives only; objects never dedupe —
/// see `same_value_zero`).
pub fn get_capacity_adapter_models(settings: Value) -> Result<Value, String> {
    let mut seen: Vec<Value> = Vec::new();
    let mut models: Vec<Value> = Vec::new();
    for cap in CAPABILITY_KEYS {
        let entry = cap_config(&settings, cap);
        if !entry_enabled(&entry) {
            continue;
        }
        for m in config_pool(&entry) {
            if js_typeof(&m) == "object" && !m.is_null() {
                // Object/array/marker values are distinct JS objects per
                // occurrence through the wire — never dedupe.
                models.push(m.clone());
                continue;
            }
            if !seen.iter().any(|s| same_value_zero(s, &m)) {
                seen.push(m.clone());
                models.push(m.clone());
            }
        }
    }
    Ok(Value::Array(models))
}

// ---- getCapacityAdapterStrategy ---------------------------------------------------------

/// `getCapacityAdapterStrategy(cap, settings)`.
pub fn get_capacity_adapter_strategy(cap: Value, settings: Value) -> Result<Value, String> {
    let cap_key = js_to_string(&cap);
    let entry = cap_config(&settings, &cap_key);
    let s = if entry_enabled(&entry) && entry_round_robin(&entry) {
        "round-robin"
    } else {
        "fallback"
    };
    Ok(Value::String(s.into()))
}

// ---- getActiveAdapterStrategy ---------------------------------------------------------------

/// `[...(requiredCapabilities || [])]` — JS spread iteration.
/// Strings iterate code points; Set → values; Map → `[k,v]` entries;
/// non-iterables throw `(<expr>) is not iterable`.
fn spread_values(v: &Value) -> Result<Vec<Value>, String> {
    if is_nullish(v) {
        return Ok(Vec::new()); // `|| []` already applied by caller guard
    }
    match js_typeof(v) {
        "string" => {
            // [...str] iterates code points (surrogate pairs combine; lone
            // surrogates yield themselves — both degrade to non-cap strings
            // here, so UTF-16-unit iteration is equivalent for filtering).
            let units = js_values::js::string_units(v).unwrap_or_default();
            let mut out = Vec::new();
            let mut i = 0;
            while i < units.len() {
                let u = units[i];
                if (0xD800..0xDC00).contains(&u) && i + 1 < units.len() {
                    let v2 = units[i + 1];
                    if (0xDC00..0xE000).contains(&v2) {
                        let cp = 0x10000 + (((u as u32 - 0xD800) << 10) | (v2 as u32 - 0xDC00));
                        if let Some(c) = char::from_u32(cp) {
                            out.push(Value::String(c.to_string()));
                        }
                        i += 2;
                        continue;
                    }
                }
                out.push(js_values::js::utf16_string(&[u]));
                i += 1;
            }
            Ok(out)
        }
        "object" => {
            if let Value::Array(items) = v {
                return Ok(items.clone());
            }
            if marker(v, "$set").is_some() {
                return Ok(marker(v, "$set")
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default());
            }
            if marker(v, "$map").is_some() {
                // Map iteration yields [k, v] entry arrays (already pairs).
                return Ok(marker(v, "$map")
                    .and_then(|m| m.as_array())
                    .cloned()
                    .unwrap_or_default());
            }
            if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                // TypedArray/Buffer iterate byte numbers.
                return Ok(marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default());
            }
            Err("TypeError: (requiredCapabilities || []) is not iterable".into())
        }
        _ => Err("TypeError: (requiredCapabilities || []) is not iterable".into()),
    }
}

/// `HARD_CAPS.has(c)` — SameValueZero against the 4 capability strings.
fn hard_caps_has(c: &Value) -> bool {
    if js_typeof(c) != "string" {
        return false;
    }
    let units = js_values::js::string_units(c).unwrap_or_default();
    HARD_CAPS.iter().any(|k| units_is(&units, k))
}

/// `getActiveAdapterStrategy(requiredCapabilities, settings)`.
pub fn get_active_adapter_strategy(
    required_capabilities: Value,
    settings: Value,
) -> Result<Value, String> {
    // `...(requiredCapabilities || [])` — falsy → empty array.
    let iter_src = if js_truthy(&required_capabilities) {
        required_capabilities
    } else {
        Value::Array(Vec::new())
    };
    let spread = spread_values(&iter_src)?;
    let hard: Vec<Value> = spread.into_iter().filter(hard_caps_has).collect();
    for cap in &hard {
        let cap_key = js_to_string(cap);
        let entry = cap_config(&settings, &cap_key);
        // `getCapacityAdapterConfig` injects the default model into every
        // enabled pool, so `models.length === 0` can only happen when
        // disabled — the length check is subsumed by `!enabled`.
        if !entry_enabled(&entry) {
            continue;
        }
        let strategy = if entry_enabled(&entry) && entry_round_robin(&entry) {
            "round-robin"
        } else {
            "fallback"
        };
        return Ok(Value::String(strategy.into()));
    }
    Ok(Value::String("fallback".into()))
}

// ---- stripHistoryForContext ---------------------------------------------------------------

/// `m?.role` — optional-chain read (nullish → undefined, never throws).
fn msg_role(m: &Value) -> Option<Value> {
    opt_prop(m, "role").cloned()
}

fn role_is(role: Option<&Value>, names: &[&str]) -> bool {
    role.and_then(js_values::js::string_units)
        .is_some_and(|u| names.iter().any(|n| units_is(&u, n)))
}

/// `contentOf(m)` = `m.content ?? m.parts` — throws on nullish m with the
/// V8 message naming 'content'.
fn content_of(m: &Value) -> Result<Value, String> {
    if m.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'content')".into());
    }
    if is_undef(m) {
        return Err("TypeError: Cannot read properties of undefined (reading 'content')".into());
    }
    let content = opt_prop(m, "content");
    match content {
        Some(c) if !is_nullish(c) => Ok(c.clone()),
        _ => Ok(opt_prop(m, "parts").cloned().unwrap_or(Value::Null)),
    }
}

/// `blockLength(content)`.
fn block_length(content: &Value) -> f64 {
    if js_typeof(content) == "string" {
        return js_values::js::string_units(content)
            .map(|u| u.len() as f64)
            .unwrap_or(0.0);
    }
    if let Value::Array(items) = content {
        return items
            .iter()
            .map(|b| {
                let text = opt_prop(b, "text");
                match text {
                    Some(t) if js_typeof(t) == "string" => js_values::js::string_units(t)
                        .map(|u| u.len() as f64)
                        .unwrap_or(0.0),
                    _ => 50.0,
                }
            })
            .sum();
    }
    0.0
}

/// `stripHistoryForContext(body, contextWindow)` — returns `null` when the
/// original returns `body` unchanged, else `{"key","indices"}`.
pub fn strip_history_for_context(body: Value, context_window: Value) -> Result<Value, String> {
    // `Array.isArray(body.messages)` — the FIRST property read throws on
    // nullish body.
    if body.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'messages')".into());
    }
    if is_undef(&body) {
        return Err("TypeError: Cannot read properties of undefined (reading 'messages')".into());
    }
    let mut key: Option<&'static str> = None;
    let mut arr: &[Value] = &[];
    for k in ["messages", "input", "contents"] {
        if let Some(Value::Array(items)) = safe_prop(&body, k) {
            key = Some(k);
            arr = items;
            break;
        }
    }
    let Some(key) = key else {
        return Ok(Value::Null);
    };
    if arr.is_empty() {
        return Ok(Value::Null);
    }

    // Partition with arr indices: systemMsgs / rest.
    let mut system_idx: Vec<usize> = Vec::new();
    let mut rest_idx: Vec<usize> = Vec::new();
    for (i, m) in arr.iter().enumerate() {
        let role = msg_role(m);
        if role_is(role.as_ref(), &["system", "developer"]) {
            system_idx.push(i);
        } else {
            rest_idx.push(i);
        }
    }
    if rest_idx.is_empty() {
        return Ok(Value::Null);
    }

    // Last assistant position within rest (JS scans from the end; i = -1
    // when none → older empty → return body).
    let mut split: Option<usize> = None;
    for pos in (0..rest_idx.len()).rev() {
        let role = msg_role(&arr[rest_idx[pos]]);
        if role_is(role.as_ref(), &["assistant", "model"]) {
            split = Some(pos);
            break;
        }
    }
    let Some(split) = split else {
        return Ok(Value::Null);
    };
    let older_idx: Vec<usize> = rest_idx[..=split].to_vec();
    let tail_idx: Vec<usize> = rest_idx[split + 1..].to_vec();
    if older_idx.is_empty() {
        return Ok(Value::Null);
    }

    // budgetChars = (contextWindow || 200000) * 0.8 * 4.
    // A truthy BigInt contextWindow makes `*` throw in JS before any
    // contentOf evaluation — replicate that ordering.
    let cw = if js_truthy(&context_window) {
        context_window
    } else {
        js_values::js::number(200000.0)
    };
    if js_typeof(&cw) == "bigint" {
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    let budget_chars = js_to_number(&cw) * 0.8 * CHARS_PER_TOKEN;

    // headKept = older.slice(0, HEAD_KEEP); total over system+headKept+tail.
    // contentOf is evaluated in JS concat order: system, head, tail.
    let head_len = older_idx.len().min(HEAD_KEEP);
    let mut head_idx: Vec<usize> = older_idx[..head_len].to_vec();

    let mut total = 0.0;
    for &ix in &system_idx {
        total += block_length(&content_of(&arr[ix])?);
    }
    let mut head_lens: Vec<f64> = Vec::with_capacity(head_idx.len());
    for &ix in &head_idx {
        let l = block_length(&content_of(&arr[ix])?);
        head_lens.push(l);
        total += l;
    }
    for &ix in &tail_idx {
        total += block_length(&content_of(&arr[ix])?);
    }

    // Drop head turns from the end while over budget.
    while total > budget_chars && !head_idx.is_empty() {
        total -= head_lens.pop().unwrap();
        head_idx.pop();
    }

    if head_idx.len() == older_idx.len() {
        return Ok(Value::Null);
    }

    let mut indices: Vec<Value> = Vec::new();
    for ix in system_idx
        .iter()
        .chain(head_idx.iter())
        .chain(tail_idx.iter())
    {
        indices.push(js_values::js::number(*ix as f64));
    }
    let mut out = Map::new();
    out.insert("key".into(), Value::String(key.into()));
    out.insert("indices".into(), Value::Array(indices));
    Ok(Value::Object(out))
}
