#![forbid(unsafe_code)]

use serde_json::Value;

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

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

fn units(v: &Value) -> Vec<u16> {
    js_values::js::string_units(v).unwrap_or_default()
}

fn from_units(u: Vec<u16>) -> Value {
    js_values::js::utf16_string(&u)
}

const JS_WS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_ws(u: u16) -> bool {
    JS_WS.contains(&u)
}

/// `String.prototype.trim` on UTF-16 units.
fn js_trim(u: &[u16]) -> Vec<u16> {
    let start = u.iter().position(|c| !is_js_ws(*c)).unwrap_or(u.len());
    let end = u
        .iter()
        .rposition(|c| !is_js_ws(*c))
        .map(|i| i + 1)
        .unwrap_or(start);
    u[start..end.max(start)].to_vec()
}

/// `s.replace(/\/+$/, "")` — strip trailing ASCII '/' units.
fn strip_trailing_slashes(u: &[u16]) -> Vec<u16> {
    let mut e = u.len();
    while e > 0 && u[e - 1] == b'/' as u16 {
        e -= 1;
    }
    u[..e].to_vec()
}

fn ends_with(hay: &[u16], needle: &[u16]) -> bool {
    needle.len() <= hay.len() && &hay[hay.len() - needle.len()..] == needle
}

/// `path.slice(0, path.lastIndexOf("/"))` and `path.slice(prefix.length)` —
/// UTF-16 unit slicing; `lastIndexOf` returns -1 → `slice(0,-1)` drops the
/// last unit.
fn slice_units(u: &[u16], start: usize, end: isize) -> Vec<u16> {
    let len = u.len() as isize;
    let mut e = if end < 0 { len + end } else { end.min(len) };
    if e < 0 {
        e = 0;
    }
    let s = (start as isize).clamp(0, e) as usize;
    u[s..e as usize].to_vec()
}

fn last_index_of_slash(u: &[u16]) -> isize {
    u.iter()
        .rposition(|c| *c == b'/' as u16)
        .map(|i| i as isize)
        .unwrap_or(-1)
}

/// Port of `buildSystemoneUrl` (`systemoneCore.js:17`).
pub fn build_systemone_url(
    override_: serde_json::Value,
    cfg: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `override?.trim()` — nullish → undefined; non-string → TypeError.
    let base = if is_nullish(&override_) {
        None
    } else if js_typeof(&override_) == "string" {
        Some(from_units(js_trim(&units(&override_))))
    } else {
        return Err("TypeError: override?.trim is not a function".into());
    };

    // `if (!base) return cfg?.baseUrl;` — covers undefined and "".
    let base = match base {
        Some(b) if js_truthy(&b) => b,
        _ => {
            return Ok(match safe_prop(&cfg, "baseUrl") {
                Some(v) => v.clone(),
                None => js_values::js::undefined(),
            });
        }
    };

    // `if (!cfg?.path) return base;`
    let cfg_path = safe_prop(&cfg, "path");
    let path_v = match cfg_path {
        Some(v) if js_truthy(v) => v.clone(),
        _ => return Ok(base),
    };

    // `cfg.path.replace(...)` — non-string truthy path → TypeError.
    if js_typeof(&path_v) != "string" {
        return Err("TypeError: cfg.path.replace is not a function".into());
    }

    let host = strip_trailing_slashes(&units(&base));
    let path = strip_trailing_slashes(&units(&path_v));

    if ends_with(&host, &path) {
        return Ok(from_units(host));
    }
    let li = last_index_of_slash(&path);
    let prefix = slice_units(&path, 0, li);
    if !prefix.is_empty() && ends_with(&host, &prefix) {
        let mut out = host;
        out.extend_from_slice(&path[prefix.len()..]);
        return Ok(from_units(out));
    }
    let mut out = host;
    out.extend_from_slice(&path);
    Ok(from_units(out))
}
