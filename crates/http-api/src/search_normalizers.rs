// submodule of `search` (from `rust/search-handlers/src/port/normalizers.rs`)
use serde_json::Value;
use serde_json::map::Map;

use js_values::js;
use js_values::utf16;

use crate::search_pinned as pinned;

pub(super) const UNDEF: fn() -> Value = js::undefined;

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
            if js::string_units(v).is_some() {
                "string"
            } else if js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if js::is_undefined(v) {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn is_undef(v: &Value) -> bool {
    js::is_undefined(v)
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(
                    bytes
                        .iter()
                        .map(|b| {
                            js::as_number(b)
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
                        .encode_utf16()
                        .collect(),
                )
            } else {
                match v {
                    Value::Array(items) => {
                        let mut out = String::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            if !is_nullish(x) {
                                out.push_str(&js_to_string(x));
                            }
                        }
                        Some(out.encode_utf16().collect())
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            js::number_to_string(js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "string" => Some(js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

fn js_to_string(v: &Value) -> String {
    js_to_string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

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
    // ECMA-262 StringNumericLiteral: [+-]? "Infinity" (the "Infinity" literal,
    // not a recorded case value).
    let (neg, body) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t.as_str())
    };
    if body == "Infinity" {
        return if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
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

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() && b.is_sign_negative() {
            -0.0
        } else {
            0.0
        };
    }
    a.max(b)
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        };
    }
    a.min(b)
}

// ---- property access ---------------------------------------------------------

/// `a.b` — throws the JS TypeError on null/undefined receivers.
fn prop(v: &Value, key: &str) -> Result<Value, String> {
    match js_typeof(v) {
        "undefined" => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        "object" => {
            if v.is_null() {
                return Err(format!(
                    "TypeError: Cannot read properties of null (reading '{key}')"
                ));
            }
            if let Value::Array(a) = v {
                if key == "length" {
                    return Ok(js::number(a.len() as f64));
                }
                if let Ok(i) = key.parse::<usize>()
                    && i.to_string() == key
                    && i < a.len()
                {
                    return Ok(a[i].clone());
                }
                return Ok(UNDEF());
            }
            Ok(v.as_object()
                .and_then(|o| o.get(key))
                .cloned()
                .unwrap_or_else(UNDEF))
        }
        "string" => {
            if key == "length" {
                return Ok(js::number(
                    js::string_units(v).map(|u| u.len()).unwrap_or(0) as f64,
                ));
            }
            Ok(UNDEF())
        }
        _ => Ok(UNDEF()),
    }
}

/// `a?.b` — nullish receiver yields undefined without throwing.
fn prop_opt(v: &Value, key: &str) -> Result<Value, String> {
    if is_nullish(v) {
        Ok(UNDEF())
    } else {
        prop(v, key)
    }
}

/// `a?.[i]` — nullish yields undefined; strings index UTF-16 units.
fn idx_opt(v: &Value, i: usize) -> Result<Value, String> {
    if is_nullish(v) {
        return Ok(UNDEF());
    }
    if js_typeof(v) == "string" {
        let units = js::string_units(v).unwrap_or_default();
        return Ok(units
            .get(i)
            .map(|&u| js::utf16_string(&[u]))
            .unwrap_or_else(UNDEF));
    }
    Ok(match v {
        Value::Array(a) => a.get(i).cloned().unwrap_or_else(UNDEF),
        Value::Object(o) => o.get(&i.to_string()).cloned().unwrap_or_else(UNDEF),
        _ => UNDEF(),
    })
}

/// `.length` as a value: strings count UTF-16 units, arrays their length,
/// everything else `undefined` (callers only reach this on truthy values).
fn js_len(v: &Value) -> Value {
    match js_typeof(v) {
        "string" => js::number(js::string_units(v).map(|u| u.len()).unwrap_or(0) as f64),
        "object" => {
            if let Value::Array(a) = v {
                js::number(a.len() as f64)
            } else {
                UNDEF()
            }
        }
        _ => UNDEF(),
    }
}

/// `a || b` — returns the operand, preserving type.
fn js_or(v: Value, f: Value) -> Value {
    if js_truthy(&v) { v } else { f }
}

/// `a ?? b`.
fn js_coalesce(v: Value, f: Value) -> Value {
    if is_nullish(&v) { f } else { v }
}

fn js_str_eq(v: &Value, lit: &str) -> bool {
    js_typeof(v) == "string"
        && js::string_units(v).is_some_and(|u| u == lit.encode_utf16().collect::<Vec<u16>>())
}

fn is_array(v: &Value) -> bool {
    matches!(v, Value::Array(_))
}

/// `arr.join(sep)` — null/undefined elements become "".
fn js_array_join(arr: &[Value], sep: &str) -> String {
    arr.iter()
        .map(|x| {
            if is_nullish(x) {
                String::new()
            } else {
                js_to_string(x)
            }
        })
        .collect::<Vec<_>>()
        .join(sep)
}

/// `encodeURIComponent(s)` for a JS string value.
fn encode_uri_component(v: &Value) -> Result<String, String> {
    let units = js::string_units(v)
        .ok_or_else(|| "TypeError: The \"string\" argument must be of type string".to_string())?;
    let s = String::from_utf16(&units).map_err(|_| "URIError: URI malformed".to_string())?;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let unreserved = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

/// Howard Hinnant's civil-from-days + `toISOString()` for an epoch-ms value.
fn epoch_to_iso(ms: f64) -> Result<String, String> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err("RangeError: Invalid time value".into());
    }
    let ms_i = ms.trunc() as i64;
    let days = ms_i.div_euclid(86_400_000);
    let rem = ms_i.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3_600_000;
    let mm = rem % 3_600_000 / 60_000;
    let ss = rem % 60_000 / 1_000;
    let fff = rem % 1_000;
    let ystr = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Ok(format!(
        "{ystr}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{fff:03}Z"
    ))
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn now_iso() -> Result<String, String> {
    epoch_to_iso(pinned::now_ms())
}

// ---- makeResult ---------------------------------------------------------------

fn units_starts_with(units: &[u16], prefix: &str) -> bool {
    let p: Vec<u16> = prefix.encode_utf16().collect();
    units.len() >= p.len() && units[..p.len()] == p[..]
}

/// `url.replace(/^https?:\/\/(www\.)?/, "").split("?")[0]` on UTF-16 units.
fn display_url_units(units: &[u16]) -> Vec<u16> {
    let mut rest = units;
    let mut stripped = false;
    if units_starts_with(rest, "http://") {
        rest = &rest[7..];
        stripped = true;
    } else if units_starts_with(rest, "https://") {
        rest = &rest[8..];
        stripped = true;
    }
    if stripped && units_starts_with(rest, "www.") {
        rest = &rest[4..];
    }
    // split("?")[0]
    let q = utf16::index_of(rest, &[b'?' as u16], 0).unwrap_or(rest.len());
    rest[..q].to_vec()
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// Build a unified SearchResult (normalizers.js:8-31). `item` is always one of
/// the per-normalizer object literals, so `prop` cannot throw here.
fn make_result(provider_id: &str, item: &Value, idx: usize, now: &str) -> Result<Value, String> {
    let url_raw = prop(item, "url")?;
    let url = js_or(url_raw, Value::String(String::new()));

    let display_url = if js_truthy(&url) {
        let units = js::string_units(&url)
            .ok_or_else(|| "TypeError: url.replace is not a function".to_string())?;
        js::utf16_string(&display_url_units(&units))
    } else {
        UNDEF()
    };

    let snippet = js_or(prop(item, "snippet")?, Value::String(String::new()));

    let score_v = prop(item, "score")?;
    let score = if js_typeof(&score_v) == "number" {
        let n = js::as_number(&score_v).unwrap_or(f64::NAN);
        js::number(js_min(1.0, js_max(0.0, n)))
    } else {
        Value::Null
    };

    let full_text = prop(item, "full_text")?;
    let content = if js_truthy(&full_text) {
        let format = js_or(prop(item, "text_format")?, Value::String("text".into()));
        obj(vec![
            ("format", format),
            ("text", full_text.clone()),
            ("length", js_len(&full_text)),
        ])
    } else {
        Value::Null
    };

    Ok(obj(vec![
        (
            "title",
            js_or(prop(item, "title")?, Value::String(String::new())),
        ),
        ("url", url),
        ("display_url", display_url),
        ("snippet", snippet),
        ("position", js::number((idx + 1) as f64)),
        ("score", score),
        (
            "published_at",
            js_or(prop(item, "published_at")?, Value::Null),
        ),
        (
            "favicon_url",
            js_or(prop(item, "favicon_url")?, Value::Null),
        ),
        ("content", content),
        (
            "metadata",
            obj(vec![
                ("author", js_or(prop(item, "author")?, Value::Null)),
                ("language", Value::Null),
                (
                    "source_type",
                    js_or(prop(item, "source_type")?, Value::Null),
                ),
                ("image_url", js_or(prop(item, "image_url")?, Value::Null)),
            ]),
        ),
        (
            "citation",
            obj(vec![
                ("provider", Value::String(provider_id.to_string())),
                ("retrieved_at", Value::String(now.to_string())),
                ("rank", js::number((idx + 1) as f64)),
            ]),
        ),
        ("provider_raw", Value::Null),
    ]))
}

fn empty_result() -> Value {
    obj(vec![
        ("results", Value::Array(vec![])),
        ("totalResults", Value::Null),
    ])
}

fn results_total(results: Vec<Value>, total: Value) -> Value {
    obj(vec![
        ("results", Value::Array(results)),
        ("totalResults", total),
    ])
}

// ---- normalizers ---------------------------------------------------------------

fn normalize_serper(data: &Value, query: &Value, search_type: &Value) -> Result<Value, String> {
    normalize_serper_like("serper", data, query, search_type)
}

/// SerpingAPI (OpenProxy extension, no oracle normalizer): the
/// vendor documents Serper-style field names (`organic[]` with
/// title/link/snippet/position, `searchParameters` echo), so the
/// serper mapping applies verbatim; only the citation provider
/// label differs. Web-only (`searchTypes: ["web"]`), so the news
/// branch is unreachable through the config table.
fn normalize_serpingapi(data: &Value, query: &Value, search_type: &Value) -> Result<Value, String> {
    normalize_serper_like("serpingapi", data, query, search_type)
}

fn normalize_serper_like(
    provider: &str,
    data: &Value,
    _query: &Value,
    search_type: &Value,
) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = if js_str_eq(search_type, "news") {
        prop(data, "news")?
    } else {
        prop(data, "organic")?
    };
    let Value::Array(items) = &items_v else {
        return Ok(empty_result());
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "link")?),
            (
                "snippet",
                js_or(prop(item, "snippet")?, prop(item, "description")?),
            ),
            ("published_at", prop(item, "date")?),
        ]);
        results.push(make_result(provider, &lit, idx, &now)?);
    }
    let total = prop_opt(&prop(data, "searchParameters")?, "totalResults")?;
    let total_out = if js_typeof(&total) == "number" {
        total
    } else {
        Value::Null
    };
    Ok(results_total(results, total_out))
}

fn normalize_brave(data: &Value, _query: &Value, search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let container = if js_str_eq(search_type, "news") {
        js_or(prop(data, "news")?, data.clone())
    } else {
        prop(data, "web")?
    };
    let items_v = prop_opt(&container, "results")?;
    let Value::Array(items) = &items_v else {
        return Ok(empty_result());
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let favicon = js_or(
            prop_opt(&prop_opt(item, "meta_url")?, "favicon")?,
            prop(item, "favicon")?,
        );
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            ("snippet", prop(item, "description")?),
            (
                "published_at",
                js_or(prop(item, "page_age")?, prop(item, "age")?),
            ),
            ("favicon_url", favicon),
        ]);
        results.push(make_result("brave-search", &lit, idx, &now)?);
    }
    Ok(results_total(
        results,
        js_coalesce(prop_opt(&container, "totalCount")?, Value::Null),
    ))
}

fn normalize_perplexity(
    data: &Value,
    _query: &Value,
    _search_type: &Value,
) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = prop(data, "results")?;
    let Value::Array(items) = &items_v else {
        return Ok(empty_result());
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            ("snippet", prop(item, "snippet")?),
            (
                "published_at",
                js_or(prop(item, "date")?, prop(item, "last_updated")?),
            ),
        ]);
        results.push(make_result("perplexity", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_exa(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = prop(data, "results")?;
    let Value::Array(items) = &items_v else {
        return Ok(empty_result());
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        // item.highlights?.[0] — `item.highlights` is a plain access, the
        // index is optional.
        let snippet = {
            let h = idx_opt(&prop(item, "highlights")?, 0)?;
            let first = js_or(h, UNDEF());
            if js_truthy(&first) {
                first
            } else {
                let text = prop(item, "text")?;
                let sliced = if is_nullish(&text) {
                    UNDEF()
                } else {
                    match js_typeof(&text) {
                        "string" => {
                            let units = js::string_units(&text).unwrap_or_default();
                            js::utf16_string(utf16::slice_units(&units, 0, 300))
                        }
                        "object" => {
                            if let Value::Array(a) = &text {
                                Value::Array(a.iter().take(300).cloned().collect())
                            } else {
                                return Err(
                                    "TypeError: item.text.slice is not a function".to_string()
                                );
                            }
                        }
                        _ => return Err("TypeError: item.text.slice is not a function".to_string()),
                    }
                };
                js_or(sliced, Value::String(String::new()))
            }
        };
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            ("snippet", snippet),
            ("score", prop(item, "score")?),
            ("published_at", prop(item, "publishedDate")?),
            ("favicon_url", prop(item, "favicon")?),
            ("author", prop(item, "author")?),
            ("image_url", prop(item, "image")?),
            ("full_text", prop(item, "text")?),
            ("text_format", Value::String("text".into())),
        ]);
        results.push(make_result("exa", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_keenable(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = prop(data, "results")?;
    let Value::Array(items) = &items_v else {
        return Ok(empty_result());
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            (
                "snippet",
                js_or(prop(item, "snippet")?, Value::String(String::new())),
            ),
            ("published_at", prop(item, "published_at")?),
            ("text_format", Value::String("markdown".into())),
        ]);
        results.push(make_result("keenable", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_tavily(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = prop(data, "results")?;
    let Value::Array(items) = &items_v else {
        return Ok(empty_result());
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            (
                "snippet",
                js_or(prop(item, "content")?, Value::String(String::new())),
            ),
            ("score", prop(item, "score")?),
            ("published_at", prop(item, "published_date")?),
            ("full_text", prop(item, "raw_content")?),
            ("text_format", Value::String("text".into())),
        ]);
        results.push(make_result("tavily", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_tinyfish(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = if is_array(&prop_opt(data, "results")?) {
        prop(data, "results")?
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(
            vec![],
            js_coalesce(prop_opt(data, "total_results")?, Value::Null),
        ));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let authors = prop(item, "authors")?;
        let author = if is_array(&authors) {
            if let Value::Array(a) = &authors {
                js::utf16_string(&js_array_join(a, ", ").encode_utf16().collect::<Vec<u16>>())
            } else {
                UNDEF()
            }
        } else {
            Value::Null
        };
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            ("snippet", prop(item, "snippet")?),
            ("published_at", prop(item, "date")?),
            ("source_type", js_or(prop(item, "publisher")?, Value::Null)),
            ("author", author),
        ]);
        results.push(make_result("tinyfish", &lit, idx, &now)?);
    }
    Ok(results_total(
        results,
        js_coalesce(prop_opt(data, "total_results")?, Value::Null),
    ))
}

fn normalize_google_pse(
    data: &Value,
    _query: &Value,
    _search_type: &Value,
) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = if is_array(&prop(data, "items")?) {
        prop(data, "items")?
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(vec![], Value::Null));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let image_url = js_or(
            js_or(
                idx_opt(&prop_opt(&prop(item, "pagemap")?, "cse_image")?, 0)?
                    .pipe(|v| prop_opt(&v, "src"))?,
                idx_opt(&prop_opt(&prop(item, "pagemap")?, "cse_thumbnail")?, 0)?
                    .pipe(|v| prop_opt(&v, "src"))?,
            ),
            idx_opt(&prop_opt(&prop(item, "pagemap")?, "metatags")?, 0)?
                .pipe(|v| prop_opt(&v, "og:image"))?,
        );
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "link")?),
            ("snippet", prop(item, "snippet")?),
            ("image_url", image_url),
        ]);
        results.push(make_result("google-pse", &lit, idx, &now)?);
    }
    let raw = js_coalesce(
        prop_opt(&prop(data, "searchInformation")?, "totalResults")?,
        js_coalesce(
            idx_opt(&prop_opt(&prop(data, "queries")?, "request")?, 0)?
                .pipe(|v| prop_opt(&v, "totalResults"))?,
            Value::Null,
        ),
    );
    let total = if js_typeof(&raw) == "string" {
        js::number(js_str_to_number(&String::from_utf16_lossy(
            &js::string_units(&raw).unwrap_or_default(),
        )))
    } else {
        raw
    };
    let total_out =
        if js_typeof(&total) == "number" && js::as_number(&total).is_some_and(|n| n.is_finite()) {
            total
        } else {
            Value::Null
        };
    Ok(results_total(results, total_out))
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

fn normalize_linkup(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = if is_array(&prop_opt(data, "results")?) {
        prop(data, "results")?
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(vec![], js::number(0.0)));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", js_or(prop(item, "name")?, prop(item, "title")?)),
            ("url", prop(item, "url")?),
            (
                "snippet",
                js_or(
                    js_or(prop(item, "content")?, prop(item, "snippet")?),
                    Value::String(String::new()),
                ),
            ),
            (
                "source_type",
                js_or(prop(item, "type")?, Value::String("web".into())),
            ),
            (
                "image_url",
                js_or(prop(item, "image_url")?, prop(item, "imageUrl")?),
            ),
            ("full_text", prop(item, "content")?),
            ("text_format", Value::String("text".into())),
        ]);
        results.push(make_result("linkup", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_search_api(
    data: &Value,
    _query: &Value,
    _search_type: &Value,
) -> Result<Value, String> {
    let now = now_iso()?;
    let organic = prop(data, "organic_results")?;
    let top = prop(data, "top_stories")?;
    let items_v = if is_array(&organic) {
        organic
    } else if is_array(&top) {
        top
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(vec![], js::number(0.0)));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "link")?),
            (
                "snippet",
                js_or(
                    js_or(prop(item, "snippet")?, prop(item, "description")?),
                    Value::String(String::new()),
                ),
            ),
            (
                "published_at",
                js_or(prop(item, "date")?, prop(item, "published_at")?),
            ),
            ("favicon_url", prop(item, "favicon")?),
            ("author", js_or(prop(item, "source")?, Value::Null)),
            ("image_url", js_or(prop(item, "thumbnail")?, Value::Null)),
        ]);
        results.push(make_result("searchapi", &lit, idx, &now)?);
    }
    let raw = prop_opt(&prop(data, "search_information")?, "total_results")?;
    let total = if js_typeof(&raw) == "number" {
        raw
    } else if js_typeof(&raw) == "string" {
        js::number(js_str_to_number(&String::from_utf16_lossy(
            &js::string_units(&raw).unwrap_or_default(),
        )))
    } else {
        Value::Null
    };
    let total_out =
        if js_typeof(&total) == "number" && js::as_number(&total).is_some_and(|n| n.is_finite()) {
            total
        } else {
            js::number(results.len() as f64)
        };
    Ok(results_total(results, total_out))
}

fn normalize_youcom(data: &Value, _query: &Value, search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let left = prop_opt(data, "results")?;
    let container = if js_truthy(&left) && js_typeof(&prop(data, "results")?) == "object" {
        prop(data, "results")?
    } else {
        UNDEF()
    };
    let section = if js_str_eq(search_type, "news") {
        prop_opt(&container, "news")?
    } else {
        prop_opt(&container, "web")?
    };
    let section = js_or(section, Value::Array(vec![]));
    let Value::Array(items) = &section else {
        return Ok(results_total(vec![], js::number(0.0)));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        // const firstSnippet = Array.isArray(item.snippets) ? item.snippets.find(v => typeof v === "string") : null
        let snippets = prop(item, "snippets")?;
        let first_snippet = if is_array(&snippets) {
            if let Value::Array(a) = &snippets {
                a.iter()
                    .find(|v| js_typeof(v) == "string")
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
        let md = prop(item, "markdown")?;
        let html = prop(item, "html")?;
        let livecrawl_text = if js_typeof(&md) == "string" {
            Some(md)
        } else if js_typeof(&html) == "string" {
            Some(html)
        } else {
            None
        };
        let livecrawl_format = if js_typeof(&prop(item, "markdown")?) == "string" {
            "markdown"
        } else {
            "html"
        };
        let snippet = if js_typeof(&first_snippet) == "string" {
            first_snippet
        } else {
            let desc = prop(item, "description")?;
            if js_typeof(&desc) == "string" {
                desc
            } else {
                Value::String(String::new())
            }
        };
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            ("snippet", snippet),
            ("published_at", prop(item, "page_age")?),
            ("favicon_url", prop(item, "favicon_url")?),
            ("image_url", prop(item, "thumbnail_url")?),
            ("source_type", search_type.clone()),
            ("full_text", livecrawl_text.clone().unwrap_or(UNDEF())),
            (
                "text_format",
                livecrawl_text
                    .map(|_| Value::String(livecrawl_format.to_string()))
                    .unwrap_or(UNDEF()),
            ),
        ]);
        results.push(make_result("youcom", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_searxng(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = if is_array(&prop(data, "results")?) {
        prop(data, "results")?
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(vec![], js::number(0.0)));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let engines = prop(item, "engines")?;
        let source_type = if is_array(&engines) {
            if let Value::Array(a) = &engines {
                js::utf16_string(&js_array_join(a, ", ").encode_utf16().collect::<Vec<u16>>())
            } else {
                UNDEF()
            }
        } else {
            js_or(
                js_or(prop(item, "engine")?, prop(item, "category")?),
                Value::Null,
            )
        };
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            (
                "snippet",
                js_or(prop(item, "content")?, prop(item, "snippet")?),
            ),
            (
                "published_at",
                js_or(
                    js_or(prop(item, "publishedDate")?, prop(item, "published_date")?),
                    Value::Null,
                ),
            ),
            ("source_type", source_type),
            (
                "image_url",
                js_or(prop(item, "thumbnail")?, prop(item, "img_src")?),
            ),
        ]);
        results.push(make_result("searxng", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_xquik(data: &Value, _query: &Value, _search_type: &Value) -> Result<Value, String> {
    let now = now_iso()?;
    let items_v = if is_array(&prop(data, "tweets")?) {
        prop(data, "tweets")?
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(obj(vec![
            ("results", Value::Array(vec![])),
            ("totalResults", Value::Null),
            (
                "pagination",
                obj(vec![
                    ("has_more", Value::Bool(false)),
                    ("next_cursor", Value::Null),
                ]),
            ),
        ]));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let author_u = prop_opt(&prop_opt(item, "author")?, "username")?;
        let username = if js_typeof(&author_u) == "string" {
            author_u.clone()
        } else {
            Value::String(String::new())
        };
        let author_n = prop_opt(&prop_opt(item, "author")?, "name")?;
        let author_name = if js_typeof(&author_n) == "string" {
            author_n.clone()
        } else {
            Value::String(String::new())
        };
        let id_v = prop_opt(item, "id")?;
        let tweet_id = if js_typeof(&id_v) == "string" {
            id_v.clone()
        } else {
            js::utf16_string(
                &js_to_string(&js_or(id_v, Value::String(String::new())))
                    .encode_utf16()
                    .collect::<Vec<u16>>(),
            )
        };
        let url = {
            let user_s = js_to_string(&username);
            let id_s = js_to_string(&tweet_id);
            if !user_s.is_empty() && !id_s.is_empty() {
                Value::String(format!(
                    "https://x.com/{}/status/{}",
                    encode_uri_component(&username)?,
                    encode_uri_component(&tweet_id)?
                ))
            } else if !id_s.is_empty() {
                Value::String(format!(
                    "https://x.com/i/web/status/{}",
                    encode_uri_component(&tweet_id)?
                ))
            } else {
                Value::String(String::new())
            }
        };
        let author = if js_truthy(&username) {
            js::utf16_string(
                &format!("@{}", js_to_string(&username))
                    .encode_utf16()
                    .collect::<Vec<u16>>(),
            )
        } else {
            js_or(author_name, Value::Null)
        };
        let title = if js_truthy(&author) {
            js::utf16_string(
                &format!("{} on X", js_to_string(&author))
                    .encode_utf16()
                    .collect::<Vec<u16>>(),
            )
        } else {
            Value::String("X post".into())
        };
        // const imageUrl = Array.isArray(item?.media)
        //   ? item.media.find((media) => typeof media?.mediaUrl === "string")?.mediaUrl
        //   : null;
        let media = prop_opt(item, "media")?;
        let image_url = if is_array(&media) {
            if let Value::Array(a) = &media {
                let found = a
                    .iter()
                    .find(|m| js_typeof(&prop_opt(m, "mediaUrl").unwrap_or(UNDEF())) == "string");
                match found {
                    Some(m) => js_or(prop_opt(m, "mediaUrl")?, Value::Null),
                    None => Value::Null,
                }
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
        let text_v = prop_opt(item, "text")?;
        let created_v = prop_opt(item, "createdAt")?;
        let lit = obj(vec![
            ("title", title),
            ("url", url),
            (
                "snippet",
                if js_typeof(&text_v) == "string" {
                    text_v.clone()
                } else {
                    Value::String(String::new())
                },
            ),
            (
                "published_at",
                if js_typeof(&created_v) == "string" {
                    created_v.clone()
                } else {
                    Value::Null
                },
            ),
            ("author", author),
            ("image_url", js_or(image_url, Value::Null)),
            ("source_type", Value::String("x_post".into())),
            (
                "full_text",
                if js_typeof(&text_v) == "string" {
                    text_v
                } else {
                    UNDEF()
                },
            ),
            ("text_format", Value::String("text".into())),
        ]);
        results.push(make_result("xquik", &lit, idx, &now)?);
    }
    let next_cursor_v = prop(data, "next_cursor")?;
    let next_cursor = if js_typeof(&next_cursor_v) == "string" && js_truthy(&next_cursor_v) {
        next_cursor_v
    } else {
        Value::Null
    };
    Ok(obj(vec![
        ("results", Value::Array(results)),
        ("totalResults", Value::Null),
        (
            "pagination",
            obj(vec![
                (
                    "has_more",
                    Value::Bool(matches!(prop(data, "has_next_page")?, Value::Bool(true))),
                ),
                ("next_cursor", next_cursor),
            ]),
        ),
    ]))
}

fn normalize_ollama_search(
    data: &Value,
    _query: &Value,
    _search_type: &Value,
) -> Result<Value, String> {
    let now = now_iso()?;
    let dr = prop_opt(data, "results")?;
    let items_v = if is_array(&dr) {
        prop(data, "results")?
    } else if is_array(data) {
        data.clone()
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(vec![], js::number(0.0)));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", prop(item, "url")?),
            (
                "snippet",
                js_or(prop(item, "content")?, prop(item, "snippet")?),
            ),
            ("full_text", prop(item, "content")?),
            ("text_format", Value::String("text".into())),
            ("published_at", prop(item, "published_at")?),
            ("source_type", js_or(prop(item, "source")?, Value::Null)),
        ]);
        results.push(make_result("ollama-search", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

fn normalize_glm_search(
    data: &Value,
    _query: &Value,
    _search_type: &Value,
) -> Result<Value, String> {
    let now = now_iso()?;
    // MCP envelope: { result: { content: [{ type: "text", text: "<json>" }] } }
    let mut payload = data.clone();
    let text_content = prop_opt(
        &idx_opt(&prop_opt(&prop_opt(data, "result")?, "content")?, 0)?,
        "text",
    )?;
    if js_typeof(&text_content) == "string" {
        if let Ok(parsed) =
            openproxy_core::json_depth::parse_guarded_json_str(&js_to_string(&text_content))
        {
            payload = parsed;
        } else {
            payload = obj(vec![]);
        }
    }
    let pres = prop_opt(&payload, "results")?;
    let pnews = prop_opt(&payload, "news")?;
    let items_v = if is_array(&pres) {
        pres
    } else if is_array(&pnews) {
        pnews
    } else if is_array(&payload) {
        payload.clone()
    } else {
        Value::Array(vec![])
    };
    let Value::Array(items) = &items_v else {
        return Ok(results_total(vec![], js::number(0.0)));
    };
    let mut results = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let lit = obj(vec![
            ("title", prop(item, "title")?),
            ("url", js_or(prop(item, "link")?, prop(item, "url")?)),
            (
                "snippet",
                js_or(prop(item, "content")?, Value::String(String::new())),
            ),
            (
                "published_at",
                js_or(
                    js_or(prop(item, "publish_date")?, prop(item, "published_at")?),
                    Value::Null,
                ),
            ),
            ("favicon_url", js_or(prop(item, "icon")?, Value::Null)),
            ("source_type", js_or(prop(item, "media")?, Value::Null)),
        ]);
        results.push(make_result("glm", &lit, idx, &now)?);
    }
    let total_n = js::number(results.len() as f64);
    Ok(results_total(results, total_n))
}

// ---- dispatcher -----------------------------------------------------------------

type Normalizer = fn(&Value, &Value, &Value) -> Result<Value, String>;

fn lookup(provider_id: &Value) -> Option<Normalizer> {
    // NORMALIZERS[providerId] — the key is ToPropertyKey(providerId): strings
    // stay, everything else goes through ToString (arrays join with ",").
    let key = js_to_string(provider_id);
    Some(match key.as_str() {
        "serper" => normalize_serper,
        "serpingapi" => normalize_serpingapi,
        "brave-search" => normalize_brave,
        "perplexity" => normalize_perplexity,
        "exa" => normalize_exa,
        "keenable" => normalize_keenable,
        "tavily" => normalize_tavily,
        "google-pse" => normalize_google_pse,
        "linkup" => normalize_linkup,
        "searchapi" => normalize_search_api,
        "youcom" => normalize_youcom,
        "searxng" => normalize_searxng,
        "xquik" => normalize_xquik,
        "tinyfish" => normalize_tinyfish,
        "ollama-search" => normalize_ollama_search,
        "glm" => normalize_glm_search,
        _ => return None,
    })
}

pub(super) fn normalize_search_response_impl(
    provider_id: &Value,
    data: &Value,
    query: &Value,
    search_type: &Value,
) -> Result<Value, String> {
    match lookup(provider_id) {
        Some(f) => f(data, query, search_type),
        None => Ok(obj(vec![
            ("results", Value::Array(vec![])),
            ("totalResults", Value::Null),
        ])),
    }
}
