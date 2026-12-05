//! The Rust port of `open-sse/rtk/filters/`.
//!
//! Faithful transliteration of the JS filters: string-in/string-out transforms
//! used by the RTK token-saver pipeline. JS coercion (`String()`, `ToNumber`,
//! `.length` in UTF-16 units) is replicated where it affects output.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::sync::LazyLock;

// ---- constants mirrored from open-sse/rtk/constants.js ----
const DEPRECATION_KEEP: usize = 3;
const GREP_PER_FILE_MAX: usize = 10;
const FIND_PER_DIR_MAX: usize = 10;
const FIND_TOTAL_DIR_MAX: usize = 20;
const GIT_DIFF_HUNK_MAX_LINES: usize = 100;
const GIT_LOG_MAX_LINES: usize = 200;
const STATUS_MAX_FILES: usize = 10;
const STATUS_MAX_UNTRACKED: usize = 10;
const LS_EXT_SUMMARY_TOP: usize = 5;
const TREE_MAX_LINES: usize = 200;
const SEARCH_LIST_PER_DIR_MAX: usize = 10;
const SEARCH_LIST_TOTAL_DIR_MAX: usize = 20;
const SMART_TRUNCATE_HEAD: usize = 120;
const SMART_TRUNCATE_TAIL: usize = 60;
const SMART_TRUNCATE_MIN_LINES: usize = 250;

const LS_NOISE_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".cache",
    ".turbo",
    ".vercel",
    ".pytest_cache",
    ".mypy_cache",
    ".tox",
    ".venv",
    "venv",
    "env",
    "coverage",
    ".nyc_output",
    ".DS_Store",
    "Thumbs.db",
    ".idea",
    ".vscode",
    ".vs",
    "*.egg-info",
    ".eggs",
];

// ---- JS semantics helpers ----

fn is_undef(v: &Value) -> bool {
    crate::js::is_undefined(v)
}

/// `input.split("\n")` — JS throws a TypeError for non-string receivers.
/// `recv` is the source expression text used in V8's error message.
fn split_lines(v: &Value, recv: &str, direct_iter: bool) -> Result<Vec<String>, String> {
    let suffix = if direct_iter {
        " or its return value is not iterable"
    } else {
        ""
    };
    let s = match v {
        Value::String(s) => s.clone(),
        _ if is_undef(v) => {
            return Err(
                "TypeError: Cannot read properties of undefined (reading 'split')".to_string(),
            );
        }
        Value::Null => {
            return Err("TypeError: Cannot read properties of null (reading 'split')".to_string());
        }
        Value::Object(_) => {
            if let Some(units) = crate::js::string_units(v) {
                String::from_utf16_lossy(&units).to_string()
            } else {
                return Err(format!("TypeError: {recv}.split is not a function{suffix}"));
            }
        }
        _ => return Err(format!("TypeError: {recv}.split is not a function{suffix}")),
    };
    Ok(s.split('\n').map(|x| x.to_string()).collect())
}

/// JS `String(v)` coercion (subset: primitives + plain objects/arrays).
fn js_to_string(v: &Value) -> String {
    if crate::js::is_undefined(v) {
        return "undefined".to_string();
    }
    if let Some(n) = crate::js::as_number(v) {
        return crate::js::number_to_string(n);
    }
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                crate::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other if crate::js::is_undefined(other) => String::new(),
                other => js_to_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(units) = crate::js::string_units(v) {
                String::from_utf16_lossy(&units).to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS truthiness for the values these filters can receive.
fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0 && !x.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$num") {
                // $num marker: falsy for NaN, 0, -0
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .map(js_number_from_string)
                    .unwrap_or(f64::NAN);
                n != 0.0 && !n.is_nan()
            } else {
                true
            }
        }
    }
}

/// JS `ToNumber` for comparison operands (`>=`, `<`).
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_number_from_string(s),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(a) => {
            if a.is_empty() {
                0.0
            } else if a.len() == 1 {
                js_to_number(&a[0])
            } else {
                f64::NAN
            }
        }
        Value::Object(_) => crate::js::as_number(v).unwrap_or(f64::NAN),
    }
}

/// ECMAScript `Number(string)` for decimal/hex/bin/octal/Infinity/NaN.
fn js_number_from_string(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let lower = t.to_ascii_lowercase();
    if lower == "infinity" || lower == "+infinity" {
        return f64::INFINITY;
    }
    if lower == "-infinity" {
        return f64::NEG_INFINITY;
    }
    if lower == "nan" {
        return f64::NAN;
    }
    // radix literals: sign NOT allowed before 0x/0b/0o in JS Number()
    let (neg, body) = if let Some(rest) = t.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = t.strip_prefix('+') {
        (false, rest)
    } else {
        (false, t)
    };
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok().map(|v| v as f64)
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(bin, 2).ok().map(|v| v as f64)
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        u64::from_str_radix(oct, 8).ok().map(|v| v as f64)
    } else {
        // legacy octal "0777" is decimal in Number() (only strict-mode literals differ)
        body.parse::<f64>().ok()
    };
    match parsed {
        Some(v) => {
            if neg {
                -v
            } else {
                v
            }
        }
        None => f64::NAN,
    }
}

/// UTF-16 code-unit length (`s.length` in JS).
fn u16len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn out(s: String) -> Result<Value, String> {
    Ok(Value::String(s))
}

fn rx(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("static regex")
}

static RE_CARGO_ERR_CONT: LazyLock<regex::Regex> =
    LazyLock::new(|| rx(r"(?s)^\s*(-->|\||\d+\s*\||=)"));

// ---- filters ----

/// Port of `buildOutput` (`open-sse/rtk/filters/buildOutput.js:9`).
pub fn build_output(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    if lines.is_empty() {
        return match &input {
            Value::String(s) => out(s.clone()),
            _ => out(String::new()),
        };
    }

    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut deprecations: Vec<String> = Vec::new();
    let mut summary: Option<String> = None;
    let mut compiling_count = 0usize;
    let mut downloading_count = 0usize;
    let mut in_cargo_error = false;

    static RE_NPM_ERR: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^npm (ERR!|error)"));
    static RE_YARN_ERR: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^yarn error"));
    static RE_NPM_WARN_DEP: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"(?i)^npm warn deprecated"));
    static RE_NPM_WARN: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^npm warn"));
    static RE_YARN_WARN: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^yarn warn"));
    static RE_ERR_PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^error(\[|:)"));
    static RE_WARN_PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^warning(\[|:)"));
    static RE_ERROR_COLON: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^ERROR:"));
    static RE_ERR_BRACKET: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^\[ERROR\]"));
    static RE_BUILD_FAILED: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^BUILD FAILED"));
    static RE_WARN_BRACKET: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^\[WARNING\]"));
    static RE_COMPILING: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^\s*Compiling\s+\S+"));
    static RE_DOWNLOADING: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"(?i)^\s*Downloading\s+\S+"));
    static RE_FETCHING: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"(?i)^Fetching\s+"));
    static RE_SUMMARY: LazyLock<regex::Regex> = LazyLock::new(|| {
        rx(
            r"(?i)^(added|removed|changed|audited|installed)\s+\d+\s+package|^\s*Finished\s+|^BUILD SUCCESS|^\d+\s+(vulnerabilities|packages?|warnings?|errors?)|^Successfully (installed|built)|^To address .* issues|^Run `npm (audit|fund)`|packages are looking for funding",
        )
    });

    for line in &lines {
        let trimmed = line.trim();

        if in_cargo_error {
            if trimmed.is_empty() {
                in_cargo_error = false;
                continue;
            }
            if RE_CARGO_ERR_CONT.is_match(line) {
                errors.push(line.clone());
                continue;
            }
            in_cargo_error = false;
        }

        if trimmed.is_empty() {
            continue;
        }

        if RE_NPM_ERR.is_match(trimmed) || RE_YARN_ERR.is_match(trimmed) {
            errors.push(line.clone());
            continue;
        }
        if RE_NPM_WARN_DEP.is_match(trimmed) {
            deprecations.push(line.clone());
            continue;
        }
        if RE_NPM_WARN.is_match(trimmed) || RE_YARN_WARN.is_match(trimmed) {
            warnings.push(line.clone());
            continue;
        }
        if RE_ERR_PREFIX.is_match(trimmed) || trimmed.starts_with("error -->") {
            errors.push(line.clone());
            in_cargo_error = true;
            continue;
        }
        if RE_WARN_PREFIX.is_match(trimmed) || trimmed.starts_with("warning -->") {
            warnings.push(line.clone());
            in_cargo_error = true;
            continue;
        }
        if RE_ERROR_COLON.is_match(trimmed) {
            errors.push(line.clone());
            continue;
        }
        if RE_ERR_BRACKET.is_match(trimmed) || RE_BUILD_FAILED.is_match(trimmed) {
            errors.push(line.clone());
            continue;
        }
        if RE_WARN_BRACKET.is_match(trimmed) {
            warnings.push(line.clone());
            continue;
        }
        if RE_COMPILING.is_match(trimmed) {
            compiling_count += 1;
            continue;
        }
        if RE_DOWNLOADING.is_match(trimmed) || RE_FETCHING.is_match(trimmed) {
            downloading_count += 1;
            continue;
        }
        if RE_SUMMARY.is_match(trimmed) {
            summary = Some(match summary {
                Some(s) => format!("{s}\n{line}"),
                None => line.clone(),
            });
            continue;
        }
    }

    let mut result = String::new();
    for d in deprecations.iter().take(DEPRECATION_KEEP) {
        result.push_str(d);
        result.push('\n');
    }
    if deprecations.len() > DEPRECATION_KEEP {
        result.push_str(&format!(
            "... +{} more deprecated packages\n",
            deprecations.len() - DEPRECATION_KEEP
        ));
    }
    if compiling_count > 0 {
        result.push_str(&format!("Compiled {compiling_count} packages\n"));
    }
    if downloading_count > 0 {
        result.push_str(&format!("Downloaded {downloading_count} packages\n"));
    }
    for e in &errors {
        result.push_str(e);
        result.push('\n');
    }
    for w in warnings.iter().take(5) {
        result.push_str(w);
        result.push('\n');
    }
    if warnings.len() > 5 {
        result.push_str(&format!("... +{} more warnings\n", warnings.len() - 5));
    }
    if let Some(s) = &summary {
        result.push_str(s);
        result.push('\n');
    }

    let trimmed_end = result.trim_end_matches('\n').to_string();
    if trimmed_end.is_empty() {
        // JS: out.replace(/\n+$/,"") || input — input is the original string
        match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        }
    } else {
        out(trimmed_end)
    }
}

/// Port of `dedupLog` (`open-sse/rtk/filters/dedupLog.js:4`).
pub fn dedup_log(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    let mut out_lines: Vec<String> = Vec::new();
    let mut prev: Option<String> = None;
    let mut run_count = 0usize;
    let mut blank_streak = 0usize;

    macro_rules! flush_run {
        () => {
            if prev.is_some() && run_count > 1 {
                out_lines.push(format!("  ... ({} duplicate lines)", run_count - 1));
            }
        };
    }

    for line in &lines {
        if line.trim().is_empty() {
            if blank_streak < 1 {
                out_lines.push(line.clone());
            }
            blank_streak += 1;
            flush_run!();
            prev = None;
            run_count = 0;
            continue;
        }
        blank_streak = 0;
        if prev.as_deref() == Some(line.as_str()) {
            run_count += 1;
            continue;
        }
        flush_run!();
        out_lines.push(line.clone());
        prev = Some(line.clone());
        run_count = 1;
        if out_lines.len() >= 2000 {
            // DEDUP_LINE_MAX
            out_lines.push("... (truncated at 2000 lines)".to_string());
            return out(out_lines.join("\n"));
        }
    }
    flush_run!();
    out(out_lines.join("\n"))
}

/// Port of `find` (`open-sse/rtk/filters/find.js:5`).
pub fn find(input: Value) -> Result<Value, String> {
    let raw_lines = split_lines(&input, "input", false)?;
    let lines: Vec<String> = raw_lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        };
    }

    // Insertion-ordered dir -> basenames
    let mut dirs: Vec<String> = Vec::new();
    let mut by_dir: Vec<(String, Vec<String>)> = Vec::new();

    for path in &lines {
        let last_sep = path
            .rfind('/')
            .map(|i| i as isize)
            .max(path.rfind('\\').map(|i| i as isize))
            .map(|i| i as usize);
        let (dir, basename) = match last_sep {
            None => (".".to_string(), path.clone()),
            Some(idx) => {
                let d = if idx == 0 {
                    "/".to_string()
                } else {
                    path[..idx].to_string()
                };
                // JS: path.slice(0,lastSep) || "/" — empty string becomes "/"
                let d = if path[..idx].is_empty() {
                    "/".to_string()
                } else {
                    d
                };
                (d, path[idx + 1..].to_string())
            }
        };
        match by_dir.iter_mut().find(|(k, _)| *k == dir) {
            Some((_, v)) => v.push(basename),
            None => {
                dirs.push(dir.clone());
                by_dir.push((dir, vec![basename]));
            }
        }
    }

    dirs.sort();
    let mut result = format!("{} files in {} dirs:\n\n", lines.len(), dirs.len());
    for dir in dirs.iter().take(FIND_TOTAL_DIR_MAX) {
        let files = &by_dir.iter().find(|(k, _)| k == dir).unwrap().1;
        let label = dir.replace('\\', "/");
        result.push_str(&format!("{label}/  ({})\n", files.len()));
        for f in files.iter().take(FIND_PER_DIR_MAX) {
            result.push_str(&format!("  {f}\n"));
        }
        if files.len() > FIND_PER_DIR_MAX {
            result.push_str(&format!("  +{}\n", files.len() - FIND_PER_DIR_MAX));
        }
    }
    if dirs.len() > FIND_TOTAL_DIR_MAX {
        result.push_str(&format!(
            "\n+{} more dirs\n",
            dirs.len() - FIND_TOTAL_DIR_MAX
        ));
    }
    out(result)
}

/// `s.indexOf(ch)` returning a UTF-16 code-unit index (JS semantics).
fn u16_index_of(s: &str, needle: char, from: usize) -> Option<usize> {
    let n = needle as u32;
    for (idx, u) in s.encode_utf16().enumerate() {
        if idx >= from && u32::from(u) == n {
            return Some(idx);
        }
    }
    None
}

/// `s.lastIndexOf(ch)` returning a UTF-16 code-unit index.
fn u16_last_index_of(s: &str, needle: char) -> Option<usize> {
    let n = needle as u32;
    let mut found = None;
    for (idx, u) in s.encode_utf16().enumerate() {
        if u32::from(u) == n {
            found = Some(idx);
        }
    }
    found
}

/// `s.slice(start, end?)` by UTF-16 code units.
fn u16_slice_range(s: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let e = end.unwrap_or(units.len()).min(units.len());
    if start >= e {
        return String::new();
    }
    String::from_utf16_lossy(&units[start..e]).to_string()
}

/// Port of `gitDiff` (`open-sse/rtk/filters/gitDiff.js:5`).
pub fn git_diff(diff: Value, max_lines: Value) -> Result<Value, String> {
    let lines = split_lines(&diff, "diff", false)?;
    // JS default param: maxLines = 500 applies only for undefined.
    let max_lines_n = if is_undef(&max_lines) {
        500.0
    } else {
        js_to_number(&max_lines)
    };

    let mut result: Vec<String> = Vec::new();
    let mut current_file = String::new();
    let mut added = 0i64;
    let mut removed = 0i64;
    let mut in_hunk = false;
    let mut hunk_shown = 0usize;
    let mut hunk_skipped = 0usize;
    let mut was_truncated = false;
    let max_hunk_lines = GIT_DIFF_HUNK_MAX_LINES;

    'outer: for line in &lines {
        if line.starts_with("diff --git") {
            if hunk_skipped > 0 {
                result.push(format!("  ... ({hunk_skipped} lines truncated)"));
                was_truncated = true;
                hunk_skipped = 0;
            }
            if !current_file.is_empty() && (added > 0 || removed > 0) {
                result.push(format!("  +{added} -{removed}"));
            }
            // JS: line.split(" b/") then slice(1).join(" b/") — text after FIRST " b/"
            current_file = match line.find(" b/") {
                Some(i) => line[i + 3..].to_string(),
                None => "unknown".to_string(),
            };
            result.push(format!("\n{current_file}"));
            added = 0;
            removed = 0;
            in_hunk = false;
            hunk_shown = 0;
        } else if line.starts_with("@@") {
            if hunk_skipped > 0 {
                result.push(format!("  ... ({hunk_skipped} lines truncated)"));
                was_truncated = true;
                hunk_skipped = 0;
            }
            in_hunk = true;
            hunk_shown = 0;
            result.push(format!("  {line}"));
        } else if in_hunk {
            if line.starts_with('+') && !line.starts_with("+++") {
                added += 1;
                if hunk_shown < max_hunk_lines {
                    result.push(format!("  {line}"));
                    hunk_shown += 1;
                } else {
                    hunk_skipped += 1;
                }
            } else if line.starts_with('-') && !line.starts_with("---") {
                removed += 1;
                if hunk_shown < max_hunk_lines {
                    result.push(format!("  {line}"));
                    hunk_shown += 1;
                } else {
                    hunk_skipped += 1;
                }
            } else if hunk_shown > 0 && hunk_shown < max_hunk_lines && !line.starts_with('\\') {
                result.push(format!("  {line}"));
                hunk_shown += 1;
            }
        }

        // JS: result.length >= maxLines (NaN → false)
        if (result.len() as f64) >= max_lines_n && !max_lines_n.is_nan() {
            result.push("\n... (more changes truncated)".to_string());
            was_truncated = true;
            break 'outer;
        }
    }

    if hunk_skipped > 0 {
        result.push(format!("  ... ({hunk_skipped} lines truncated)"));
        was_truncated = true;
    }
    if !current_file.is_empty() && (added > 0 || removed > 0) {
        result.push(format!("  +{added} -{removed}"));
    }
    if was_truncated {
        result.push("[full diff: rtk git diff --no-compact]".to_string());
    }
    out(result.join("\n"))
}

/// Port of `gitLog` (`open-sse/rtk/filters/gitLog.js:6`).
pub fn git_log(text: Value, max_lines: Value) -> Result<Value, String> {
    if !js_truthy(&text) {
        return out(String::new());
    }
    let input = js_to_string(&text);
    let lines: Vec<String> = input.split('\n').map(|x| x.to_string()).collect();
    // JS default param: maxLines = 200 applies only for undefined.
    let max_lines_n = if is_undef(&max_lines) {
        GIT_LOG_MAX_LINES as f64
    } else {
        js_to_number(&max_lines)
    };

    static RE_COMMIT_PLAIN: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"(?i)^commit [0-9a-f]{7,40}$"));
    static RE_COMMIT_GRAPH: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"(?i)^[*|/\\ ]+commit [0-9a-f]{7,40}"));
    static RE_AUTHOR_DATE: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"(?i)^[*|/\\ ]*(Author|Date):"));
    static RE_SUBJECT: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^[*|/\\ ]*    \S"));
    static RE_STAT: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^\d+ file\w* changed"));
    static RE_DIFF_GIT: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^diff --git "));
    static RE_GRAPH_ONELINE: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"(?i)^[*|/\\ ]+([0-9a-f]{7,40}\s+.+)"));
    static RE_ONELINE: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^[0-9a-f]{7,40}\s+"));
    static RE_PURE_GRAPH: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^[*|/\\ ]+$"));
    static RE_HAS_GRAPH_CHAR: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"[*|/\\]"));

    let mut out_lines: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    let mut in_commit = false;
    let mut subject_seen = false;

    // pushLine: cap at maxLines (`out.length < maxLines`, NaN → false → all skipped)
    macro_rules! push_line {
        ($l:expr) => {{
            if (out_lines.len() as f64) < max_lines_n {
                out_lines.push($l);
            } else {
                skipped += 1;
            }
        }};
    }

    for raw in &lines {
        let line = raw.trim_end().to_string();
        let trimmed = line.trim().to_string();

        if RE_COMMIT_PLAIN.is_match(&trimmed) || RE_COMMIT_GRAPH.is_match(&trimmed) {
            in_commit = true;
            subject_seen = false;
            push_line!(line.clone());
            continue;
        }

        if in_commit {
            if RE_AUTHOR_DATE.is_match(&trimmed) {
                push_line!(trimmed.clone());
                continue;
            }
            if trimmed.is_empty() {
                continue;
            }
            if !subject_seen && RE_SUBJECT.is_match(&line) {
                push_line!(format!("  Subject: {trimmed}"));
                subject_seen = true;
                continue;
            }
            if RE_STAT.is_match(&trimmed) {
                push_line!(format!("  {trimmed}"));
                continue;
            }
            if RE_DIFF_GIT.is_match(&trimmed) {
                push_line!("  ... diff body omitted".to_string());
                continue;
            }
            continue;
        }

        if let Some(caps) = RE_GRAPH_ONELINE.captures(&trimmed) {
            push_line!(caps[1].to_string());
            continue;
        }
        // JS: /^[0-9a-f]{7,40}\s+/ — no /i flag in source (lowercase hex only)
        if RE_ONELINE.is_match(&trimmed) {
            push_line!(trimmed.clone());
            continue;
        }
        if RE_PURE_GRAPH.is_match(&trimmed) && RE_HAS_GRAPH_CHAR.is_match(&trimmed) {
            continue;
        }
        push_line!(trimmed.clone());
    }

    if skipped > 0 {
        out_lines.push(format!("... ({skipped} more lines)"));
    }

    let result = out_lines.join("\n");
    if result.is_empty() && !input.is_empty() {
        return out(input);
    }
    if u16len(&result) > u16len(&input) {
        return out(input);
    }
    out(result)
}

/// Port of `gitStatus` (`open-sse/rtk/filters/gitStatus.js:13`).
pub fn git_status(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    if lines.len() == 1 && lines[0].trim().is_empty() {
        return out("Clean working tree".to_string());
    }

    static RE_LONG_BRANCH: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^On branch (\S+)"));
    static RE_PORCELAIN: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^[ MADRCU?!][ MADRCU?!] "));
    static RE_LONG_MATCH: LazyLock<regex::Regex> =
        LazyLock::new(|| rx(r"^\s*(modified|new file|deleted|renamed|both modified):\s+(.+)$"));
    static RE_HASH_PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^##\s*"));

    let mut branch = String::new();
    let mut staged_files: Vec<String> = Vec::new();
    let mut modified_files: Vec<String> = Vec::new();
    let mut untracked_files: Vec<String> = Vec::new();
    let mut staged = 0i64;
    let mut modified = 0i64;
    let mut untracked = 0i64;
    let mut conflicts = 0i64;

    for raw in &lines {
        if raw.trim().is_empty() {
            continue;
        }
        if let Some(caps) = RE_LONG_BRANCH.captures(raw) {
            branch = caps[1].to_string();
            continue;
        }
        if raw.starts_with("##") {
            branch = RE_HASH_PREFIX.replace(raw, "").to_string();
            continue;
        }
        if u16len(raw) >= 3 && RE_PORCELAIN.is_match(raw) {
            let x = raw.chars().next().unwrap_or('\0');
            let y = raw.chars().nth(1).unwrap_or('\0');
            let file = u16_slice_range(raw, 3, None);
            if u16_slice_range(raw, 0, Some(2)) == "??" {
                untracked += 1;
                untracked_files.push(file);
                continue;
            }
            if matches!(x, 'M' | 'A' | 'D' | 'R' | 'C') {
                staged += 1;
                staged_files.push(file.clone());
            } else if x == 'U' {
                conflicts += 1;
            }
            if y == 'M' || y == 'D' {
                modified += 1;
                modified_files.push(file);
            }
            continue;
        }
        if let Some(caps) = RE_LONG_MATCH.captures(raw) {
            let kind = caps[1].to_string();
            let path = caps[2].trim().to_string();
            match kind.as_str() {
                "both modified" => conflicts += 1,
                "modified" | "deleted" => {
                    modified += 1;
                    modified_files.push(path);
                }
                "new file" | "renamed" => {
                    staged += 1;
                    staged_files.push(path);
                }
                _ => {}
            }
            continue;
        }
    }

    let mut result = String::new();
    if !branch.is_empty() {
        result.push_str(&format!("* {branch}\n"));
    }
    if staged > 0 {
        result.push_str(&format!("+ Staged: {staged} files\n"));
        for f in staged_files.iter().take(STATUS_MAX_FILES) {
            result.push_str(&format!("   {f}\n"));
        }
        if staged_files.len() > STATUS_MAX_FILES {
            result.push_str(&format!(
                "   ... +{} more\n",
                staged_files.len() - STATUS_MAX_FILES
            ));
        }
    }
    if modified > 0 {
        result.push_str(&format!("~ Modified: {modified} files\n"));
        for f in modified_files.iter().take(STATUS_MAX_FILES) {
            result.push_str(&format!("   {f}\n"));
        }
        if modified_files.len() > STATUS_MAX_FILES {
            result.push_str(&format!(
                "   ... +{} more\n",
                modified_files.len() - STATUS_MAX_FILES
            ));
        }
    }
    if untracked > 0 {
        result.push_str(&format!("? Untracked: {untracked} files\n"));
        for f in untracked_files.iter().take(STATUS_MAX_UNTRACKED) {
            result.push_str(&format!("   {f}\n"));
        }
        if untracked_files.len() > STATUS_MAX_UNTRACKED {
            result.push_str(&format!(
                "   ... +{} more\n",
                untracked_files.len() - STATUS_MAX_UNTRACKED
            ));
        }
    }
    if conflicts > 0 {
        result.push_str(&format!("conflicts: {conflicts} files\n"));
    }
    if staged == 0 && modified == 0 && untracked == 0 && conflicts == 0 {
        result.push_str("clean — nothing to commit\n");
    }
    out(result.trim_end_matches('\n').to_string())
}

/// Port of `grep` (`open-sse/rtk/filters/grep.js:5`).
pub fn grep(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", true)?;

    static RE_DIGITS: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"^[0-9]+$"));

    // Insertion-ordered file -> [(lineNum, content)]
    let mut order: Vec<String> = Vec::new();
    let mut by_file: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut total = 0usize;

    for line in &lines {
        // splitn(3, ':') — only first two colons, by UTF-16 index
        let first = u16_index_of(line, ':', 0);
        let (first, second) = match first {
            None => continue,
            Some(f) => match u16_index_of(line, ':', f + 1) {
                None => continue,
                Some(s) => (f, s),
            },
        };
        let file = u16_slice_range(line, 0, Some(first));
        let line_num_str = u16_slice_range(line, first + 1, Some(second));
        let content = u16_slice_range(line, second + 1, None);
        if !RE_DIGITS.is_match(&line_num_str) {
            continue;
        }
        total += 1;
        match by_file.iter_mut().find(|(k, _)| *k == file) {
            Some((_, v)) => v.push((line_num_str, content)),
            None => {
                order.push(file.clone());
                by_file.push((file, vec![(line_num_str, content)]));
            }
        }
    }

    if total == 0 {
        return match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        };
    }

    order.sort();
    let mut result = format!("{total} matches in {}F:\n\n", order.len());
    for file in &order {
        let matches = &by_file.iter().find(|(k, _)| k == file).unwrap().1;
        result.push_str(&format!("[file] {file} ({}):\n", matches.len()));
        for (line_num, content) in matches.iter().take(GREP_PER_FILE_MAX) {
            result.push_str(&format!("  {:>4}: {}\n", line_num, content.trim()));
        }
        if matches.len() > GREP_PER_FILE_MAX {
            result.push_str(&format!("  +{}\n", matches.len() - GREP_PER_FILE_MAX));
        }
        result.push('\n');
    }
    out(result)
}

/// Port of `ls` (`open-sse/rtk/filters/ls.js:34`).
pub fn ls(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", true)?;

    static RE_LS_DATE: LazyLock<regex::Regex> = LazyLock::new(|| {
        rx(
            r"\s+(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+\d{1,2}\s+(\d{4}|\d{2}:\d{2})\s+",
        )
    });
    static RE_WS: LazyLock<regex::Regex> = LazyLock::new(|| rx(r"\s+"));

    fn human_size(bytes: i64) -> String {
        if bytes >= 1_048_576 {
            format!("{:.1}M", bytes as f64 / 1_048_576.0)
        } else if bytes >= 1024 {
            format!("{:.1}K", bytes as f64 / 1024.0)
        } else {
            format!("{bytes}B")
        }
    }

    // JS Number(token) + Number.isInteger + String(n) === token:
    // canonical integer strings only.
    fn canonical_int(token: &str) -> Option<i64> {
        // JS Number() trims; String(n) must equal the ORIGINAL token (no trim).
        let n = js_number_from_string(token);
        if !n.is_finite() || n.fract() != 0.0 {
            return None;
        }
        let canon = crate::js::number_to_string(n);
        if canon != token {
            return None;
        }
        if n >= i64::MIN as f64 && n <= i64::MAX as f64 {
            Some(n as i64)
        } else {
            None
        }
    }

    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    // insertion-ordered ext -> count (JS Map preserves first-seen order)
    let mut ext_order: Vec<String> = Vec::new();
    let mut by_ext: Vec<(String, i64)> = Vec::new();

    for line in &lines {
        if line.starts_with("total ") || line.is_empty() {
            continue;
        }
        // parseLsLine
        let m = match RE_LS_DATE.find(line) {
            None => continue,
            Some(m) => m,
        };
        let name = u16_slice_range(line, m.end(), None);
        let before_date = u16_slice_range(line, 0, Some(m.start()));
        let before_parts: Vec<&str> = RE_WS
            .split(&before_date)
            .filter(|p| !p.is_empty())
            .collect();
        if before_parts.len() < 4 {
            continue;
        }
        let perms = before_parts[0];
        let file_type = perms.chars().next().unwrap_or('\0');
        let mut size = 0i64;
        for part in before_parts.iter().rev() {
            if let Some(n) = canonical_int(part) {
                size = n;
                break;
            }
        }
        if name == "." || name == ".." {
            continue;
        }
        if LS_NOISE_DIRS.contains(&name.as_str()) {
            continue;
        }
        if file_type == 'd' {
            dirs.push(name);
        } else if file_type == '-' || file_type == 'l' {
            let dot = u16_last_index_of(&name, '.');
            let ext = match dot {
                Some(d) if d > 0 => u16_slice_range(&name, d, None),
                _ => "no ext".to_string(),
            };
            match by_ext.iter_mut().find(|(k, _)| *k == ext) {
                Some((_, c)) => *c += 1,
                None => {
                    ext_order.push(ext.clone());
                    by_ext.push((ext, 1));
                }
            }
            files.push((name, human_size(size)));
        }
    }
    let _ = ext_order;

    if dirs.is_empty() && files.is_empty() {
        return match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        };
    }

    let mut result = String::new();
    for d in &dirs {
        result.push_str(&format!("{d}/\n"));
    }
    for (name, size) in &files {
        result.push_str(&format!("{name}  {size}\n"));
    }

    let mut summary = format!("\nSummary: {} files, {} dirs", files.len(), dirs.len());
    if !by_ext.is_empty() {
        // sort by count desc, stable (JS Array.prototype.sort is stable)
        let mut sorted: Vec<(String, i64)> = by_ext.clone();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.1));
        let parts: Vec<String> = sorted
            .iter()
            .take(LS_EXT_SUMMARY_TOP)
            .map(|(e, c)| format!("{c} {e}"))
            .collect();
        summary.push_str(&format!(" ({})", parts.join(", ")));
        if sorted.len() > LS_EXT_SUMMARY_TOP {
            // JS inserts ", +N more" BEFORE the closing paren
            summary.pop(); // remove ')'
            summary.push_str(&format!(", +{} more)", sorted.len() - LS_EXT_SUMMARY_TOP));
        }
    }
    result.push_str(&summary);
    out(result)
}

/// Port of `readNumbered` (`open-sse/rtk/filters/readNumbered.js:7`).
pub fn read_numbered(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    if lines.len() < SMART_TRUNCATE_MIN_LINES {
        return match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        };
    }
    let head = &lines[..SMART_TRUNCATE_HEAD.min(lines.len())];
    let tail_start = lines.len().saturating_sub(SMART_TRUNCATE_TAIL);
    let tail = &lines[tail_start..];
    let cut = lines.len() - head.len() - tail.len();
    let mut out_lines: Vec<String> = head.to_vec();
    out_lines.push(format!("... +{cut} lines truncated (file continues)"));
    out_lines.extend(tail.iter().cloned());
    out(out_lines.join("\n"))
}

/// Port of `searchList` (`open-sse/rtk/filters/searchList.js:7`).
pub fn search_list(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    if lines.is_empty() {
        return out(String::new());
    }
    let header = lines[0].clone();
    let rest = &lines[1..];

    let mut paths: Vec<String> = Vec::new();
    for raw in rest {
        let t = raw.trim().to_string();
        if !t.starts_with("- ") {
            continue;
        }
        paths.push(u16_slice_range(&t, 2, None));
    }
    if paths.is_empty() {
        return match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        };
    }

    let mut dir_order: Vec<String> = Vec::new();
    let mut by_dir: Vec<(String, Vec<String>)> = Vec::new();
    for p in &paths {
        let slash = u16_last_index_of(p, '/');
        let (dir, name) = match slash {
            None => (".".to_string(), p.clone()),
            Some(s) => {
                let d = u16_slice_range(p, 0, Some(s));
                let d = if d.is_empty() { "/".to_string() } else { d };
                (d, u16_slice_range(p, s + 1, None))
            }
        };
        match by_dir.iter_mut().find(|(k, _)| *k == dir) {
            Some((_, v)) => v.push(name),
            None => {
                dir_order.push(dir.clone());
                by_dir.push((dir, vec![name]));
            }
        }
    }

    dir_order.sort();
    let mut result = format!(
        "{header}\n{} files in {} dirs:\n\n",
        paths.len(),
        dir_order.len()
    );
    for dir in dir_order.iter().take(SEARCH_LIST_TOTAL_DIR_MAX) {
        let names = &by_dir.iter().find(|(k, _)| k == dir).unwrap().1;
        result.push_str(&format!("{dir}/ ({}):\n", names.len()));
        for n in names.iter().take(SEARCH_LIST_PER_DIR_MAX) {
            result.push_str(&format!("  {n}\n"));
        }
        if names.len() > SEARCH_LIST_PER_DIR_MAX {
            result.push_str(&format!("  +{}\n", names.len() - SEARCH_LIST_PER_DIR_MAX));
        }
        result.push('\n');
    }
    if dir_order.len() > SEARCH_LIST_TOTAL_DIR_MAX {
        result.push_str(&format!(
            "+{} more dirs\n",
            dir_order.len() - SEARCH_LIST_TOTAL_DIR_MAX
        ));
    }
    out(result.trim_end_matches('\n').to_string())
}

/// Port of `smartTruncate` (`open-sse/rtk/filters/smartTruncate.js:5`).
pub fn smart_truncate(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    if lines.len() < SMART_TRUNCATE_MIN_LINES {
        return match &input {
            Value::String(s) => out(s.clone()),
            Value::Object(_) => {
                if let Some(units) = crate::js::string_units(&input) {
                    out(String::from_utf16_lossy(&units).to_string())
                } else {
                    out(String::new())
                }
            }
            _ => out(String::new()),
        };
    }
    let head = &lines[..SMART_TRUNCATE_HEAD];
    let tail = &lines[lines.len() - SMART_TRUNCATE_TAIL..];
    let cut = lines.len() - head.len() - tail.len();
    let mut out_lines: Vec<String> = head.to_vec();
    out_lines.push(format!("... +{cut} lines truncated"));
    out_lines.extend(tail.iter().cloned());
    out(out_lines.join("\n"))
}

/// Port of `tree` (`open-sse/rtk/filters/tree.js:5`).
pub fn tree(input: Value) -> Result<Value, String> {
    let lines = split_lines(&input, "input", false)?;
    if lines.is_empty() {
        return out(String::new());
    }

    let mut filtered: Vec<String> = Vec::new();
    for line in &lines {
        if line.contains("director") && line.contains("file") {
            continue;
        }
        if line.trim().is_empty() && filtered.is_empty() {
            continue;
        }
        filtered.push(line.clone());
    }
    while filtered
        .last()
        .map(|l| l.trim().is_empty())
        .unwrap_or(false)
    {
        filtered.pop();
    }

    if filtered.len() > TREE_MAX_LINES {
        let cut = filtered.len() - TREE_MAX_LINES;
        let head: Vec<String> = filtered[..TREE_MAX_LINES].to_vec();
        return out(format!("{}\n... +{cut} more lines", head.join("\n")));
    }
    out(filtered.join("\n"))
}
