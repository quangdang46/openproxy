#![forbid(unsafe_code)]

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value, json};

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

/// `obj?.key` — boxed reads on primitives miss; never throws.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// JS `Set` membership (SameValueZero) for plain JSON: primitives by
/// value (`NaN` equals `NaN`), objects/arrays by identity — distinct
/// values never compare equal, `null` equals `null`.
fn set_has(set: &[Value], v: &Value) -> bool {
    set.iter().any(|s| same_value_zero(s, v))
}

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
        // Arrays/objects are reference types — two distinct JSON values
        // are never the same object.
        _ => false,
    }
}

fn set_add(set: &mut Vec<Value>, v: Value) {
    if !set_has(set, &v) {
        set.push(v);
    }
}

// ---- public types -------------------------------------------------------------

/// One routable model entry — the JS `{ id, name, hidden }` shape.
/// `id`/`name` keep their JSON type (the original echoes whatever the
/// catalog carried, including numbers and objects).
#[derive(Debug, Clone, PartialEq)]
pub struct RoutableModel {
    pub id: Value,
    pub name: Value,
    pub hidden: bool,
}

impl RoutableModel {
    /// The JS-shaped result object (key order matches the original).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone());
        m.insert("name".into(), self.name.clone());
        m.insert("hidden".into(), Value::Bool(self.hidden));
        Value::Object(m)
    }
}

/// `catalog.rawConfigs` in the typed domain.
#[derive(Debug, Clone, Copy)]
pub enum RawConfigs<'a> {
    /// JS `Map` semantics: `.keys()` yields the string keys in
    /// insertion order; iteration yields `[key, cfg]` pairs.
    Map(&'a Map<String, Value>),
    /// JS `Array` semantics: `.keys()` yields numeric indices
    /// `0..len`; iteration yields the elements, each destructured as
    /// `[key, cfg]`.
    Entries(&'a [Value]),
}

/// The `catalog` argument of `routableQoderModels`.
#[derive(Debug, Default, Clone, Copy)]
pub struct QoderCatalog<'a> {
    /// `catalog.models` — absent/`None` models JS `undefined`/falsy.
    pub models: Option<&'a [Value]>,
    /// `catalog.rawConfigs` — absent/`None` models JS
    /// `undefined`/falsy.
    pub raw_configs: Option<RawConfigs<'a>>,
}

// ---- exports ------------------------------------------------------------------

/// `isQoderPat(token)` — `typeof token === "string" &&
/// token.startsWith("pt-")`. Non-string tokens return `false` in JS;
/// the typed `&str` signature cannot express them.
pub fn is_qoder_pat(token: &str) -> bool {
    token.starts_with("pt-")
}

/// `QODER_STATIC_MODEL_CONFIGS` — only `display_name` is read by the
/// router (snapshot of `open-sse/shared/qoder/constants.js`).
const STATIC_CONFIGS: &[(&str, &str)] = &[("smodel", "Sonus"), ("cmodel", "Cantus")];

/// `routableQoderModels(catalog)`.
///
/// `None` (falsy catalog) → `[]`. Otherwise the static fallbacks are
/// emitted unless their id already appears in the catalog keys, then
/// model entries, then raw-config entries.
pub fn routable_qoder_models(catalog: Option<&QoderCatalog>) -> Result<Vec<RoutableModel>, String> {
    let Some(cat) = catalog else {
        return Ok(Vec::new());
    };
    routable_inner(cat.models, cat.raw_configs)
}

fn routable_inner(
    models: Option<&[Value]>,
    raw_configs: Option<RawConfigs>,
) -> Result<Vec<RoutableModel>, String> {
    // catalogKeys = new Set([...models.map(m => m?.id),
    //   ...(rawConfigs ? [...rawConfigs.keys()] : [])])
    let mut catalog_keys: Vec<Value> = Vec::new();
    if let Some(models) = models {
        for m in models {
            if let Some(id) = safe_prop(m, "id") {
                set_add(&mut catalog_keys, id.clone());
            }
        }
    }
    if let Some(rc) = raw_configs {
        match rc {
            RawConfigs::Map(map) => {
                for k in map.keys() {
                    set_add(&mut catalog_keys, Value::String(k.clone()));
                }
            }
            RawConfigs::Entries(entries) => {
                for i in 0..entries.len() {
                    set_add(&mut catalog_keys, json!(i as f64));
                }
            }
        }
    }

    let mut out: Vec<RoutableModel> = Vec::new();
    let mut seen: Vec<Value> = Vec::new();

    // Static fallback keys first (Object.entries order: smodel, cmodel).
    for (key, display_name) in STATIC_CONFIGS {
        let key_v = Value::String((*key).to_string());
        if set_has(&seen, &key_v) || set_has(&catalog_keys, &key_v) {
            continue;
        }
        seen.push(key_v.clone());
        out.push(RoutableModel {
            id: key_v,
            name: Value::String((*display_name).to_string()),
            hidden: false,
        });
    }

    // `for (const m of catalog.models || [])`
    if let Some(models) = models {
        for m in models {
            let Some(id) = safe_prop(m, "id").filter(|v| js_truthy(v)) else {
                continue;
            };
            let id = (*id).clone();
            if set_has(&seen, &id) {
                continue;
            }
            seen.push(id.clone());
            // `name: m.name || m.id`
            let name = match safe_prop(m, "name") {
                Some(n) if js_truthy(n) => n.clone(),
                _ => id.clone(),
            };
            out.push(RoutableModel {
                id,
                name,
                hidden: false,
            });
        }
    }

    // `for (const [key, cfg] of catalog.rawConfigs || [])`
    if let Some(rc) = raw_configs {
        // Each item destructures as `[key, cfg]`.
        let pairs: Vec<(Value, Value)> = match rc {
            RawConfigs::Map(map) => map
                .iter()
                .map(|(k, v)| (Value::String(k.clone()), v.clone()))
                .collect(),
            RawConfigs::Entries(entries) => entries
                .iter()
                .map(destructure_pair)
                .collect::<Result<Vec<_>, _>>()?,
        };
        for (key, cfg) in pairs {
            if !js_truthy(&key) || set_has(&seen, &key) {
                continue;
            }
            seen.push(key.clone());
            // `name: cfg?.display_name || key`
            let name = match safe_prop(&cfg, "display_name") {
                Some(d) if js_truthy(d) => d.clone(),
                _ => key.clone(),
            };
            out.push(RoutableModel {
                id: key,
                name,
                hidden: true,
            });
        }
    }

    Ok(out)
}

/// `const [key, cfg] = item` destructuring for a `RawConfigs::Entries`
/// element — JS array destructuring also iterates strings (first two
/// code points become `key`/`cfg`); numbers/booleans/null/objects are
/// not iterable and raise `.for is not iterable`.
fn destructure_pair(item: &Value) -> Result<(Value, Value), String> {
    match item {
        Value::Array(pair) => Ok((
            pair.first().cloned().unwrap_or(Value::Null),
            pair.get(1).cloned().unwrap_or(Value::Null),
        )),
        Value::String(s) => {
            let mut chars = s.chars();
            Ok((
                chars
                    .next()
                    .map(|c| Value::String(c.to_string()))
                    .unwrap_or(Value::Null),
                chars
                    .next()
                    .map(|c| Value::String(c.to_string()))
                    .unwrap_or(Value::Null),
            ))
        }
        _ => Err(".for is not iterable".to_string()),
    }
}

// ---- ported engine section ----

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
fn js_truthy_value(v: &Value) -> bool {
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
            .is_some_and(|s| s.parse::<i128>().map(|n| n != 0).unwrap_or(true)),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// `obj.key` / `obj?.key` — boxed reads on primitives miss; never throws.
fn safe_prop_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `SameValueZero` for `Set.has`/`Set.add`/`new Set([...])`.
fn same_value_zero_value(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => js_values::js::string_units(a) == js_values::js::string_units(b),
        ("number", "number") => {
            let (x, y) = (
                js_values::js::as_number(a).unwrap_or(f64::NAN),
                js_values::js::as_number(b).unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        ("undefined", "undefined") => true,
        ("boolean", "boolean") => a == b,
        ("bigint", "bigint") => {
            marker(a, "$bigint").and_then(|m| m.as_str())
                == marker(b, "$bigint").and_then(|m| m.as_str())
        }
        ("object", "object") => {
            if a.is_null() || b.is_null() {
                return a.is_null() && b.is_null();
            }
            match (
                marker(a, "$aliasproto").and_then(|m| m.as_str()),
                marker(b, "$aliasproto").and_then(|m| m.as_str()),
            ) {
                (Some(x), Some(y)) => x == y,
                _ => false,
            }
        }
        _ => false,
    }
}

fn set_has_value(set: &[Value], v: &Value) -> bool {
    set.iter().any(|s| same_value_zero_value(s, v))
}

fn set_add_value(set: &mut Vec<Value>, v: Value) {
    if !set_has_value(set, &v) {
        set.push(v);
    }
}

// ---- iteration / callable probes --------------------------------------------

/// Whether `v` has a callable `.map` (Array and TypedArray markers do).
fn has_map_fn(v: &Value) -> bool {
    matches!(v, Value::Array(_)) || marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some()
}

/// Whether `v` has a callable `.keys` returning an iterator
/// (Map/Set/Array/TypedArray markers do).
fn has_keys_fn(v: &Value) -> bool {
    matches!(v, Value::Array(_))
        || marker(v, "$map").is_some()
        || marker(v, "$set").is_some()
        || marker(v, "$bytes").is_some()
        || marker(v, "$buffer").is_some()
}

/// The `<desc> is not iterable (cannot read property Symbol(Symbol.iterator))`
/// message for a truthy non-iterable `X || []` operand.
fn not_iterable_msg(v: &Value) -> String {
    let desc = match js_typeof(v) {
        "number" => format!(
            "number {}",
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        ),
        "boolean" => format!(
            "boolean {}",
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
        ),
        "bigint" => "bigint".to_string(),
        _ => "object".to_string(), // plain objects, Date, etc.
    };
    format!("{desc} is not iterable (cannot read property Symbol(Symbol.iterator))")
}

/// `for (const x of expr)` — returns items or the V8-style error string.
fn for_of_items(v: &Value) -> Result<Vec<Value>, String> {
    match js_typeof(v) {
        "string" => {
            // for..of iterates CODE POINTS; every item is a string → all
            // downstream `?.id`/destructure reads skip or yield chars.
            // Represent each code point as its own string value.
            let units = js_values::js::string_units(v).unwrap_or_default();
            let mut items = Vec::new();
            let mut i = 0;
            while i < units.len() {
                let cp_len = if (0xD800..0xDC00).contains(&units[i])
                    && i + 1 < units.len()
                    && (0xDC00..0xE000).contains(&units[i + 1])
                {
                    2
                } else {
                    1
                };
                items.push(js_values::js::utf16_string(&units[i..i + cp_len]));
                i += cp_len;
            }
            Ok(items)
        }
        "object" => {
            if v.is_null() {
                return Err(not_iterable_msg(v));
            }
            if let Value::Array(items) = v {
                return Ok(items.clone());
            }
            if let Some(set) = marker(v, "$set") {
                return Ok(set.as_array().cloned().unwrap_or_default());
            }
            if let Some(map) = marker(v, "$map") {
                // Map iterates [key, value] entry arrays.
                return Ok(map
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|entry| {
                        let pair = entry.as_array().cloned().unwrap_or_default();
                        Value::Array(vec![
                            pair.first()
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined),
                            pair.get(1)
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined),
                        ])
                    })
                    .collect());
            }
            if let Some(bytes) = marker(v, "$bytes").or_else(|| marker(v, "$buffer")) {
                // TypedArray/Buffer iterate byte numbers.
                return Ok(bytes
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|b| {
                        js_values::js::number(js_values::js::as_number(&b).unwrap_or(f64::NAN))
                    })
                    .collect());
            }
            Err(not_iterable_msg(v))
        }
        _ => Err(not_iterable_msg(v)),
    }
}

/// `X || []` operand resolution: falsy → empty array.
fn or_empty(v: Option<&Value>) -> Value {
    match v {
        Some(x) if js_truthy_value(x) => x.clone(),
        _ => Value::Array(Vec::new()),
    }
}

/// `.map(m => m?.id)` over `(catalog.models || [])` — the catalogKeys half.
/// Returns Err("(catalog.models || []).map is not a function") when the
/// operand lacks a callable map.
fn models_map_ids(models: &Value) -> Result<Vec<Value>, String> {
    if !has_map_fn(models) {
        return Err(
            "(catalog.models || []).map is not a function or its return value is not iterable"
                .into(),
        );
    }
    // Array → per-item m?.id; TypedArray → per-byte m?.id (undefined).
    let items = match models {
        Value::Array(a) => a.clone(),
        _ => marker(models, "$bytes")
            .or_else(|| marker(models, "$buffer"))
            .and_then(|b| b.as_array())
            .cloned()
            .unwrap_or_default(),
    };
    Ok(items
        .iter()
        .map(|m| {
            safe_prop_value(m, "id")
                .cloned()
                .unwrap_or_else(js_values::js::undefined)
        })
        .collect())
}

/// `[...catalog.rawConfigs.keys()]` — the catalogKeys half.
fn raw_configs_keys(raw_configs: &Value) -> Result<Vec<Value>, String> {
    const ERR: &str =
        "catalog.rawConfigs.keys is not a function or its return value is not iterable";
    if !has_keys_fn(raw_configs) {
        return Err(ERR.into());
    }
    match raw_configs {
        Value::Array(a) => Ok((0..a.len())
            .map(|i| js_values::js::number(i as f64))
            .collect()),
        _ => {
            if let Some(map) = marker(raw_configs, "$map") {
                // Map.keys() → key iterator.
                return Ok(map
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|entry| {
                        entry
                            .as_array()
                            .and_then(|p| p.first())
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined)
                    })
                    .collect());
            }
            if let Some(set) = marker(raw_configs, "$set") {
                // Set.keys() → values iterator.
                return Ok(set.as_array().cloned().unwrap_or_default());
            }
            // TypedArray.keys() → index iterator.
            let n = marker(raw_configs, "$bytes")
                .or_else(|| marker(raw_configs, "$buffer"))
                .and_then(|b| b.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Ok((0..n).map(|i| js_values::js::number(i as f64)).collect())
        }
    }
}

/// `const [key, cfg] = item` destructuring — returns (key, cfg) or the
/// ".for is not iterable" V8 error for non-iterable items.
fn destructure_pair_value(item: &Value) -> Result<(Value, Value), String> {
    const ERR: &str = ".for is not iterable";
    // String iteration yields code points — first two become key/cfg.
    let units = js_values::js::string_units(item);
    if let Some(units) = units {
        let mut chars = Vec::new();
        let mut i = 0;
        while i < units.len() && chars.len() < 2 {
            let cp_len = if (0xD800..0xDC00).contains(&units[i])
                && i + 1 < units.len()
                && (0xDC00..0xE000).contains(&units[i + 1])
            {
                2
            } else {
                1
            };
            chars.push(js_values::js::utf16_string(&units[i..i + cp_len]));
            i += cp_len;
        }
        return Ok((
            chars
                .first()
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
            chars
                .get(1)
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
        ));
    }
    match js_typeof(item) {
        "object" => {
            if item.is_null() {
                return Err(ERR.into());
            }
            if let Value::Array(pair) = item {
                return Ok((
                    pair.first()
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                    pair.get(1)
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                ));
            }
            if let Some(set) = marker(item, "$set") {
                let vals = set.as_array().cloned().unwrap_or_default();
                return Ok((
                    vals.first()
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                    vals.get(1)
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                ));
            }
            if let Some(map) = marker(item, "$map") {
                // `const [key, cfg] = map` — the Map iterator yields entry
                // arrays, so key/cfg are the FIRST TWO entries themselves.
                let entries = map.as_array().cloned().unwrap_or_default();
                return Ok((
                    entries
                        .first()
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                    entries
                        .get(1)
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                ));
            }
            if marker(item, "$bytes").is_some() || marker(item, "$buffer").is_some() {
                return Err(ERR.into()); // byte number is not iterable
            }
            Err(ERR.into())
        }
        _ => Err(ERR.into()),
    }
}

// ---- exports ----------------------------------------------------------------

/// `isQoderPat(token)` — `typeof token === "string" && token.startsWith("pt-")`.
pub fn is_qoder_pat_value(token: Value) -> Result<Value, String> {
    let is_pat = match js_typeof(&token) {
        "string" => {
            let units = js_values::js::string_units(&token).unwrap_or_default();
            units.starts_with(&[b'p' as u16, b't' as u16, b'-' as u16])
        }
        _ => false,
    };
    Ok(Value::Bool(is_pat))
}

/// `QODER_STATIC_MODEL_CONFIGS` — only `display_name` is read by the router.
const STATIC_CONFIGS_ENGINE: &[(&str, &str)] = &[("smodel", "Sonus"), ("cmodel", "Cantus")];

/// `routableQoderModels(catalog)`.
pub fn routable_qoder_models_value(catalog: Value) -> Result<Value, String> {
    routable_qoder_models_inner(catalog).map_err(|e| format!("TypeError: {e}"))
}

fn routable_qoder_models_inner(catalog: Value) -> Result<Value, String> {
    if !js_truthy_value(&catalog) {
        return Ok(Value::Array(Vec::new()));
    }

    let models_operand = or_empty(safe_prop_value(&catalog, "models"));
    let raw_configs_present = safe_prop_value(&catalog, "rawConfigs");
    let raw_configs_operand = or_empty(raw_configs_present);

    // catalogKeys = new Set([...models.map(m=>m?.id),
    //   ...(rawConfigs ? [...rawConfigs.keys()] : [])])
    let mut catalog_keys: Vec<Value> = Vec::new();
    for id in models_map_ids(&models_operand)? {
        set_add_value(&mut catalog_keys, id);
    }
    if raw_configs_present.is_some_and(js_truthy) {
        for k in raw_configs_keys(&raw_configs_operand)? {
            set_add_value(&mut catalog_keys, k);
        }
    }

    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<Value> = Vec::new();

    // Static fallback keys first (Object.entries order: smodel, cmodel).
    for (key, display_name) in STATIC_CONFIGS_ENGINE {
        let key_v = Value::String((*key).to_string());
        if !js_truthy_value(&key_v)
            || set_has_value(&seen, &key_v)
            || set_has_value(&catalog_keys, &key_v)
        {
            continue;
        }
        set_add_value(&mut seen, key_v.clone());
        let mut obj = Map::new();
        obj.insert("id".into(), key_v);
        obj.insert("name".into(), Value::String((*display_name).to_string()));
        obj.insert("hidden".into(), Value::Bool(false));
        out.push(Value::Object(obj));
    }

    // `for (const m_ENGINE of catalog.models || [])`
    for m in for_of_items(&models_operand)? {
        let id = safe_prop_value(&m, "id");
        let Some(id_ref) = id.filter(|v| js_truthy_value(v)) else {
            continue;
        };
        let id = (*id_ref).clone();
        if set_has_value(&seen, &id) {
            continue;
        }
        set_add_value(&mut seen, id.clone());
        // `name: m.name || m.id`
        let name = match safe_prop_value(&m, "name") {
            Some(n) if js_truthy_value(n) => n.clone(),
            _ => id.clone(),
        };
        let mut obj = Map::new();
        obj.insert("id".into(), id.clone());
        obj.insert("name".into(), name);
        obj.insert("hidden".into(), Value::Bool(false));
        out.push(Value::Object(obj));
    }

    // `for (const [key, cfg] of catalog.rawConfigs || [])`
    for item in for_of_items(&raw_configs_operand)? {
        let (key, cfg) = destructure_pair_value(&item)?;
        if !js_truthy_value(&key) || set_has_value(&seen, &key) {
            continue;
        }
        set_add_value(&mut seen, key.clone());
        // `name: cfg?.display_name || key`
        let name = match safe_prop_value(&cfg, "display_name") {
            Some(d) if js_truthy_value(d) => d.clone(),
            _ => key.clone(),
        };
        let mut obj = Map::new();
        obj.insert("id".into(), key);
        obj.insert("name".into(), name);
        obj.insert("hidden".into(), Value::Bool(true));
        out.push(Value::Object(obj));
    }

    Ok(Value::Array(out))
}
