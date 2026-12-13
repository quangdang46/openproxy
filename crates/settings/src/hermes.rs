#![forbid(unsafe_code)]

//! The Rust port of `src/app/api/cli-tools/hermes-settings/`.
//!
//! Ports `hermesProfiles.js` path/name helpers (`getHermesRoot`,
//! `getProfilesRoot`, `isValidProfileName`, `resolveHermesHome`), the
//! fs helpers (`dirExists`, `isProfileHome`, `listProfiles`, via
//! `std::fs`), and all of `hermesYaml.js` (Hermes `config.yaml` /
//! `.env` text rewriting). The `GET`/`POST`/`DELETE` route handlers
//! remain stubs returning `Err`.
//!
//! JS-semantics notes:
//! - `ToString` coercion for template literals / `RegExp.test` /
//!   `String.replace` replacements follows `tag-blocks`' `js_to_string`.
//! - JS `.` excludes `\n \r U+2028 U+2029`; every JS regex is hand-
//!   translated to the `regex` crate with that class spelled out.
//! - `String.replace` replacement strings get V8 `$`-substitution
//!   (`$$`, `$&`, `` $` ``, `$'`, `$n`).
//! - Path helpers implement `path.win32` join/normalize/resolve and
//!   `os.homedir()` for the recorded (Windows) cases; on POSIX the same
//!   code uses `/` — recorded cases are platform-bound.
//! - Known approximation: JS regex syntax is a superset of the `regex`
//!   crate's; a pattern the crate rejects surfaces as a `SyntaxError`
//!   where V8's message text may differ (documented on `compile_dyn`).

use js_values::js;
use js_values::utf16;
use regex::{Captures, Regex};
use serde_json::{Map, Value};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// JS value helpers
// ---------------------------------------------------------------------------

/// JS `ToString(v)` for the values this unit sees (same rules as
/// `tag-blocks`): strings pass through, arrays join with `,`, plain
/// objects become `[object Object]`, `null`/`true`/`5` stringify, and the
/// wire markers (`$num`, `$bigint`, `$utf16`) unwrap to their JS value.
fn js_to_string(v: &Value) -> Result<String, String> {
    if let Some(units) = js::string_units(v) {
        // Lone surrogates become U+FFFD here; matching-only path.
        return Ok(utf16::slice(&units, 0, units.len()));
    }
    Ok(match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => js::as_number(v)
            .map(js::number_to_string)
            .unwrap_or_else(|| "NaN".to_string()),
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                if item.is_null() || js::is_undefined(item) {
                    parts.push(String::new());
                } else {
                    parts.push(js_to_string(item)?);
                }
            }
            parts.join(",")
        }
        Value::Object(o) => {
            if let Some(n) = o.get("$num").and_then(|x| x.as_str()) {
                match n {
                    "NaN" => "NaN".to_string(),
                    "Infinity" => "Infinity".to_string(),
                    "-Infinity" => "-Infinity".to_string(),
                    "-0" => "0".to_string(),
                    other => other.to_string(),
                }
            } else if let Some(b) = o.get("$bigint").and_then(|x| x.as_str()) {
                b.to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    })
}

/// The JS string behind a value (plain or `$utf16`-marked), if it is one.
fn js_string(v: &Value) -> Option<String> {
    js::string_units(v).map(|u| utf16::slice(&u, 0, u.len()))
}

/// JS truthiness for JSON-representable values.
fn js_truthy(v: &Value) -> bool {
    if js::is_undefined(v) {
        return false;
    }
    if let Some(units) = js::string_units(v) {
        return !units.is_empty();
    }
    if let Some(n) = js::as_number(v) {
        return n != 0.0 && !n.is_nan();
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(_) => false, // unreachable: string_units caught it
        Value::Array(_) => true,
        Value::Object(o) => {
            if let Some(b) = o.get("$bigint").and_then(|x| x.as_str()) {
                return b != "0"; // 0n is falsy
            }
            true
        }
        Value::Number(_) => false, // unreachable: as_number caught it
    }
}

/// JS whitespace as `String.prototype.trim` and `\s` see it: the JS
/// WhiteSpace + LineTerminator set (includes U+FEFF, excludes U+0085 NEL
/// which Rust's `char::is_whitespace` would take).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn js_str(v: impl Into<String>) -> Value {
    Value::String(v.into())
}

fn js_bool(b: bool) -> Value {
    Value::Bool(b)
}

fn js_obj(pairs: &[(&str, Value)]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_string(), v.clone());
    }
    Value::Object(m)
}

/// Property read `v[key]` for plain-data property access (`?.` chains).
/// Primitives box to wrappers → `undefined`; `null`/`undefined` are
/// handled by the caller's optional chaining (returns `None`).
fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.is_null() || js::is_undefined(v) {
        return None;
    }
    match v {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => None,
        Value::Array(_) | Value::Object(_) => v.get(key),
    }
}

// ---------------------------------------------------------------------------
// TypeError reproduction for method calls on non-strings
// ---------------------------------------------------------------------------

/// V8's message when `var.method(...)` is invoked on a value that has no
/// such callable: `Cannot read properties of null/undefined` for those two,
/// `<var>.<method> is not a function` otherwise. `var` is the source-level
/// identifier (`yaml`, `envText`) because V8 prints the reference text.
fn method_err(var: &str, method: &str, v: &Value) -> String {
    if v.is_null() {
        format!("Cannot read properties of null (reading '{method}')")
    } else if js::is_undefined(v) {
        format!("Cannot read properties of undefined (reading '{method}')")
    } else {
        format!("{var}.{method} is not a function")
    }
}

/// `v.match(...)` receiver check: strings pass, everything else raises the
/// TypeError V8 raises for `yaml.match(...)` on that value.
fn req_str_method(v: &Value, var: &str, method: &str) -> Result<String, String> {
    match js_string(v) {
        Some(s) => Ok(s),
        None => Err(method_err(var, method, v)),
    }
}

/// JS `v.length` where `v` may be any JSON value: strings measure UTF-16
/// units, arrays their length, `null`/`undefined` throw the read error, and
/// everything else yields `undefined` (which `> 0` / `=== 0` treat as
/// false). Plain objects with a numeric `length` key are honoured.
enum JsLen {
    Undef,
    N(usize),
}

fn js_length(v: &Value) -> Result<JsLen, String> {
    if let Some(units) = js::string_units(v) {
        return Ok(JsLen::N(units.len()));
    }
    match v {
        Value::Null => Err("Cannot read properties of null (reading 'length')".into()),
        _ if js::is_undefined(v) => {
            Err("Cannot read properties of undefined (reading 'length')".into())
        }
        Value::Array(a) => Ok(JsLen::N(a.len())),
        Value::Object(o) => match o.get("length") {
            Some(Value::Number(n)) => Ok(JsLen::N(n.as_u64().unwrap_or(0) as usize)),
            _ => Ok(JsLen::Undef),
        },
        _ => Ok(JsLen::Undef),
    }
}

// ---------------------------------------------------------------------------
// Regex translation: JS -> `regex` crate
// ---------------------------------------------------------------------------
//
// JS `.` (no `s` flag) excludes \n, \r, U+2028, U+2029 — spelled out as
// `[^\n\r\u{2028}\u{2029}]` below (the `\u{...}` are real chars in the
// pattern). `m` flag -> `(?m)`. Patterns without `g` replace/match only the
// first occurrence, matching `String.prototype.replace`/`match`.

macro_rules! jre {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| {
                // INFALLIBLE: fixed translation of a JS literal regex.
                Regex::new($pat).unwrap()
            })
        }
    };
}

jre!(
    re_model_block,
    "(?m)^model:[ \\t]*\\r?\\n((?:[ \\t]+[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?|[ \\t]*\\r?\\n)*)"
);
jre!(re_model_scalar, "(?m)^model:[ \\t]*[^\\r\\n]*\\r?\\n?");
jre!(
    re_delegation_block,
    "(?m)^delegation:[ \\t]*\\r?\\n((?:[ \\t]+[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?|[ \\t]*\\r?\\n)*)"
);
jre!(
    re_aux_block,
    "(?m)^auxiliary:[ \\t]*\\r?\\n((?:(?:[ \\t]+[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?)|(?:[ \\t]*\\r?\\n))*)"
);
jre!(
    re_stt_block,
    "(?m)^stt:[ \\t]*\\r?\\n((?:[ \\t]+[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?|[ \\t]*\\r?\\n)*)"
);
jre!(
    re_aux_sub,
    "(?m)^  ([A-Za-z0-9_]+):[ \\t]*\\r?\\n((?:(?:[ \\t]{4,}[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?)|(?:[ \\t]*\\r?\\n))*)"
);
jre!(re_strip_quotes, "^[ \\t]*[\"']|[\"'][ \\t]*$");
jre!(re_leading_nl, "^\\n+");
jre!(re_profile_name, "^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$");
// `^  \S` / `^ {4,}\S` where \S is the JS (non-JS-space) class.
const JS_NOT_SPACE: &str = "[^\\t\\n\\u{b}\\u{c}\\r \\u{a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}]";

fn re_two_space_key() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // INFALLIBLE: fixed literal pattern.
        Regex::new(&format!("^  {JS_NOT_SPACE}")).unwrap()
    })
}

fn re_four_space_key() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // INFALLIBLE: fixed literal pattern.
        Regex::new(&format!("^ {{4,}}{JS_NOT_SPACE}")).unwrap()
    })
}

/// `auxRoleRe(role)` / `sttSubRe(name)`-style dynamic patterns. `role` is
/// already `ToString`ed and inserted RAW (JS does not escape it), so JS
/// regex syntax applies; the `regex` crate accepts a subset — a pattern it
/// rejects becomes a `SyntaxError` approximation of V8's.
fn compile_dyn(pat: &str, flags_m: bool) -> Result<Regex, String> {
    let full = if flags_m {
        format!("(?m){pat}")
    } else {
        pat.to_string()
    };
    Regex::new(&full).map_err(|e| {
        // V8: "Invalid regular expression: /<source>/<flags>: <reason>".
        // The crate's reason text differs; keep the V8 envelope.
        format!(
            "SyntaxError: Invalid regular expression: /{pat}/{}: {e}",
            if flags_m { "m" } else { "" }
        )
    })
}

/// The aux-role pattern source exactly as JS builds it (for `$regexp`
/// serialization and error messages): role is interpolated raw.
fn aux_role_source(role: &str) -> String {
    format!("^  {role}:[ \\t]*\\r?\\n(?:(?:[ \\t]{{4,}}.*\\r?\\n?)|(?:[ \\t]*\\r?\\n))*")
}

fn aux_role_regex(role: &str) -> Result<Regex, String> {
    // JS `.*` -> the JS-dot class; role inserted raw.
    let js_pat = aux_role_source(role);
    let rust_pat = format!(
        "(?m)^  {role}:[ \\t]*\\r?\\n(?:(?:[ \\t]{{4,}}[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?)|(?:[ \\t]*\\r?\\n))*"
    );
    // Validate against the JS-source pattern's compilability: the Rust
    // translation is what we execute; if it fails, surface a SyntaxError.
    let _ = js_pat;
    compile_dyn(&rust_pat, false)
}

/// `new RegExp(`^${key}=...`)`-style env-var patterns; `key` raw.
fn env_key_regex(key: &str, trailing_nl: bool) -> Result<Regex, String> {
    let pat = if trailing_nl {
        format!("(?m)^{key}=[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?")
    } else {
        format!("(?m)^{key}=[^\\n\\r\u{2028}\u{2029}]*")
    };
    Regex::new(&pat)
        .map_err(|e| format!("SyntaxError: Invalid regular expression: /^{key}=.../: {e}"))
}

/// `parseKeyValues`' per-key getter: `^[ \t]+<key>:[ \t]*["']?([^"'\r\n]+)["']?`
/// with `m` — keys are fixed literals (`default`, `provider`, ...).
fn kv_get(body: &str, key: &str) -> Option<String> {
    let pat = format!("(?m)^[ \\t]+{key}:[ \\t]*[\"']?([^\"'\\r\\n]+)[\"']?");
    // INFALLIBLE: keys are fixed literals without regex metacharacters.
    let re = Regex::new(&pat).unwrap();
    re.captures(body)
        .and_then(|c| c.get(1))
        .map(|m| js_trim(m.as_str()).to_string())
}

/// `sttSubRe("openai")`-style 2-space sub-block patterns with a literal
/// name — only ever called with `"openai"`.
fn sub_block_regex(name: &str) -> Result<Regex, String> {
    let pat = format!(
        "(?m)^  {name}:[ \\t]*\\r?\\n((?:(?:[ \\t]{{4,}}[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?)|(?:[ \\t]*\\r?\\n))*)"
    );
    Regex::new(&pat).map_err(|e| format!("SyntaxError: Invalid regular expression: /{pat}/m: {e}"))
}

// ---------------------------------------------------------------------------
// String.replace with V8 `$` substitution
// ---------------------------------------------------------------------------

/// V8 `GetSubstitution`: `$` escapes in the replacement string.
fn substitute(repl: &str, caps: &Captures, hay: &str) -> String {
    let m = caps.get(0).unwrap(); // INFALLIBLE: captures always has group 0
    let groups = caps.len() - 1;
    let mut out = String::with_capacity(repl.len() + 16);
    let chars: Vec<char> = repl.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '$' {
            out.push(c);
            i += 1;
            continue;
        }
        let Some(&n) = chars.get(i + 1) else {
            out.push('$');
            break;
        };
        match n {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                out.push_str(m.as_str());
                i += 2;
            }
            '`' => {
                out.push_str(&hay[..m.start()]);
                i += 2;
            }
            '\'' => {
                out.push_str(&hay[m.end()..]);
                i += 2;
            }
            d if d.is_ascii_digit() => {
                // Up to two digits; prefer nn <= groups, else n <= groups.
                let d1 = d.to_digit(10).unwrap() as usize;
                let d2 = chars
                    .get(i + 2)
                    .and_then(|c| c.to_digit(10))
                    .map(|d| d as usize);
                let mut used = 0usize;
                if let Some(d2v) = d2 {
                    let nn = d1 * 10 + d2v;
                    if nn >= 1 && nn <= groups {
                        used = nn;
                    }
                }
                if used == 0 && d1 >= 1 && d1 <= groups {
                    used = d1;
                }
                if used == 0 {
                    out.push('$');
                    i += 1; // leave digits literal
                } else {
                    if let Some(g) = caps.get(used) {
                        out.push_str(g.as_str());
                    }
                    // two-digit form consumed both chars when it applied
                    i += if d2.is_some() && used == d1 * 10 + d2.unwrap() {
                        3
                    } else {
                        2
                    };
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// `hay.replace(re, repl)` for a non-global JS regex: first match only,
/// `repl` already `ToString`ed and `$`-substituted.
fn js_replace_first(hay: &str, re: &Regex, repl: &str) -> String {
    match re.captures(hay) {
        Some(c) => {
            let m = c.get(0).unwrap(); // INFALLIBLE
            let mut out = String::with_capacity(hay.len() + repl.len());
            out.push_str(&hay[..m.start()]);
            out.push_str(&substitute(repl, &c, hay));
            out.push_str(&hay[m.end()..]);
            out
        }
        None => hay.to_string(),
    }
}

/// `hay.replace(re_global, repl)` — all non-overlapping matches.
fn js_replace_all(hay: &str, re: &Regex, repl: &str) -> String {
    let mut out = String::with_capacity(hay.len());
    let mut last = 0usize;
    for c in re.captures_iter(hay) {
        let m = c.get(0).unwrap(); // INFALLIBLE
        out.push_str(&hay[last..m.start()]);
        out.push_str(&substitute(repl, &c, hay));
        last = m.end();
    }
    out.push_str(&hay[last..]);
    out
}

/// `String.prototype.match(re)` for a non-global regex: captures of the
/// first match, or `None`.
fn js_match<'h>(hay: &'h str, re: &Regex) -> Option<Captures<'h>> {
    re.captures(hay)
}

// ---------------------------------------------------------------------------
// path.win32 / os.homedir approximations (Windows-recorded semantics)
// ---------------------------------------------------------------------------

fn js_sep() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

fn js_home_dir() -> String {
    if cfg!(windows) {
        if let Ok(v) = std::env::var("USERPROFILE")
            && !v.is_empty()
        {
            return v;
        }
        let dh = std::env::var("HOMEDRIVE").unwrap_or_default();
        let hp = std::env::var("HOMEPATH").unwrap_or_default();
        return format!("{dh}{hp}");
    }
    std::env::var("HOME").unwrap_or_default()
}

/// Node's ERR_INVALID_ARG_TYPE description for a non-string path arg.
fn path_type_desc(v: &Value) -> String {
    if v.is_null() {
        "null".to_string()
    } else if js::is_undefined(v) {
        "undefined".to_string()
    } else if let Some(n) = js::as_number(v) {
        format!("type number ({})", js::number_to_string(n))
    } else if let Value::Bool(b) = v {
        format!("type boolean ({b})")
    } else if let Value::Array(_) = v {
        "an instance of Array".to_string()
    } else if let Value::Object(o) = v {
        for (marker, desc) in [
            ("$bigint", "an instance of BigInt"),
            ("$function", "an instance of Function"),
            ("$regexp", "an instance of RegExp"),
            ("$date", "an instance of Date"),
            ("$map", "an instance of Map"),
            ("$set", "an instance of Set"),
            ("$error", "an instance of Error"),
            ("$bytes", "an instance of Uint8Array"),
            ("$buffer", "an instance of Buffer"),
        ] {
            if o.contains_key(marker) {
                return desc.to_string();
            }
        }
        "an instance of Object".to_string()
    } else {
        "an instance of Object".to_string()
    }
}

/// `path.join` argument validation: every arg must be a string.
fn path_arg_str(v: &Value) -> Result<String, String> {
    match js_string(v) {
        Some(s) => Ok(s),
        None => Err(format!(
            "The \"path\" argument must be of type string. Received {}",
            path_type_desc(v)
        )),
    }
}

fn win32_is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

fn win32_is_abs(p: &str) -> bool {
    let b = p.as_bytes();
    if b.is_empty() {
        return false;
    }
    if win32_is_sep(p.chars().next().unwrap()) {
        return true;
    }
    // drive-letter absolute: X:\ or X:/
    p.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && win32_is_sep(p.chars().nth(2).unwrap())
}

/// `path.win32.normalize` for the shapes this unit produces (drive paths,
/// UNC-ish roots, relative paths with `.`/`..`).
fn win32_normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let trailing = p.ends_with('\\') || p.ends_with('/');
    let mut s = p;
    let mut prefix = String::new();
    let mut is_abs = false;
    // drive letter
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        prefix.push(bytes[0] as char);
        prefix.push(':');
        s = &s[2..];
        if s.starts_with('\\') || s.starts_with('/') {
            is_abs = true;
            s = &s[1..];
        }
    } else if s.starts_with('\\') || s.starts_with('/') {
        is_abs = true;
        // collapse the leading separator run (UNC approximated to \\)
        if s.starts_with("\\\\") || s.starts_with("//") {
            prefix.push_str("\\\\");
        }
        while s.starts_with('\\') || s.starts_with('/') {
            s = &s[1..];
        }
    }
    let mut out: Vec<&str> = Vec::new();
    for seg in s.split(win32_is_sep) {
        match seg {
            "" | "." => {}
            ".." => match out.last() {
                Some(&"..") => {
                    if !is_abs {
                        out.push("..");
                    }
                }
                Some(_) => {
                    out.pop();
                }
                None => {
                    if !is_abs {
                        out.push("..");
                    }
                }
            },
            x => out.push(x),
        }
    }
    let mut res = prefix;
    if is_abs && !res.ends_with('\\') {
        res.push('\\');
    }
    res.push_str(&out.join("\\"));
    if trailing && !res.is_empty() && !res.ends_with('\\') {
        res.push('\\');
    }
    if res.is_empty() { ".".to_string() } else { res }
}

/// `path.join(...)` over already-validated string args.
fn path_join(parts: &[String]) -> String {
    let sep = js_sep();
    let joined = parts.join(&sep.to_string());
    win32_normalize(&joined)
}

/// `path.join(a, b)` with JS arg validation on both.
fn path_join2(a: &Value, b: &str) -> Result<String, String> {
    let sa = path_arg_str(a)?;
    Ok(path_join(&[sa, b.to_string()]))
}

/// `path.resolve(p)` for a single argument: absolute paths normalize in
/// place; relative paths resolve against `process.cwd()` — which, inside
/// the N-API binding, is the same cwd the JS original ran under.
fn path_resolve1(p: &str) -> Result<String, String> {
    if win32_is_abs(p) {
        return Ok(win32_normalize(p));
    }
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().replace('/', "\\"))
        .unwrap_or_default();
    Ok(win32_normalize(&format!("{cwd}\\{p}")))
}

// ---------------------------------------------------------------------------
// hermesProfiles.js exports (pure subset)
// ---------------------------------------------------------------------------

/// Port of `getHermesRoot` (`hermesProfiles.js:19`): `root ||
/// path.join(os.homedir(), ".hermes")` — a truthy `root` is returned
/// verbatim (any JSON value), falsy yields the home path string.
pub fn get_hermes_root_value(root: Value) -> Result<Value, String> {
    if js_truthy(&root) {
        return Ok(root);
    }
    Ok(js_str(path_join(&[js_home_dir(), ".hermes".to_string()])))
}

/// Port of `getProfilesRoot` (`hermesProfiles.js:20`):
/// `path.join(getHermesRoot(root), "profiles")`.
pub fn get_profiles_root_value(root: Value) -> Result<Value, String> {
    let base = get_hermes_root_value(root)?;
    // getProfilesRoot calls getHermesRoot(base) again; base is always
    // truthy here so it passes through, then path.join validates string.
    let s = path_arg_str(&base)?;
    Ok(js_str(path_join(&[s, "profiles".to_string()])))
}

/// Port of `isValidProfileName` (`hermesProfiles.js:22`):
/// `typeof name === "string" && PROFILE_NAME_RE.test(name) &&
/// name.toLowerCase() !== "default"`.
pub fn is_valid_profile_name_value(name: Value) -> Result<Value, String> {
    let Some(s) = js_string(&name) else {
        return Ok(js_bool(false));
    };
    if !re_profile_name().is_match(&s) {
        return Ok(js_bool(false));
    }
    // The regex already restricted the name to ASCII, so JS
    // `toLowerCase()` coincides with ASCII lowercasing here.
    Ok(js_bool(!s.eq_ignore_ascii_case("default")))
}

/// Port of `resolveHermesHome` (`hermesProfiles.js:31`): resolves a profile
/// name to `{name, dir, configPath, envPath, isDefault}` with strict name
/// validation and a containment check. Throws plain `Error`s the route
/// maps to 400.
pub fn resolve_hermes_home_value(profile: Value, root: Value) -> Result<Value, String> {
    let base = get_hermes_root_value(root)?;
    let name = match js_string(&profile) {
        Some(s) => js_trim(&s).to_string(),
        None => String::new(),
    };

    if name.is_empty() || name == "default" {
        // Object literal evaluates configPath/envPath (path.join) before
        // returning — a non-string `base` throws the path TypeError here.
        let config_path = path_join2(&base, "config.yaml")?;
        let env_path = path_join2(&base, ".env")?;
        return Ok(js_obj(&[
            ("name", js_str("default")),
            ("dir", base),
            ("configPath", js_str(config_path)),
            ("envPath", js_str(env_path)),
            ("isDefault", js_bool(true)),
        ]));
    }

    // isValidProfileName(name) — name is a trimmed string here.
    if !re_profile_name().is_match(&name) || name.eq_ignore_ascii_case("default") {
        return Err(
            "Invalid Hermes profile name (letters, digits, - and _ only, max 64 chars)".to_string(),
        );
    }

    // path.resolve(getProfilesRoot(base)) — getProfilesRoot re-derives
    // getHermesRoot(base) (base is truthy → passes through) then joins.
    let base_str = path_arg_str(&base)?;
    let profiles_root = path_resolve1(&path_join(&[base_str, "profiles".to_string()]))?;
    let dir = path_resolve1(&path_join(&[profiles_root.clone(), name.clone()]))?;

    // `win32_normalize` always joins with '\\', so the prefix check must
    // use '\\' — `js_sep()` is '/' on POSIX and would reject every
    // in-root profile there.
    if dir != profiles_root && !dir.starts_with(&format!("{profiles_root}\\")) {
        return Err("Invalid Hermes profile path".to_string());
    }

    let config_path = path_join(&[dir.clone(), "config.yaml".to_string()]);
    let env_path = path_join(&[dir.clone(), ".env".to_string()]);
    Ok(js_obj(&[
        ("name", js_str(name)),
        ("dir", js_str(dir)),
        ("configPath", js_str(config_path)),
        ("envPath", js_str(env_path)),
        ("isDefault", js_bool(false)),
    ]))
}

/// Profile identity files (`hermesProfiles.js:45`).
const IDENTITY_FILES: &[&str] = &[
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];

/// `readText` (`hermesProfiles.js:82`): `""` when the file is missing,
/// propagate any other read error.
fn read_text(path: &std::path::Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// `parseDisplayName` (`hermesProfiles.js:92`):
/// `/^display_name:[ \t]*["']?([^"'\r\n]+)["']?/m`, then `.trim()`.
fn parse_display_name(yaml: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| Regex::new(r#"(?m)^display_name:[ \t]*["']?([^"'\r\n]+)["']?"#).unwrap());
    re.captures(yaml)
        .map(|c| js_trim(c.get(1).unwrap().as_str()).to_string())
}

/// `buildEntry` (`hermesProfiles.js:97`). `dir` is a real filesystem
/// path; object keys inserted in the original order.
fn build_entry(name: &str, dir: &std::path::Path, is_default: bool) -> Result<Value, String> {
    let yaml = read_text(&dir.join("config.yaml"))?;
    let model = parse_model_block_value(js_str(yaml.clone()))?;
    let delegation = parse_delegation_block_value(js_str(yaml.clone()))?;
    let auxiliary = parse_aux_roles_value(js_str(yaml))?;
    let profile_yaml = read_text(&dir.join("profile.yaml"))?;
    let has9 = js_truthy(&has9_router_config_value(model.clone())?)
        || js_truthy(&has9_router_config_value(delegation)?)
        || auxiliary
            .as_object()
            .map(|roles| {
                roles.values().any(|cfg| {
                    has9_router_config_value(cfg.clone())
                        .map(|v| js_truthy(&v))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
    let model_default = model.get("default").filter(|v| js_truthy(v)).cloned();
    let model_base_url = model.get("base_url").filter(|v| js_truthy(v)).cloned();
    Ok(js_obj(&[
        ("name", js_str(name.to_string())),
        ("dir", js_str(dir.to_string_lossy().into_owned())),
        ("isDefault", js_bool(is_default)),
        (
            "displayName",
            parse_display_name(&profile_yaml).map_or(Value::Null, js_str),
        ),
        (
            "command",
            js_str(if is_default {
                "hermes".to_string()
            } else {
                format!("hermes -p {name}")
            }),
        ),
        (
            "alias",
            if is_default {
                Value::Null
            } else {
                js_str(name.to_string())
            },
        ),
        ("model", model_default.unwrap_or(Value::Null)),
        ("baseUrl", model_base_url.unwrap_or(Value::Null)),
        ("has9Router", js_bool(has9)),
    ]))
}

/// Port of `dirExists` (`hermesProfiles.js:60`): `fs.stat` +
/// `isDirectory()`; any error (or non-string input) is `false`.
pub async fn dir_exists(dir: Value) -> Result<Value, String> {
    let Some(path) = js_string(&dir) else {
        return Ok(js_bool(false));
    };
    Ok(js_bool(
        std::fs::metadata(&path).is_ok_and(|st| st.is_dir()),
    ))
}

/// Port of `isProfileHome` (`hermesProfiles.js:70`): true when any
/// identity file stats OK under `dir`.
pub async fn is_profile_home(dir: Value) -> Result<Value, String> {
    let Some(path) = js_string(&dir) else {
        return Ok(js_bool(false));
    };
    let base = std::path::PathBuf::from(path);
    Ok(js_bool(
        IDENTITY_FILES
            .iter()
            .any(|f| std::fs::metadata(base.join(f)).is_ok()),
    ))
}

/// Port of `listProfiles` (`hermesProfiles.js:124`): default entry
/// first, then valid-name identity dirs under `profiles/`, sorted
/// ascending. `ENOENT` on `profiles/` returns just `[default]`;
/// other read errors propagate.
pub async fn list_profiles(root: Value) -> Result<Value, String> {
    let base_value = get_hermes_root_value(root)?;
    let _ = &base_value;
    let base_str = path_arg_str(&base_value)?;
    let base = std::path::PathBuf::from(&base_str);
    // ponytail: get_profiles_root_value uses win32 path semantics
    // (backslashes) for recorded-case parity; for real fs access on
    // POSIX build the path with PathBuf joins instead.
    let profiles_root_str = base.join("profiles").to_string_lossy().into_owned();
    let mut entries = vec![build_entry("default", &base, true)?];

    let rd = match std::fs::read_dir(&profiles_root_str) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Array(entries));
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut names: Vec<String> = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| e.to_string())?;
        let is_dir = entry.file_type().map_err(|e| e.to_string())?.is_dir();
        if !is_dir {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(
            is_valid_profile_name_value(js_str(name.clone())),
            Ok(Value::Bool(true))
        ) {
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        let dir = base.join("profiles").join(&name);
        let is_home = is_profile_home(js_str(dir.to_string_lossy().into_owned())).await?;
        if !matches!(is_home, Value::Bool(true)) {
            continue;
        }
        entries.push(build_entry(&name, &dir, false)?);
    }
    Ok(Value::Array(entries))
}

// ---------------------------------------------------------------------------
// hermesYaml.js exports — pure text helpers
// ---------------------------------------------------------------------------

/// Port of `auxRoleRe` (`hermesYaml.js:22`): returns the RegExp as the
/// `{$regexp: "/source/flags"}` wire marker, or the `SyntaxError` V8
/// raises for an invalid interpolated pattern.
pub fn aux_role_re_value(role: Value) -> Result<Value, String> {
    let role_s = js_to_string(&role)?;
    let source = aux_role_source(&role_s);
    // JS `new RegExp(source, "m")` — validate compilability. The Rust
    // translation is what executes elsewhere; here we only need to know
    // whether V8 would throw. Approximation: compile the translated form.
    let rust_pat = format!(
        "(?m)^  {role_s}:[ \\t]*\\r?\\n(?:(?:[ \\t]{{4,}}[^\\n\\r\u{2028}\u{2029}]*\\r?\\n?)|(?:[ \\t]*\\r?\\n))*"
    );
    if Regex::new(&rust_pat).is_err() {
        return Err(format!(
            "SyntaxError: Invalid regular expression: /{source}/m: Invalid regular expression"
        ));
    }
    Ok(serde_json::json!({ "$regexp": format!("/{source}/m") }))
}

/// Port of `buildModelBlock` (`hermesYaml.js:24`).
pub fn build_model_block_value(model: Value, base_url: Value) -> Result<Value, String> {
    Ok(js_str(format!(
        "model:\n  default: \"{}\"\n  provider: \"custom\"\n  base_url: \"{}\"\n  api_key: ${{OPENAI_API_KEY}}\n",
        js_to_string(&model)?,
        js_to_string(&base_url)?
    )))
}

/// Port of `buildDelegationBlock` (`hermesYaml.js:27`).
pub fn build_delegation_block_value(model: Value, base_url: Value) -> Result<Value, String> {
    Ok(js_str(format!(
        "delegation:\n  model: \"{}\"\n  provider: \"custom\"\n  base_url: \"{}\"\n  api_key: ${{OPENAI_API_KEY}}\n",
        js_to_string(&model)?,
        js_to_string(&base_url)?
    )))
}

/// Port of `buildAuxRoleBlock` (`hermesYaml.js:30`).
pub fn build_aux_role_block_value(
    role: Value,
    model: Value,
    base_url: Value,
) -> Result<Value, String> {
    Ok(js_str(format!(
        "  {}:\n    provider: \"custom\"\n    model: \"{}\"\n    base_url: \"{}\"\n    api_key: ${{OPENAI_API_KEY}}\n",
        js_to_string(&role)?,
        js_to_string(&model)?,
        js_to_string(&base_url)?
    )))
}

/// `parseKeyValues(body)` — returns a getter closure equivalent.
fn parse_kv_get(body: &str, key: &str) -> Option<String> {
    kv_get(body, key)
}

/// Port of `parseModelBlock` (`hermesYaml.js:43`).
pub fn parse_model_block_value(yaml: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let Some(c) = js_match(&y, re_model_block()) else {
        return Ok(Value::Null);
    };
    let body = c.get(1).map(|m| m.as_str()).unwrap_or("");
    Ok(js_obj(&[
        (
            "default",
            parse_kv_get(body, "default").map_or(Value::Null, js_str),
        ),
        (
            "provider",
            parse_kv_get(body, "provider").map_or(Value::Null, js_str),
        ),
        (
            "base_url",
            parse_kv_get(body, "base_url").map_or(Value::Null, js_str),
        ),
        (
            "api_key",
            parse_kv_get(body, "api_key").map_or(Value::Null, js_str),
        ),
    ]))
}

/// Port of `upsertModelBlock` (`hermesYaml.js:55`).
pub fn upsert_model_block_value(yaml: Value, new_block: Value) -> Result<Value, String> {
    let ystr = js_to_string(&yaml)?;
    if re_model_block().is_match(&ystr) {
        let y = req_str_method(&yaml, "yaml", "replace")?;
        let repl = js_to_string(&new_block)?;
        return Ok(js_str(js_replace_first(&y, re_model_block(), &repl)));
    }
    if re_model_scalar().is_match(&ystr) {
        let y = req_str_method(&yaml, "yaml", "replace")?;
        let repl = js_to_string(&new_block)?;
        return Ok(js_str(js_replace_first(&y, re_model_scalar(), &repl)));
    }
    // `yaml.length > 0 ? `${newBlock}\n${yaml}` : newBlock`
    match js_length(&yaml)? {
        JsLen::N(n) if n > 0 => Ok(js_str(format!(
            "{}\n{}",
            js_to_string(&new_block)?,
            js_to_string(&yaml)?
        ))),
        _ => Ok(new_block),
    }
}

/// Port of `upsertDelegationBlock` (`hermesYaml.js:63`).
pub fn upsert_delegation_block_value(yaml: Value, new_block: Value) -> Result<Value, String> {
    let ystr = js_to_string(&yaml)?;
    if re_delegation_block().is_match(&ystr) {
        let y = req_str_method(&yaml, "yaml", "replace")?;
        let repl = js_to_string(&new_block)?;
        return Ok(js_str(js_replace_first(&y, re_delegation_block(), &repl)));
    }
    let y = req_str_method(&yaml, "yaml", "endsWith")?;
    let block = js_to_string(&new_block)?;
    if y.ends_with('\n') || y.is_empty() {
        Ok(js_str(format!("{y}{block}")))
    } else {
        Ok(js_str(format!("{y}\n{block}")))
    }
}

/// Port of `removeDelegationBlock` (`hermesYaml.js:68`).
pub fn remove_delegation_block_value(yaml: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "replace")?;
    Ok(js_str(js_replace_first(&y, re_delegation_block(), "")))
}

/// Port of `upsertAuxRole` (`hermesYaml.js:70`).
pub fn upsert_aux_role_value(yaml: Value, role: Value, role_block: Value) -> Result<Value, String> {
    // `auxRoleRe(role)` is evaluated before `yaml.match` — its SyntaxError
    // wins over a non-string yaml.
    let role_s = js_to_string(&role)?;
    let aux_re = aux_role_regex(&role_s)?;
    let y = req_str_method(&yaml, "yaml", "match")?;
    let repl_block = js_to_string(&role_block)?;
    let Some(c) = js_match(&y, re_aux_block()) else {
        let block = format!("auxiliary:\n{repl_block}");
        if y.ends_with('\n') || y.is_empty() {
            return Ok(js_str(format!("{y}{block}")));
        }
        return Ok(js_str(format!("{y}\n{block}")));
    };
    let body = c.get(1).map(|m| m.as_str()).unwrap_or("");
    let new_body = if aux_re.is_match(body) {
        js_replace_first(body, &aux_re, &repl_block)
    } else {
        format!("{body}{repl_block}")
    };
    let repl = format!("auxiliary:\n{new_body}");
    Ok(js_str(js_replace_first(&y, re_aux_block(), &repl)))
}

/// Port of `removeAuxRole` (`hermesYaml.js:81`).
pub fn remove_aux_role_value(yaml: Value, role: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let Some(c) = js_match(&y, re_aux_block()) else {
        return Ok(js_str(y));
    };
    let body0 = c.get(1).map(|m| m.as_str()).unwrap_or("");
    let role_s = js_to_string(&role)?;
    let aux_re = aux_role_regex(&role_s)?;
    let body = js_replace_first(body0, &aux_re, "");
    if js_trim(&body).is_empty() {
        Ok(js_str(js_replace_first(&y, re_aux_block(), "")))
    } else {
        Ok(js_str(js_replace_first(
            &y,
            re_aux_block(),
            &format!("auxiliary:\n{body}"),
        )))
    }
}

/// Port of `parseAuxRoles` (`hermesYaml.js:90`).
pub fn parse_aux_roles_value(yaml: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let Some(c) = js_match(&y, re_aux_block()) else {
        return Ok(js_obj(&[]));
    };
    let body = c.get(1).map(|m| m.as_str()).unwrap_or("");
    let mut roles = Map::new();
    for cap in re_aux_sub().captures_iter(body) {
        // INFALLIBLE: group 1 always participates when the regex matches.
        let name = cap.get(1).unwrap().as_str().to_string();
        let sub = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let entry = js_obj(&[
            (
                "model",
                parse_kv_get(sub, "model").map_or(Value::Null, js_str),
            ),
            (
                "provider",
                parse_kv_get(sub, "provider").map_or(Value::Null, js_str),
            ),
            (
                "base_url",
                parse_kv_get(sub, "base_url").map_or(Value::Null, js_str),
            ),
        ]);
        roles.insert(name, entry);
    }
    Ok(Value::Object(roles))
}

/// Port of `parseDelegationBlock` (`hermesYaml.js:103`).
pub fn parse_delegation_block_value(yaml: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let Some(c) = js_match(&y, re_delegation_block()) else {
        return Ok(Value::Null);
    };
    let body = c.get(1).map(|m| m.as_str()).unwrap_or("");
    Ok(js_obj(&[
        (
            "model",
            parse_kv_get(body, "model").map_or(Value::Null, js_str),
        ),
        (
            "provider",
            parse_kv_get(body, "provider").map_or(Value::Null, js_str),
        ),
        (
            "base_url",
            parse_kv_get(body, "base_url").map_or(Value::Null, js_str),
        ),
    ]))
}

/// Port of `removeModelBlock` (`hermesYaml.js:110`).
pub fn remove_model_block_value(yaml: Value) -> Result<Value, String> {
    let ystr = js_to_string(&yaml)?;
    let matched = re_model_block().is_match(&ystr) || re_model_scalar().is_match(&ystr);
    if !matched {
        return Ok(yaml);
    }
    let y = req_str_method(&yaml, "yaml", "replace")?;
    let r1 = if re_model_block().is_match(&y) {
        js_replace_first(&y, re_model_block(), "")
    } else {
        js_replace_first(&y, re_model_scalar(), "")
    };
    Ok(js_str(js_replace_first(&r1, re_leading_nl(), "")))
}

/// Port of `upsertEnvVar` (`hermesYaml.js:117`).
pub fn upsert_env_var_value(env_text: Value, key: Value, value: Value) -> Result<Value, String> {
    let key_s = js_to_string(&key)?;
    let line = format!("{key_s}={}", js_to_string(&value)?);
    let re = env_key_regex(&key_s, false)?;
    let et_str = js_to_string(&env_text)?;
    if re.is_match(&et_str) {
        let et = req_str_method(&env_text, "envText", "replace")?;
        return Ok(js_str(js_replace_first(&et, &re, &line)));
    }
    // `envText.length > 0 && !envText.endsWith("\n") ? `${envText}\n${line}\n` : `${envText}${line}\n``
    match js_length(&env_text)? {
        JsLen::N(n) if n > 0 => {
            let et = req_str_method(&env_text, "envText", "endsWith")?;
            if et.ends_with('\n') {
                Ok(js_str(format!("{et}{line}\n")))
            } else {
                Ok(js_str(format!("{et}\n{line}\n")))
            }
        }
        _ => Ok(js_str(format!("{}{}\n", js_to_string(&env_text)?, line))),
    }
}

/// Port of `removeEnvVar` (`hermesYaml.js:124`).
pub fn remove_env_var_value(env_text: Value, key: Value) -> Result<Value, String> {
    let key_s = js_to_string(&key)?;
    let re = env_key_regex(&key_s, true)?;
    let et = req_str_method(&env_text, "envText", "replace")?;
    Ok(js_str(js_replace_first(&et, &re, "")))
}

/// Port of `has9RouterConfig` (`hermesYaml.js:130`).
pub fn has9_router_config_value(model_cfg: Value) -> Result<Value, String> {
    let base = obj_get(&model_cfg, "base_url");
    let Some(base) = base.filter(|b| js_truthy(b)) else {
        return Ok(js_bool(false));
    };
    let provider = obj_get(&model_cfg, "provider");
    let is_custom = provider.and_then(js_string).is_some_and(|p| p == "custom");
    if !is_custom {
        return Ok(js_bool(false));
    }
    let b = js_to_string(base)?;
    Ok(js_bool(
        b.contains("localhost") || b.contains("127.0.0.1") || b.contains("0.0.0.0"),
    ))
}

/// Port of `isCustomBlock` (`hermesYaml.js:137`).
pub fn is_custom_block_value(cfg: Value) -> Result<Value, String> {
    Ok(js_bool(
        obj_get(&cfg, "provider")
            .and_then(js_string)
            .is_some_and(|p| p == "custom"),
    ))
}

// ---------------------------------------------------------------------------
// stt helpers (private in JS; ported as Rust fns)
// ---------------------------------------------------------------------------

const STT_API_KEY_REF: &str = "${OPENAI_API_KEY}";

/// JS `\s`-aware whitespace set is handled by `is_js_space`; here we need the
/// line regexes from `parseSttBlock`:
/// `/^  \S/`, `/^  ([A-Za-z0-9_]+):[ \t]*(.*)$/`, `/^ {4,}\S/`,
/// `/^ {4,}([A-Za-z0-9_]+):[ \t]*(.*)$/` — compiled per call shape.
fn stt_kv2_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // `.` excludes \n \r U+2028 U+2029; `$` is end-of-line-string.
        // INFALLIBLE: fixed literal pattern.
        Regex::new("^  ([A-Za-z0-9_]+):[ \\t]*([^\\n\\r\u{2028}\u{2029}]*)$").unwrap()
    })
}

fn stt_kv4_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // INFALLIBLE: fixed literal pattern.
        Regex::new("^ {4,}([A-Za-z0-9_]+):[ \\t]*([^\\n\\r\u{2028}\u{2029}]*)$").unwrap()
    })
}

/// `value.replace(/^[ \t]*["']|["'][ \t]*$/g, "")`.
fn strip_yaml_quotes(value: &str) -> String {
    js_replace_all(value, re_strip_quotes(), "")
}

/// `(match[1] || "").split(/\r?\n/)` — pieces split on `\r\n` or `\n`.
fn js_split_crlf(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut end = i;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            out.push(&s[start..end]);
            start = i + 1;
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

/// `upsertSttDirect(body, key, value)` (private, `hermesYaml.js:203`).
fn stt_direct(body: &str, key: &str, value: &str) -> Result<String, String> {
    let re = Regex::new(&format!("(?m)^  {key}:[^\\r\\n]*"))
        .map_err(|e| format!("SyntaxError: Invalid regular expression: /^  {key}:/m: {e}"))?;
    if re.is_match(body) {
        return Ok(js_replace_first(body, &re, &format!("  {key}: {value}")));
    }
    let head = format!("  {key}: {value}\n");
    if !body.is_empty() && !body.ends_with('\n') {
        Ok(format!("{body}\n{head}"))
    } else {
        Ok(format!("{body}{head}"))
    }
}

/// `upsertSttOpenai(body, key, value)` (private, `hermesYaml.js:213`).
fn stt_openai(body: &str, key: &str, value: &str) -> Result<String, String> {
    let sub_re = sub_block_regex("openai")?;
    let Some(c) = js_match(body, &sub_re) else {
        let block = format!("  openai:\n    {key}: {value}\n");
        if !body.is_empty() && !body.ends_with('\n') {
            return Ok(format!("{body}\n{block}"));
        }
        return Ok(format!("{body}{block}"));
    };
    let sub = c.get(1).map(|m| m.as_str()).unwrap_or("");
    let kv_re = Regex::new(&format!("(?m)^ {{4}}{key}:[^\\r\\n]*"))
        .map_err(|e| format!("SyntaxError: Invalid regular expression: /^ {{4}}{key}:/m: {e}"))?;
    let sub_body = if kv_re.is_match(sub) {
        js_replace_first(sub, &kv_re, &format!("    {key}: {value}"))
    } else if sub.ends_with('\n') || sub.is_empty() {
        format!("{sub}    {key}: {value}\n")
    } else {
        format!("{sub}\n    {key}: {value}\n")
    };
    Ok(js_replace_first(
        body,
        &sub_re,
        &format!("  openai:\n{sub_body}"),
    ))
}

// ---------------------------------------------------------------------------
// stt exports
// ---------------------------------------------------------------------------

/// Port of `parseSttBlock` (`hermesYaml.js:165`).
pub fn parse_stt_block_value(yaml: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let Some(c) = js_match(&y, re_stt_block()) else {
        return Ok(Value::Null);
    };
    let body = c.get(1).map(|m| m.as_str()).unwrap_or("");
    let mut direct = Map::new();
    let mut openai = Map::new();
    let mut current: Option<String> = None;
    for line in js_split_crlf(body) {
        if re_two_space_key().is_match(line) {
            current = None;
            if let Some(kv) = stt_kv2_re().captures(line) {
                // group 2 is `(.*)$` — always present (possibly empty)
                let val = kv.get(2).map(|m| m.as_str()).unwrap_or("");
                if !val.is_empty() {
                    // INFALLIBLE: group 1 always participates.
                    let key = kv.get(1).unwrap().as_str().to_string();
                    direct.insert(key, js_str(strip_yaml_quotes(val)));
                } else {
                    // INFALLIBLE: group 1 always participates.
                    current = Some(kv.get(1).unwrap().as_str().to_string());
                }
            }
        } else if current.as_deref() == Some("openai")
            && re_four_space_key().is_match(line)
            && let Some(kv) = stt_kv4_re().captures(line)
        {
            let val = kv.get(2).map(|m| m.as_str()).unwrap_or("");
            if !val.is_empty() {
                // INFALLIBLE: group 1 always participates.
                let key = kv.get(1).unwrap().as_str().to_string();
                openai.insert(key, js_str(strip_yaml_quotes(val)));
            }
        }
    }
    let get = |m: &Map<String, Value>, k: &str| m.get(k).cloned().unwrap_or(Value::Null);
    Ok(js_obj(&[
        ("enabled", get(&direct, "enabled")),
        ("provider", get(&direct, "provider")),
        ("model", get(&openai, "model")),
        ("base_url", get(&openai, "base_url")),
        ("api_key", get(&openai, "api_key")),
    ]))
}

/// Port of `is9RouterStt` (`hermesYaml.js:196`).
pub fn is9_router_stt_value(cfg: Value) -> Result<Value, String> {
    let provider = obj_get(&cfg, "provider").and_then(js_string);
    let base_url = obj_get(&cfg, "base_url");
    let api_key = obj_get(&cfg, "api_key").and_then(js_string);
    Ok(js_bool(
        provider.as_deref() == Some("openai")
            && base_url.is_some_and(js_truthy)
            && api_key.as_deref() == Some(STT_API_KEY_REF),
    ))
}

/// Port of `buildSttBlock` (`hermesYaml.js:199`).
pub fn build_stt_block_value(model: Value, base_url: Value) -> Result<Value, String> {
    Ok(js_str(format!(
        "stt:\n  enabled: true\n  provider: \"openai\"\n  openai:\n    model: \"{}\"\n    base_url: \"{}\"\n    api_key: {STT_API_KEY_REF}\n",
        js_to_string(&model)?,
        js_to_string(&base_url)?
    )))
}

/// Port of `upsertStt9Router` (`hermesYaml.js:230`).
pub fn upsert_stt9_router_value(
    yaml: Value,
    model: Value,
    base_url: Value,
) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let body = js_match(&y, re_stt_block())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let Some(body) = body else {
        // `yaml.length === 0 ? "" : yaml.endsWith("\n") ? yaml : `${yaml}\n``
        let prefix = if y.is_empty() {
            String::new()
        } else if y.ends_with('\n') {
            y.clone()
        } else {
            format!("{y}\n")
        };
        let block = js_to_string(&build_stt_block_value(model, base_url)?)?;
        return Ok(js_str(format!("{prefix}{block}")));
    };
    let mut b = stt_direct(&body, "enabled", "true")?;
    b = stt_direct(&b, "provider", "\"openai\"")?;
    b = stt_openai(&b, "model", &format!("\"{}\"", js_to_string(&model)?))?;
    b = stt_openai(&b, "base_url", &format!("\"{}\"", js_to_string(&base_url)?))?;
    b = stt_openai(&b, "api_key", STT_API_KEY_REF)?;
    Ok(js_str(js_replace_first(
        &y,
        re_stt_block(),
        &format!("stt:\n{b}"),
    )))
}

/// Port of `removeStt9Router` (`hermesYaml.js:249`).
pub fn remove_stt9_router_value(yaml: Value) -> Result<Value, String> {
    let y = req_str_method(&yaml, "yaml", "match")?;
    let Some(c) = js_match(&y, re_stt_block()) else {
        return Ok(js_str(y));
    };
    let mut body = c.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
    body = js_replace_first(
        &body,
        &{
            // INFALLIBLE: fixed literal pattern.
            Regex::new("(?m)^  enabled:[ \\t]*[\"']?true[\"']?[ \\t]*\\r?\\n?").unwrap()
        },
        "",
    );
    body = js_replace_first(
        &body,
        &{
            // INFALLIBLE: fixed literal pattern.
            Regex::new("(?m)^  provider:[ \\t]*[\"']?openai[\"']?[ \\t]*\\r?\\n?").unwrap()
        },
        "",
    );
    let sub_re = sub_block_regex("openai")?;
    if let Some(sc) = js_match(&body, &sub_re) {
        let sub0 = sc.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
        let mut sb = sub0;
        for key in ["model", "base_url", "api_key"] {
            let re = Regex::new(&format!("(?m)^ {{4}}{key}:[^\\r\\n]*\\r?\\n?")).map_err(|e| {
                format!("SyntaxError: Invalid regular expression: /^ {{4}}{key}:/m: {e}")
            })?;
            sb = js_replace_first(&sb, &re, "");
        }
        let repl = if js_trim(&sb).is_empty() {
            String::new()
        } else {
            format!("  openai:\n{sb}")
        };
        body = js_replace_first(&body, &sub_re, &repl);
    }
    if js_trim(&body).is_empty() {
        let r = js_replace_first(&y, re_stt_block(), "");
        Ok(js_str(js_replace_first(&r, re_leading_nl(), "")))
    } else {
        Ok(js_str(js_replace_first(
            &y,
            re_stt_block(),
            &format!("stt:\n{body}"),
        )))
    }
}

// ---------------------------------------------------------------------------
// Route handler stubs — handler/IO layer (exec, fs writes, response
// shaping) is not ported here.
// ---------------------------------------------------------------------------

/// Next.js route handler stub — `child_process.exec` (`which`/`where
/// hermes`), fs reads/writes of `config.yaml`/`.env`, `NextResponse`.
pub async fn get(_request: Value) -> Result<Value, String> {
    Err("GET is a Next.js route handler (exec/fs/NextResponse), not ported".to_string())
}

/// Next.js route handler stub — `request.json`, fs writes,
/// `NextResponse`.
pub async fn post(_request: Value) -> Result<Value, String> {
    Err("POST is a Next.js route handler (request/fs/NextResponse), not ported".to_string())
}

/// Next.js route handler stub — fs reads/writes, `NextResponse`.
pub async fn delete(_request: Value) -> Result<Value, String> {
    Err("DELETE is a Next.js route handler (fs/NextResponse), not ported".to_string())
}

// Hermes settings YAML helpers — real-Rust port, migrated off the
// is a plain dependency.
//
// 1718-case corpus (807 recorded JS throws); `tests/unit.rs` pins
// corpus-derived expectations.

/// `get_hermes_root` — delegates to graduated ``.
pub fn get_hermes_root(a0: &Value) -> Result<Value, String> {
    get_hermes_root_value(a0.clone())
}

/// `get_profiles_root` — delegates to graduated ``.
pub fn get_profiles_root(a0: &Value) -> Result<Value, String> {
    get_profiles_root_value(a0.clone())
}

/// `is_valid_profile_name` — delegates to graduated ``.
pub fn is_valid_profile_name(a0: &Value) -> Result<Value, String> {
    is_valid_profile_name_value(a0.clone())
}

/// `resolve_hermes_home` — delegates to graduated ``.
pub fn resolve_hermes_home(a0: &Value, a1: &Value) -> Result<Value, String> {
    resolve_hermes_home_value(a0.clone(), a1.clone())
}

/// `aux_role_re` — delegates to graduated ``.
pub fn aux_role_re(a0: &Value) -> Result<Value, String> {
    aux_role_re_value(a0.clone())
}

/// `build_model_block` — delegates to graduated ``.
pub fn build_model_block(a0: &Value, a1: &Value) -> Result<Value, String> {
    build_model_block_value(a0.clone(), a1.clone())
}

/// `build_delegation_block` — delegates to graduated ``.
pub fn build_delegation_block(a0: &Value, a1: &Value) -> Result<Value, String> {
    build_delegation_block_value(a0.clone(), a1.clone())
}

/// `build_aux_role_block` — delegates to graduated ``.
pub fn build_aux_role_block(a0: &Value, a1: &Value, a2: &Value) -> Result<Value, String> {
    build_aux_role_block_value(a0.clone(), a1.clone(), a2.clone())
}

/// `parse_model_block` — delegates to graduated ``.
pub fn parse_model_block(a0: &Value) -> Result<Value, String> {
    parse_model_block_value(a0.clone())
}

/// `upsert_model_block` — delegates to graduated ``.
pub fn upsert_model_block(a0: &Value, a1: &Value) -> Result<Value, String> {
    upsert_model_block_value(a0.clone(), a1.clone())
}

/// `upsert_delegation_block` — delegates to graduated ``.
pub fn upsert_delegation_block(a0: &Value, a1: &Value) -> Result<Value, String> {
    upsert_delegation_block_value(a0.clone(), a1.clone())
}

/// `remove_delegation_block` — delegates to graduated ``.
pub fn remove_delegation_block(a0: &Value) -> Result<Value, String> {
    remove_delegation_block_value(a0.clone())
}

/// `upsert_aux_role` — delegates to graduated ``.
pub fn upsert_aux_role(a0: &Value, a1: &Value, a2: &Value) -> Result<Value, String> {
    upsert_aux_role_value(a0.clone(), a1.clone(), a2.clone())
}

/// `remove_aux_role` — delegates to graduated ``.
pub fn remove_aux_role(a0: &Value, a1: &Value) -> Result<Value, String> {
    remove_aux_role_value(a0.clone(), a1.clone())
}

/// `parse_aux_roles` — delegates to graduated ``.
pub fn parse_aux_roles(a0: &Value) -> Result<Value, String> {
    parse_aux_roles_value(a0.clone())
}

/// `parse_delegation_block` — delegates to graduated ``.
pub fn parse_delegation_block(a0: &Value) -> Result<Value, String> {
    parse_delegation_block_value(a0.clone())
}

/// `remove_model_block` — delegates to graduated ``.
pub fn remove_model_block(a0: &Value) -> Result<Value, String> {
    remove_model_block_value(a0.clone())
}

/// `upsert_env_var` — delegates to graduated ``.
pub fn upsert_env_var(a0: &Value, a1: &Value, a2: &Value) -> Result<Value, String> {
    upsert_env_var_value(a0.clone(), a1.clone(), a2.clone())
}

/// `remove_env_var` — delegates to graduated ``.
pub fn remove_env_var(a0: &Value, a1: &Value) -> Result<Value, String> {
    remove_env_var_value(a0.clone(), a1.clone())
}

/// `has9_router_config` — delegates to graduated ``.
pub fn has9_router_config(a0: &Value) -> Result<Value, String> {
    has9_router_config_value(a0.clone())
}

/// `is_custom_block` — delegates to graduated ``.
pub fn is_custom_block(a0: &Value) -> Result<Value, String> {
    is_custom_block_value(a0.clone())
}

/// `parse_stt_block` — delegates to graduated ``.
pub fn parse_stt_block(a0: &Value) -> Result<Value, String> {
    parse_stt_block_value(a0.clone())
}

/// `is9_router_stt` — delegates to graduated ``.
pub fn is9_router_stt(a0: &Value) -> Result<Value, String> {
    is9_router_stt_value(a0.clone())
}

/// `build_stt_block` — delegates to graduated ``.
pub fn build_stt_block(a0: &Value, a1: &Value) -> Result<Value, String> {
    build_stt_block_value(a0.clone(), a1.clone())
}

/// `upsert_stt9_router` — delegates to graduated ``.
pub fn upsert_stt9_router(a0: &Value, a1: &Value, a2: &Value) -> Result<Value, String> {
    upsert_stt9_router_value(a0.clone(), a1.clone(), a2.clone())
}

/// `remove_stt9_router` — delegates to graduated ``.
pub fn remove_stt9_router(a0: &Value) -> Result<Value, String> {
    remove_stt9_router_value(a0.clone())
}
