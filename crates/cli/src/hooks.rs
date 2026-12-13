//! The Rust port of `cli/hooks/` (unit `hooks/` under the `9router` package).
//!
//! Only `summarizeNpmError` is portable: every other export touches the
//! filesystem, `child_process`, the network, `process.env`/`os.homedir()`, or

#![forbid(unsafe_code)]

use js_values::js;
use js_values::utf16;

/// JS `String.prototype.trim` whitespace: Unicode White_Space plus U+FEFF
/// (which Rust's `char::is_whitespace` does not include).
fn is_js_trim_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn js_trim(s: &str) -> &str {
    let start = s
        .char_indices()
        .find(|&(_, c)| !is_js_trim_ws(c))
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    let end = s
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_js_trim_ws(c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(start);
    &s[start..end.max(start)]
}

/// JS `text.split(/\r?\n/)`: split on `\n`, absorbing one preceding `\r`.
fn js_split_lines(s: &str) -> Vec<&str> {
    s.split('\n')
        .map(|piece| piece.strip_suffix('\r').unwrap_or(piece))
        .collect()
}

/// `version[^\n\r\u{2028}\u{2029}]*not found` (case-insensitive on the
/// already-lowercased text): a "version" occurrence followed, on the same
/// line (no \n/\r/U+2028/U+2029 between), by "not found".
fn has_version_not_found(lower: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = lower[from..].find("version") {
        let v = from + rel + "version".len();
        let tail = &lower[v..];
        let line_end = tail
            .find(['\n', '\r', '\u{2028}', '\u{2029}'])
            .unwrap_or(tail.len());
        if tail[..line_end].contains("not found") {
            return true;
        }
        from = v;
    }
    false
}

fn after_first<'a>(text: &'a str, needle: &str) -> Option<&'a str> {
    text.find(needle).map(|i| &text[i + needle.len()..])
}

/// Port of `summarizeNpmError` (`cli/hooks/sqliteRuntime.js:85`).
///
/// `stderr = ""` default: `None` (JS `undefined`) maps to the empty string.
/// `String(stderr)` on a string is the identity. `.slice(0, 200)` is in UTF-16
/// code units, so the result goes through `js::utf16_string` to preserve a
/// possible cut surrogate pair exactly as JS would produce it.
pub fn summarize_npm_error_value(stderr: Option<String>) -> Result<serde_json::Value, String> {
    let text = stderr.unwrap_or_default();
    let lower = text.to_ascii_lowercase();

    // Hand-rolled equivalents of the JS regex table (no `regex` dep in the
    // merged crate). Patterns are plain alternations of literals except the
    // last, `version[^\n\r\u{2028}\u{2029}]*not found`, matched by find +
    // line-bound scan below.
    if [
        "enotfound",
        "etimedout",
        "eai_again",
        "network",
        "getaddrinfo",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Ok(serde_json::Value::String(
            "No internet connection or registry unreachable".into(),
        ));
    }
    if ["eacces", "eperm", "permission denied"]
        .iter()
        .any(|p| lower.contains(p))
    {
        return Ok(serde_json::Value::String(
            "Permission denied (check folder permissions)".into(),
        ));
    }
    if ["enospc", "no space"].iter().any(|p| lower.contains(p)) {
        return Ok(serde_json::Value::String("Not enough disk space".into()));
    }
    if [
        "node-gyp",
        "gyp err",
        "python",
        "msbuild",
        "visual studio",
        "xcode",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return Ok(serde_json::Value::String(
            "Missing build tools (Xcode CLT / Python / VS Build Tools)".into(),
        ));
    }
    if lower.contains("etarget") || has_version_not_found(&lower) {
        return Ok(serde_json::Value::String(
            "Package version not found on registry".into(),
        ));
    }

    // /npm ERR! ([^\n\r\u{2028}\u{2029}]+)/ — first match; the capture
    // class excludes \n, \r, U+2028, U+2029 (mirroring JS `.`).
    if let Some(rest) = after_first(&text, "npm ERR! ") {
        let end = rest
            .find(['\n', '\r', '\u{2028}', '\u{2029}'])
            .unwrap_or(rest.len());
        let cap = &rest[..end];
        if !cap.is_empty() {
            let units = utf16::units(cap);
            return Ok(js::utf16_string(utf16::slice_units(&units, 0, 200)));
        }
    }

    let trimmed = js_trim(&text);
    let last_line = js_split_lines(trimmed).into_iter().rfind(|l| !l.is_empty());
    match last_line {
        Some(line) => {
            let units = utf16::units(line);
            Ok(js::utf16_string(utf16::slice_units(&units, 0, 200)))
        }
        None => Ok(serde_json::Value::String("Unknown error".into())),
    }
}

/// `summarizeNpmError(stderr = "")` -> the one-line npm-error summary.
///
/// Port of `summarizeNpmError` (`cli/hooks/sqliteRuntime.js:85`).
/// `None` maps to JS `undefined` -> the `""` default.
pub fn summarize_npm_error(stderr: Option<&str>) -> Result<String, String> {
    let out = summarize_npm_error_value(stderr.map(str::to_string))?;
    match out {
        serde_json::Value::String(s) => Ok(s),
        other => Err(format!("summarize_npm_error: unexpected result {other}")),
    }
}
