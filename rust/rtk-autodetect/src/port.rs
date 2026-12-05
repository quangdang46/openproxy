//! Port of `open-sse/rtk/autodetect.js` — `autoDetectFilter`.
//!
//! The JS function returns a filter *function*; the port returns the filter
//! name (`FILTERS` constant string) or `null`, and the JS adapter maps the
//! name back to the function. All scanning runs on UTF-16 code units and
//! replicates JS regex semantics by hand: `/m` `^`/`$` match after/before
//! every JS LineTerminator (`\n`, `\r`, ` `, ` ` — each char a
//! separate boundary, so `\r\n` yields a phantom empty line), `\s`/`\S`/`\d`
//! use the JS definitions, `i`-flag uses ASCII case fold plus the JS simple
//! folds U+017F→s and U+212A→k.

use serde_json::Value;

const DETECT_WINDOW: usize = 1024;
const READ_NUMBERED_MIN_HIT_RATIO: f64 = 0.7;
const SMART_TRUNCATE_MIN_LINES: usize = 250;

// FILTERS constants (open-sse/rtk/constants.js)
const N_GIT_LOG: &str = "git-log";
const N_GIT_DIFF: &str = "git-diff";
const N_GIT_STATUS: &str = "git-status";
const N_BUILD_OUTPUT: &str = "build-output";
const N_GREP: &str = "grep";
const N_FIND: &str = "find";
const N_TREE: &str = "tree";
const N_LS: &str = "ls";
const N_SEARCH_LIST: &str = "search-list";
const N_READ_NUMBERED: &str = "read-numbered";
const N_DEDUP_LOG: &str = "dedup-log";
const N_SMART_TRUNCATE: &str = "smart-truncate";

fn is_undef(v: &Value) -> bool {
    crate::js::is_undefined(v)
}

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// JS `ToNumber` subset for the `.length`/`>` comparisons.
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
        Value::String(s) => js_str_to_number(s),
        _ => {
            if let Some(u) = crate::js::string_units(v) {
                return js_str_to_number(&String::from_utf16_lossy(&u));
            }
            if let Some(f) = crate::js::as_number(v) {
                return f;
            }
            f64::NAN
        }
    }
}

/// ECMAScript `ToNumber` on a string primitive (trim, "", Infinity, 0x/0o/0b).
fn js_str_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| is_js_space_char(c));
    if t.is_empty() {
        return 0.0;
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let body = if neg { -1.0 } else { 1.0 };
    let lower = rest.to_ascii_lowercase();
    if lower == "infinity" {
        return if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let parsed = if let Some(h) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).map(|v| v as f64).ok()
    } else if let Some(o) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
        u64::from_str_radix(o, 8).map(|v| v as f64).ok()
    } else if let Some(b) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
        u64::from_str_radix(b, 2).map(|v| v as f64).ok()
    } else {
        // JS decimal grammar ⊂ Rust float grammar for typical inputs.
        rest.parse::<f64>().ok()
    };
    match parsed {
        Some(f) => body * f,
        None => f64::NAN,
    }
}

fn is_js_space_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn is_js_space(u: u16) -> bool {
    matches!(
        u,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

fn is_js_digit(u: u16) -> bool {
    (0x30..=0x39).contains(&u)
}

/// JS simple case fold for the chars that appear in the /i patterns:
/// ASCII letters plus U+017F (ſ→s) and U+212A (K→k).
fn js_fold(u: u16) -> u16 {
    match u {
        0x41..=0x5a => u + 0x20,
        0x017f => 0x73,
        0x212a => 0x6b,
        _ => u,
    }
}

/// `eq` where `pat` is already lowercase ASCII and `u` is folded per JS /i/.
fn ci_starts_with(u: &[u16], pat: &[u16]) -> bool {
    u.len() >= pat.len()
        && u[..pat.len()]
            .iter()
            .zip(pat.iter())
            .all(|(&a, &b)| js_fold(a) == b)
}

fn starts_with(u: &[u16], pat: &[u16]) -> bool {
    u.len() >= pat.len() && &u[..pat.len()] == pat
}

fn lit(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Split on every JS LineTerminator char — each terminator is its own
/// boundary, so `\r\n` produces a phantom empty segment (JS `/m` semantics).
fn regex_segments(u: &[u16]) -> Vec<&[u16]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &c) in u.iter().enumerate() {
        if matches!(c, 0x0a | 0x0d | 0x2028 | 0x2029) {
            out.push(&u[start..i]);
            start = i + 1;
        }
    }
    out.push(&u[start..]);
    out
}

/// `head.split("\n")` — only LF splits; `\r`/` `/` ` stay in the line.
fn split_lf(u: &[u16]) -> Vec<&[u16]> {
    u.split(|&c| c == 0x0a).collect()
}

/// JS `String.prototype.trim` — both ends, JS whitespace set.
fn js_trim(u: &[u16]) -> &[u16] {
    let mut s = 0;
    let mut e = u.len();
    while s < e && is_js_space(u[s]) {
        s += 1;
    }
    while e > s && is_js_space(u[e - 1]) {
        e -= 1;
    }
    &u[s..e]
}

fn index_of_u16(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    crate::utf16::index_of(hay, needle, from)
}

fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => crate::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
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
                if let Some(x) = crate::js::as_number(v) {
                    return crate::js::number_to_string(x);
                }
                if let Some(u) = crate::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
            }
            "[object Object]".to_string()
        }
    }
}

// ---- JS regex ports (hand-rolled on UTF-16 units) ---------------------------

/// `/^[*|/\\ ]*commit [0-9a-f]{7,40}$/` on one regex segment (full match).
fn is_git_log_segment(seg: &[u16]) -> bool {
    let mut i = 0;
    while i < seg.len() && matches!(seg[i], 0x2a | 0x7c | 0x2f | 0x5c | 0x20) {
        i += 1;
    }
    let rest = &seg[i..];
    let kw = lit("commit ");
    if !starts_with(rest, &kw) {
        return false;
    }
    let hex = &rest[kw.len()..];
    (7..=40).contains(&hex.len())
        && hex
            .iter()
            .all(|&c| (0x30..=0x39).contains(&c) || (0x61..=0x66).contains(&c))
}

fn any_segment_matches(u: &[u16], f: impl Fn(&[u16]) -> bool) -> bool {
    regex_segments(u).iter().any(|s| f(s))
}

fn re_git_log(head: &[u16]) -> bool {
    any_segment_matches(head, is_git_log_segment)
}

fn re_git_diff(head: &[u16]) -> bool {
    let p = lit("diff --git ");
    any_segment_matches(head, |s| starts_with(s, &p))
}

fn re_git_diff_hunk(head: &[u16]) -> bool {
    let p = lit("@@ ");
    any_segment_matches(head, |s| starts_with(s, &p))
}

/// `/^On branch |^nothing to commit|^Changes (not |to be )|^Untracked files:/m`
fn re_git_status(head: &[u16]) -> bool {
    const ALTS: &[&str] = &[
        "On branch ",
        "nothing to commit",
        "Changes not ",
        "Changes to be ",
        "Untracked files:",
    ];
    let pats: Vec<Vec<u16>> = ALTS.iter().map(|s| lit(s)).collect();
    any_segment_matches(head, |s| pats.iter().any(|p| starts_with(s, p)))
}

/// One alternative of RE_BUILD_OUTPUT's `/i` group, as a matcher on a segment.
enum BuildAlt {
    /// literal prefix, case-insensitive (already lowercase)
    Lit(Vec<u16>),
    /// `\s*` + word(ci) + `\s+` + `\S+`
    WsWordWsNonSpace(Vec<u16>),
    /// `added ` + digits + ` package` (ci)
    AddedDigitsPackage,
    /// `\s*` + word(ci) + `\s+` (no trailing \S requirement)
    WsWordWs(Vec<u16>),
}

fn skip_js_space(u: &[u16], mut i: usize) -> usize {
    while i < u.len() && is_js_space(u[i]) {
        i += 1;
    }
    i
}

fn word_ci_at(u: &[u16], i: usize, word: &[u16]) -> Option<usize> {
    if u.len() >= i + word.len()
        && u[i..i + word.len()]
            .iter()
            .zip(word.iter())
            .all(|(&a, &b)| js_fold(a) == b)
    {
        Some(i + word.len())
    } else {
        None
    }
}

/// `\d+` then `tail`, all under JS `/i` case folding.
fn ci_digits_then(u: &[u16], i: usize, tail: &[u16]) -> bool {
    let mut j = i;
    while j < u.len() && is_js_digit(u[j]) {
        j += 1;
    }
    j > i
        && u.len() >= j + tail.len()
        && u[j..j + tail.len()]
            .iter()
            .zip(tail.iter())
            .all(|(&a, &b)| js_fold(a) == b)
}

fn build_alt_matches(alt: &BuildAlt, seg: &[u16]) -> bool {
    match alt {
        BuildAlt::Lit(p) => ci_starts_with(seg, p),
        BuildAlt::WsWordWsNonSpace(w) => {
            let i = skip_js_space(seg, 0);
            let Some(j) = word_ci_at(seg, i, w) else {
                return false;
            };
            let k = skip_js_space(seg, j);
            k > j && k < seg.len() && !is_js_space(seg[k])
        }
        BuildAlt::AddedDigitsPackage => {
            let p = lit("added ");
            if !ci_starts_with(seg, &p) {
                return false;
            }
            ci_digits_then(&seg[p.len()..], 0, &lit(" package"))
        }
        BuildAlt::WsWordWs(w) => {
            let i = skip_js_space(seg, 0);
            let Some(j) = word_ci_at(seg, i, w) else {
                return false;
            };
            let k = skip_js_space(seg, j);
            k > j
        }
    }
}

fn build_alts() -> &'static [BuildAlt] {
    use std::sync::LazyLock;
    static ALTS: LazyLock<Vec<BuildAlt>> = LazyLock::new(|| {
        let lw = |s: &str| lit(&s.to_lowercase());
        vec![
            BuildAlt::Lit(lw("npm warn")),
            BuildAlt::Lit(lw("npm error")),
            BuildAlt::Lit(lw("npm err!")),
            BuildAlt::Lit(lw("yarn warn")),
            BuildAlt::Lit(lw("yarn error")),
            BuildAlt::WsWordWsNonSpace(lw("compiling")),
            BuildAlt::WsWordWsNonSpace(lw("downloading")),
            BuildAlt::AddedDigitsPackage,
            BuildAlt::Lit(lw("[error]")),
            // `BUILD (SUCCESS|FAILED)` → two literal prefixes
            BuildAlt::Lit(lw("build success")),
            BuildAlt::Lit(lw("build failed")),
            BuildAlt::WsWordWs(lw("finished")),
            // `Successfully (installed|built)`
            BuildAlt::Lit(lw("successfully installed")),
            BuildAlt::Lit(lw("successfully built")),
            BuildAlt::Lit(lw("error:")),
        ]
    });
    &ALTS
}

fn re_build_output(head: &[u16]) -> bool {
    let alts = build_alts();
    any_segment_matches(head, |s| alts.iter().any(|a| build_alt_matches(a, s)))
}

/// `/^[ MADRCU?!][ MADRCU?!] \S/` on one line (may itself contain terminators,
/// so it scans regex segments of the line — JS `^` with /m inside the line).
fn porcelain_hit(line: &[u16]) -> bool {
    const SET: [u16; 9] = [0x20, 0x4d, 0x41, 0x44, 0x52, 0x43, 0x55, 0x3f, 0x21];
    regex_segments(line).iter().any(|s| {
        s.len() >= 4
            && SET.contains(&s[0])
            && SET.contains(&s[1])
            && s[2] == 0x20
            && !is_js_space(s[3])
    })
}

fn is_mostly_porcelain(head: &[u16]) -> bool {
    let lines: Vec<&[u16]> = split_lf(head)
        .into_iter()
        .filter(|l| !js_trim(l).is_empty())
        .collect();
    if lines.len() < 3 {
        return false;
    }
    let hits = lines.iter().filter(|l| porcelain_hit(l)).count();
    (hits as f64) / (lines.len() as f64) >= 0.6
}

/// isGrepLine: `line.indexOf(":")` twice, middle slice all ASCII digits.
fn is_grep_line(line: &[u16]) -> bool {
    let Some(first) = index_of_u16(line, &lit(":"), 0) else {
        return false;
    };
    let Some(second) = index_of_u16(line, &lit(":"), first + 1) else {
        return false;
    };
    let lineno = &line[first + 1..second];
    !lineno.is_empty() && lineno.iter().all(|&c| is_js_digit(c))
}

/// isPathLike on the trimmed line.
fn is_path_like(line: &[u16]) -> bool {
    let t = js_trim(line);
    if t.is_empty() {
        return false;
    }
    // `/^[A-Za-z]:[\\/]/`
    if t.len() >= 3
        && ((0x41..=0x5a).contains(&t[0]) || (0x61..=0x7a).contains(&t[0]))
        && t[1] == 0x3a
        && (t[2] == 0x5c || t[2] == 0x2f)
    {
        return true;
    }
    if index_of_u16(t, &lit(":"), 0).is_some() {
        return false;
    }
    starts_with(t, &lit("."))
        || starts_with(t, &lit("/"))
        || index_of_u16(t, &lit("/"), 0).is_some()
}

fn re_tree_glyph(head: &[u16]) -> bool {
    // /[├└]──|│  / — substring search, no anchors.
    let a = lit("├──");
    let b = lit("└──");
    let c = lit("│  ");
    contains_u16(head, &a) || contains_u16(head, &b) || contains_u16(head, &c)
}

fn contains_u16(hay: &[u16], needle: &[u16]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// `/^[-dlbcps][rwx-]{9}/` — one match max per regex segment; count segments.
fn count_ls_rows(head: &[u16]) -> usize {
    const C1: [u16; 7] = [0x2d, 0x64, 0x6c, 0x62, 0x63, 0x70, 0x73];
    const C2: [u16; 4] = [0x72, 0x77, 0x78, 0x2d];
    regex_segments(head)
        .iter()
        .filter(|s| s.len() >= 10 && C1.contains(&s[0]) && s[1..10].iter().all(|c| C2.contains(c)))
        .count()
}

/// `/^total \d+$/` — full segment match.
fn re_ls_total(head: &[u16]) -> bool {
    let p = lit("total ");
    regex_segments(head).iter().any(|s| {
        starts_with(s, &p) && {
            let d = &s[p.len()..];
            !d.is_empty() && d.iter().all(|&c| is_js_digit(c))
        }
    })
}

/// SEARCH_LIST_HEADER_RE: `^Result of search in '[^']*' \(total (\d+) files?\):`
/// — prefix match at position 0 (no /m).
fn re_search_list_header(head: &[u16]) -> bool {
    let p1 = lit("Result of search in '");
    if !starts_with(head, &p1) {
        return false;
    }
    let mut i = p1.len();
    while i < head.len() && head[i] != 0x27 {
        i += 1;
    }
    if i >= head.len() {
        return false;
    }
    i += 1; // closing quote
    let p2 = lit(" (total ");
    if !starts_with(&head[i..], &p2) {
        return false;
    }
    i += p2.len();
    let dstart = i;
    while i < head.len() && is_js_digit(head[i]) {
        i += 1;
    }
    if i == dstart {
        return false;
    }
    // `files?` → "file" or "files"
    let p3 = lit(" file");
    if !starts_with(&head[i..], &p3) {
        return false;
    }
    i += p3.len();
    if i < head.len() && head[i] == 0x73 {
        i += 1; // optional 's'
    }
    starts_with(&head[i..], &lit("):"))
}

/// READ_NUMBERED_LINE_RE `/^\s*\d+\|/` on one `\n`-split line.
fn read_numbered_hit(line: &[u16]) -> bool {
    let mut i = 0;
    while i < line.len() && is_js_space(line[i]) {
        i += 1;
    }
    let dstart = i;
    while i < line.len() && is_js_digit(line[i]) {
        i += 1;
    }
    i > dstart && i < line.len() && line[i] == 0x7c
}

fn is_line_numbered(lines: &[&[u16]]) -> bool {
    let sample = &lines[..lines.len().min(100)];
    let mut hits = 0usize;
    let mut non_empty = 0usize;
    for l in sample {
        if l.is_empty() {
            continue;
        }
        non_empty += 1;
        if read_numbered_hit(l) {
            hits += 1;
        }
    }
    if non_empty < 5 {
        return false;
    }
    (hits as f64) / (non_empty as f64) >= READ_NUMBERED_MIN_HIT_RATIO
}

// ---- head computation --------------------------------------------------------

/// The `head` value: either UTF-16 units (string) or a non-string JS value
/// whose regex tests coerce via ToString but which throws at `.split`.
enum Head {
    Units(Vec<u16>),
    Other(Value),
}

fn head_units(h: &Head) -> Vec<u16> {
    match h {
        Head::Units(u) => u.clone(),
        Head::Other(v) => lit(&js_to_string(v)),
    }
}

/// `autoDetectFilterName(text)` → filter name string or null.
/// Mirrors `autoDetectFilter` control flow including its TypeErrors.
pub fn auto_detect_filter_name(text: Value) -> Result<Value, String> {
    if text.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".to_string());
    }
    if is_undef(&text) {
        return Err(
            "TypeError: Cannot read properties of undefined (reading 'length')".to_string(),
        );
    }

    // `text.length > DETECT_WINDOW ? text.slice(0, DETECT_WINDOW) : text`
    // `string_units` covers both `Value::String` and `$utf16` marker objects.
    let text_units_opt = crate::js::string_units(&text);
    let is_string = text_units_opt.is_some();
    let length = if is_string {
        text_units_opt.as_ref().map(|u| u.len() as f64)
    } else {
        match &text {
            Value::Array(a) => Some(a.len() as f64),
            Value::Object(_) => prop(&text, "length").map(js_to_number),
            _ => None,
        }
    };
    let len_cmp = length.unwrap_or(f64::NAN) > DETECT_WINDOW as f64;

    let head = if len_cmp {
        if is_string {
            let u = text_units_opt.clone().unwrap_or_default();
            Head::Units(u[..u.len().min(DETECT_WINDOW)].to_vec())
        } else {
            match &text {
                Value::Array(a) => {
                    let end = a.len().min(DETECT_WINDOW);
                    Head::Other(Value::Array(a[..end].to_vec()))
                }
                _ => return Err("TypeError: text.slice is not a function".to_string()),
            }
        }
    } else if is_string {
        Head::Units(text_units_opt.unwrap_or_default())
    } else {
        Head::Other(text.clone())
    };

    let hu = head_units(&head);

    if re_git_log(&hu) {
        return Ok(Value::String(N_GIT_LOG.into()));
    }
    if re_git_diff(&hu) || re_git_diff_hunk(&hu) {
        return Ok(Value::String(N_GIT_DIFF.into()));
    }
    if re_git_status(&hu) {
        return Ok(Value::String(N_GIT_STATUS.into()));
    }
    if re_build_output(&hu) {
        return Ok(Value::String(N_BUILD_OUTPUT.into()));
    }

    // isMostlyPorcelain(head) — `head.split` throws for non-string heads.
    let head_str_units = match &head {
        Head::Units(u) => u.clone(),
        Head::Other(_) => {
            return Err("TypeError: head.split is not a function".to_string());
        }
    };
    if is_mostly_porcelain(&head_str_units) {
        return Ok(Value::String(N_GIT_STATUS.into()));
    }

    let lines = split_lf(&head_str_units);
    let non_empty: Vec<&[u16]> = lines
        .iter()
        .copied()
        .filter(|l| !js_trim(l).is_empty())
        .collect();

    // grep: first 5 non-empty lines, ANY isGrepLine
    if non_empty.iter().take(5).any(|l| is_grep_line(l)) {
        return Ok(Value::String(N_GREP.into()));
    }

    // find: >=3 non-empty lines, ALL path-like
    if non_empty.len() >= 3 && non_empty.iter().all(|l| is_path_like(l)) {
        return Ok(Value::String(N_FIND.into()));
    }

    if re_tree_glyph(&head_str_units) {
        return Ok(Value::String(N_TREE.into()));
    }

    if re_ls_total(&head_str_units) || count_ls_rows(&head_str_units) >= 3 {
        return Ok(Value::String(N_LS.into()));
    }

    if re_search_list_header(&head_str_units) {
        return Ok(Value::String(N_SEARCH_LIST.into()));
    }

    if lines.len() >= SMART_TRUNCATE_MIN_LINES && is_line_numbered(&lines) {
        return Ok(Value::String(N_READ_NUMBERED.into()));
    }

    if non_empty.len() >= 5 {
        return Ok(Value::String(N_DEDUP_LOG.into()));
    }

    // `text.split("\n").length` — the ORIGINAL text, not head.
    let Some(text_units) = crate::js::string_units(&text) else {
        return Err("TypeError: text.split is not a function".to_string());
    };
    if split_lf(&text_units).len() >= SMART_TRUNCATE_MIN_LINES {
        return Ok(Value::String(N_SMART_TRUNCATE.into()));
    }

    Ok(Value::Null)
}
