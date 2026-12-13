#![forbid(unsafe_code)]

//! Tag-block scanning — `findTagBlocks`.
//!
//! Real-Rust port of 9router `open-sse/utils/tagBlocks.js`, migrated off
//! `js/9router/open-sse/utils/tagBlocks.js` (which delegates to this
//! because `RegExp` objects cannot cross the bridge).
//!
//! Semantics: scan `text` for `open … close` regex pairs. Each tag is a
//! JS `RegExp` described by [`TagPattern`] `{source, flags}`; the port
//! rebuilds it as `new RegExp(source, flags.includes("g") ? flags :
//! flags + "g")` — i.e. every pattern is global, `y` (sticky) is
//! honored, `i`/`m`/`s` map to regex options, and `u`/`v`/`d`/`g` are
//! accepted (the `regex` crate is always unicode-aware — see
//! divergences). For each opening match, the first closing match after
//! it yields a [`TagBlock`] `{start, end, inner}`; scanning resumes at
//! `end`.
//!
//! Production callers pass literal regexes like `/<tool_call>/g` and
//! `/<\/tool_call>/g` (`translator/.webTools.orig.js:443-444`,
//! `executors/grok-web-tools.orig.js:436`).
//!
//! API boundary: `text: &str` plus two [`TagPattern`]s — offsets are
//! returned as **UTF-16 code-unit offsets** (`start`/`end`), matching
//! the JS original exactly (JS string indices are UTF-16 units).
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`TagPattern` requires string `source`/`flags`.** JS reads them via
//!   `re.source`/`re.flags` with `ToString` coercion and specific
//!   `TypeError`s for missing/non-object regexes; the typed API makes
//!   both fields mandatory `&str`.
//! - **JS regex syntax superset.** Look-around, backreferences and other
//!   not-wired constructs the `regex` crate rejects surface as `Err` where
//!   V8 might accept them (same approximation the scaffold documented).
//! - **`.`/`[^x]` match a Rust char (code point); JS without the `u`
//!   flag matches a UTF-16 code unit** — astral characters can differ.
//! - **UTF-16 lone surrogates** in `text` are unrepresentable in `&str`.
//! - **`text` must be a string.** JS also slices arrays
//!   (`Array.prototype.slice`) and throws `TypeError` on
//!   null/undefined/non-sliceables — unrepresentable in `&str`.
//! - **Recorded corpus is ~all error fuzz.** Only 3 of 220 cases have an
//!   `ok` result; the rest are `TypeError` recordings for malformed
//!   regex/text args (skipped — see `tests/recorded.rs`).
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/tagBlocks.js` keep working during the
//! JS→Rust transition. Slated for deletion — see `Cargo.toml`.

use js_values::utf16 as u16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagPattern {
    /// `re.source` — the regex pattern text.
    pub source: String,
    /// `re.flags` — JS flag string (`d g i m s u v y` subset).
    pub flags: String,
}

impl TagPattern {
    /// `TagPattern { source, flags }`.
    pub fn new(source: impl Into<String>, flags: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            flags: flags.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagBlock {
    /// UTF-16 offset of the opening match start (JS `opening.index`).
    pub start: usize,
    /// UTF-16 offset just past the closing match (JS `closing.index +
    /// closing[0].length`).
    pub end: usize,
    /// `text.slice(innerStart, closing.index)` — the text between the
    /// tags.
    pub inner: String,
}

/// `new RegExp(source, flags)` flag validation + compilation, mirroring
/// the port: `g` is appended when absent (the JS `globalCopy`), flags
/// must be unique chars from `dgimsuvy` with `u`/`v` exclusive. Returns
/// the compiled regex and whether `y` (sticky) is set.
fn compile_regex(source: &str, flags: &str) -> Result<(regex::Regex, bool), String> {
    let mut flags = flags.to_string();
    if !flags.contains('g') {
        flags.push('g');
    }
    let mut seen = [false; 128];
    let (mut has_u, mut has_v) = (false, false);
    for c in flags.chars() {
        match c {
            'd' | 'g' | 'i' | 'm' | 's' | 'y' => {
                let i = c as usize;
                if seen[i] {
                    return Err(format!(
                        "SyntaxError: Invalid flags supplied to RegExp constructor '{flags}'"
                    ));
                }
                seen[i] = true;
            }
            'u' => {
                if has_u || has_v {
                    return Err(format!(
                        "SyntaxError: Invalid flags supplied to RegExp constructor '{flags}'"
                    ));
                }
                has_u = true;
            }
            'v' => {
                if has_u || has_v {
                    return Err(format!(
                        "SyntaxError: Invalid flags supplied to RegExp constructor '{flags}'"
                    ));
                }
                has_v = true;
            }
            _ => {
                return Err(format!(
                    "SyntaxError: Invalid flags supplied to RegExp constructor '{flags}'"
                ));
            }
        }
    }
    let mut b = regex::RegexBuilder::new(source);
    b.case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        // The regex crate is unicode-aware by default; JS `u`/`v` refine
        // class/escape semantics that cannot be expressed here.
        .unicode(true);
    let re = b
        .build()
        .map_err(|e| format!("SyntaxError: Invalid regular expression: /{source}/{flags}: {e}"))?;
    Ok((re, flags.contains('y')))
}

/// One `re.exec(text)` step from UTF-16 offset `pos`; returns the match's
/// UTF-16 `(start, end)` offsets. Mirrors the port's `js_exec`.
fn exec(
    re: &regex::Regex,
    sticky: bool,
    text: &str,
    units_len: usize,
    pos: usize,
) -> Option<(usize, usize)> {
    if pos > units_len {
        return None;
    }
    let byte = u16::byte_offset(text, pos);
    if byte > text.len() {
        return None;
    }
    let m = if sticky {
        re.find_at(text, byte).filter(|m| m.start() == byte)
    } else {
        re.find_at(text, byte)
    }?;
    Some((
        u16::utf16_offset(text, m.start()),
        u16::utf16_offset(text, m.end()),
    ))
}

/// Port of `findTagBlocks` (`open-sse/utils/tagBlocks.js`).
///
/// Returns the list of `open … close` blocks, or `Err` with the JS
/// error's message (`SyntaxError: …` for bad patterns/flags) where the
/// original throws.
pub fn find_tag_blocks(
    text: &str,
    open_tag: &TagPattern,
    close_tag: &TagPattern,
) -> Result<Vec<TagBlock>, String> {
    let (open_re, open_sticky) = compile_regex(&open_tag.source, &open_tag.flags)?;
    let (close_re, close_sticky) = compile_regex(&close_tag.source, &close_tag.flags)?;

    let units_len = text.encode_utf16().count();
    let mut blocks = Vec::new();
    let mut position = 0usize;
    while let Some((open_start, open_end)) = exec(&open_re, open_sticky, text, units_len, position)
    {
        // innerStart = opening.index + opening[0].length (UTF-16 units).
        let inner_start = open_end;
        let Some((close_start, close_end)) =
            exec(&close_re, close_sticky, text, units_len, inner_start)
        else {
            break;
        };
        let end = close_end;
        // text.slice(innerStart, closing.index) on UTF-16 offsets.
        let units: Vec<u16> = text.encode_utf16().collect();
        let inner = u16::slice(&units, inner_start, close_start);
        blocks.push(TagBlock {
            start: open_start,
            end,
            inner,
        });
        position = end;
    }
    Ok(blocks)
}
