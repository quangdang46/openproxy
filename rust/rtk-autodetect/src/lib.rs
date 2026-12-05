//! RTK output-filter autodetection — `autoDetectFilter`.
//!
//! Real-Rust port of `open-sse/rtk/autodetect.js`, migrated off the
//! rust-anything JS-semantics scaffold. The JS function returns a
//! filter *function*; the typed API returns [`RtkFilter`] (the
//! `FILTERS` constant name) — the JS adapter's `BY_NAME` map is the
//! only consumer of the name.
//!
//! `autoDetectFilterName(text)` → `Option<RtkFilter>` (`None` = JS
//! `null`). Detection order: git-log → git-diff → git-status →
//! build-output → porcelain → grep → find → tree → ls → search-list →
//! read-numbered → dedup-log → smart-truncate.
//!
//! All scanning runs on UTF-16 code units and replicates JS regex
//! semantics by hand: `/m` `^`/`$` match after/before every JS
//! LineTerminator (LF, CR, U+2028, U+2029 -- each char a separate
//! boundary, so CRLF yields a phantom empty line), `\s`/`\S`/`\d`
//! use the JS definitions, `i`-flag uses ASCII case fold plus the JS
//! simple folds U+017F->s and U+212A->k.
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (461 cases — 449 string args);
//! `tests/unit.rs` covers the domain semantics.
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md):
//! - **`text` is `&str`.** JS reads `text.length`/`text.slice`/
//!   `text.split` — `null`/`undefined` throw `TypeError`s, arrays
//!   take the `.length`+slice path, plain objects read a `length`
//!   member, and other non-strings either throw (`text.slice is not
//!   a function`, `head.split is not a function`) or coerce via
//!   `String(text)` for the regex tests. All of that is
//!   unrepresentable in `&str`; recorded non-string cases are
//!   skipped. Lone-surrogate strings are likewise unrepresentable.
//! - **Wire markers** (`$utf16`, `$undefined`, …) are not honored —
//!   plain-JSON semantics only.
//!
//! ## Transition artifacts
//!
//! `src/{js,utf16,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default
//! `napi-compat` feature so `index.cjs` /
//! `js/9router/open-sse/rtk/autodetect.js` keep working during the
//! JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free. The `napi-compat` transition
// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![[forbid(unsafe_code)]` until that feature is
// deleted.


const DETECT_WINDOW: usize = 1024;
const READ_NUMBERED_MIN_HIT_RATIO: f64 = 0.7;
const SMART_TRUNCATE_MIN_LINES: usize = 250;

/// The detected RTK output filter — the `FILTERS` constant names from
/// `open-sse/rtk/constants.js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RtkFilter {
    /// `"git-log"`.
    GitLog,
    /// `"git-diff"`.
    GitDiff,
    /// `"git-status"`.
    GitStatus,
    /// `"build-output"`.
    BuildOutput,
    /// `"grep"`.
    Grep,
    /// `"find"`.
    Find,
    /// `"tree"`.
    Tree,
    /// `"ls"`.
    Ls,
    /// `"search-list"`.
    SearchList,
    /// `"read-numbered"`.
    ReadNumbered,
    /// `"dedup-log"`.
    DedupLog,
    /// `"smart-truncate"`.
    SmartTruncate,
}

impl RtkFilter {
    /// The `FILTERS` constant string (`as_str` matches the JS names
    /// the `BY_NAME` adapter map keys on).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitLog => "git-log",
            Self::GitDiff => "git-diff",
            Self::GitStatus => "git-status",
            Self::BuildOutput => "build-output",
            Self::Grep => "grep",
            Self::Find => "find",
            Self::Tree => "tree",
            Self::Ls => "ls",
            Self::SearchList => "search-list",
            Self::ReadNumbered => "read-numbered",
            Self::DedupLog => "dedup-log",
            Self::SmartTruncate => "smart-truncate",
        }
    }
}

fn index_of(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    js_bridge::utf16::index_of(hay, needle, from)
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
    let Some(first) = index_of(line, &lit(":"), 0) else {
        return false;
    };
    let Some(second) = index_of(line, &lit(":"), first + 1) else {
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
    if index_of(t, &lit(":"), 0).is_some() {
        return false;
    }
    starts_with(t, &lit("."))
        || starts_with(t, &lit("/"))
        || index_of(t, &lit("/"), 0).is_some()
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


/// `autoDetectFilterName(text)` — detect which RTK output filter
/// should process `text`. `None` = JS `null` (no filter matched).
///
/// The scan window is the first [`DETECT_WINDOW`] UTF-16 code units;
/// the final smart-truncate line count uses the FULL text (JS
/// `text.split("\n").length`th`).
pub fn auto_detect_filter_name(text: &str) -> Option<RtkFilter> {
    let units = js_bridge::utf16::units(text);
    let hu: &[u16] = if units.len() > DETECT_WINDOW {
        &units[..DETECT_WINDOW]
    } else {
        &units
    };

    if re_git_log(hu) {
        return Some(RtkFilter::GitLog);
    }
    if re_git_diff(hu) || re_git_diff_hunk(hu) {
        return Some(RtkFilter::GitDiff);
    }
    if re_git_status(hu) {
        return Some(RtkFilter::GitStatus);
    }
    if re_build_output(hu) {
        return Some(RtkFilter::BuildOutput);
    }
    if is_mostly_porcelain(hu) {
        return Some(RtkFilter::GitStatus);
    }

    let lines = split_lf(hu);
    let non_empty: Vec<&[u16]> = lines
        .iter()
        .copied()
        .filter(|l| !js_trim(l).is_empty())
        .collect();

    // grep: first 5 non-empty lines, ANY isGrepLine
    if non_empty.iter().take(5).any(|l| is_grep_line(l)) {
        return Some(RtkFilter::Grep);
    }

    // find: >=3 non-empty lines, ALL path-like
    if non_empty.len() >= 3 && non_empty.iter().all(|l| is_path_like(l)) {
        return Some(RtkFilter::Find);
    }

    if re_tree_glyph(hu) {
        return Some(RtkFilter::Tree);
    }

    if re_ls_total(hu) || count_ls_rows(hu) >= 3 {
        return Some(RtkFilter::Ls);
    }

    if re_search_list_header(hu) {
        return Some(RtkFilter::SearchList);
    }

    if lines.len() >= SMART_TRUNCATE_MIN_LINES && is_line_numbered(&lines) {
        return Some(RtkFilter::ReadNumbered);
    }

    if non_empty.len() >= 5 {
        return Some(RtkFilter::DedupLog);
    }

    // `text.split("\n").length` -- the ORIGINAL text, not head.
    if split_lf(&units).len() >= SMART_TRUNCATE_MIN_LINES {
        return Some(RtkFilter::SmartTruncate);
    }

    None
}

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------

#[cfg(feature = "napi-compat")]
pub mod js;
#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod utf16;
