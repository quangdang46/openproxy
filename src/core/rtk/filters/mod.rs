//! RTK output filters — ports of 9router `open-sse/rtk/filters/`.
//!
//! The 12 filters that exist in the 9router registry delegate to the
//! `rtk-filters` crate — the rust-anything port verified against 414
//! recorded oracle cases — via `rtk_filters::port::*`. Each `*_impl` keeps
//! its `&str -> String` signature for [`safe_apply`]; a crate `Err` (the JS
//! `TypeError` path, unreachable for `&str` input) or a non-string result
//! degrades to the input, matching `safeApply`'s catch → passthrough.
//!
//! `test_runner` and `json_summary` are openproxy extensions with no
//! 9router/`rtk-filters` counterpart and remain hand-ported below.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::core::rtk::apply_filter::safe_apply;
use crate::core::rtk::constants::*;

/// JS `undefined` on the rust-anything wire — optional filter params
/// (`maxLines` on git-diff/git-log) stay `undefined` so the port applies its
/// recorded JS default (500 / GIT_LOG_MAX_LINES).
fn undef() -> Value {
    json!({ "$undefined": true })
}

/// Single-argument filter port: `(text) -> string`.
fn filter1(f: fn(Value) -> Result<Value, String>, input: &str) -> String {
    match f(Value::String(input.to_string())) {
        Ok(v) => v
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| input.to_string()),
        Err(_) => input.to_string(),
    }
}

/// Two-argument filter port: `(text, opts) -> string`; `opts` is `undefined`.
fn filter2(f: fn(Value, Value) -> Result<Value, String>, input: &str) -> String {
    match f(Value::String(input.to_string()), undef()) {
        Ok(v) => v
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| input.to_string()),
        Err(_) => input.to_string(),
    }
}

pub struct GitDiffFilter;
impl GitDiffFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(git_diff_impl, text, FILTER_GIT_DIFF)
    }
}

pub fn git_diff_impl(diff: &str) -> String {
    filter2(rtk_filters::port::git_diff, diff)
}

pub struct GitStatusFilter;
impl GitStatusFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(git_status_impl, text, FILTER_GIT_STATUS)
    }
}

pub fn git_status_impl(input: &str) -> String {
    filter1(rtk_filters::port::git_status, input)
}

pub struct GitLogFilter;
impl GitLogFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(git_log_impl, text, FILTER_GIT_LOG)
    }
}

pub fn git_log_impl(input: &str) -> String {
    filter2(rtk_filters::port::git_log, input)
}

pub struct GrepFilter;
impl GrepFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(grep_impl, text, FILTER_GREP)
    }
}

pub fn grep_impl(input: &str) -> String {
    filter1(rtk_filters::port::grep, input)
}

pub struct FindFilter;
impl FindFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(find_impl, text, FILTER_FIND)
    }
}

pub fn find_impl(input: &str) -> String {
    filter1(rtk_filters::port::find, input)
}

pub struct TreeFilter;
impl TreeFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(tree_impl, text, FILTER_TREE)
    }
}

pub fn tree_impl(input: &str) -> String {
    filter1(rtk_filters::port::tree, input)
}

pub struct LsFilter;
impl LsFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(ls_impl, text, FILTER_LS)
    }
}

pub fn ls_impl(input: &str) -> String {
    filter1(rtk_filters::port::ls, input)
}

pub struct SearchListFilter;
impl SearchListFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(search_list_impl, text, FILTER_SEARCH_LIST)
    }
}

pub static SEARCH_LIST_HEADER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^Result of search in '[^']*' \(total \d+ files?\):").unwrap());

pub fn search_list_impl(input: &str) -> String {
    filter1(rtk_filters::port::search_list, input)
}

pub struct ReadNumberedFilter;
impl ReadNumberedFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(read_numbered_impl, text, FILTER_READ_NUMBERED)
    }
}

pub static READ_NUMBERED_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*\d+\|").unwrap());

pub fn read_numbered_impl(input: &str) -> String {
    filter1(rtk_filters::port::read_numbered, input)
}

pub struct DedupLogFilter;
impl DedupLogFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(dedup_log_impl, text, FILTER_DEDUP_LOG)
    }
}

pub fn dedup_log_impl(input: &str) -> String {
    filter1(rtk_filters::port::dedup_log, input)
}

pub struct SmartTruncateFilter;
impl SmartTruncateFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(smart_truncate_impl, text, FILTER_SMART_TRUNCATE)
    }
}

pub fn smart_truncate_impl(input: &str) -> String {
    filter1(rtk_filters::port::smart_truncate, input)
}

pub struct BuildOutputFilter;
impl BuildOutputFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(build_output_impl, text, FILTER_BUILD_OUTPUT)
    }
}

/// Compress build-tool output (npm, cargo, pip, maven, gradle, …).
///
/// Delegates to `rtk_filters::port::build_output` — the recorded JS oracle.
pub fn build_output_impl(input: &str) -> String {
    filter1(rtk_filters::port::build_output, input)
}

/// Filter: test-runner output (cargo test, pytest, jest, go test, etc.).
///
/// Openproxy extension — no 9router/`rtk-filters` counterpart; stays
/// hand-ported. Detects test-run output and compresses to a structured
/// summary: pass/fail/skip counts, failing test names, error output for
/// failed tests, and the summary footer.
pub struct TestRunnerFilter;
impl TestRunnerFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(test_runner_impl, text, FILTER_TEST_RUNNER)
    }
}

pub fn test_runner_impl(input: &str) -> String {
    let lines: Vec<&str> = input.lines().collect();
    if lines.len() < TEST_RUNNER_MIN_LINES {
        return input.to_string();
    }

    let mut passed: usize = 0;
    let mut failed: usize = 0;
    let mut skipped: usize = 0;
    let mut failed_tests: Vec<String> = Vec::new();
    let mut error_blocks: Vec<String> = Vec::new();
    let mut summary_lines: Vec<String> = Vec::new();
    let mut is_inside_fail = false;
    let mut current_fail_out: Vec<String> = Vec::new();

    // Regex patterns for different test frameworks
    static RE_PASS: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?im)^(ok |PASS|✓|PASSED|\bpass\b|\d+ passed)").unwrap());
    static RE_FAIL: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?im)^(not ok |FAIL|✗|FAILED|\bfail\b|\bFAILURES\b)").unwrap());
    static RE_SKIP: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?im)^(ok \d+ # SKIP|SKIP|SKIPPED|- \[skip\]|\bskip\b)").unwrap()
    });
    static RE_FUNC_FAIL_HEADER: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?im)^\s*(failures|error|----|thread '.+' panicked)").unwrap());
    static RE_FUNC_FAIL_NAME: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?im)^\s*(test\s+\S+\s+.*FAILED|FAIL\s+|failure\s+)").unwrap());
    static RE_SUMMARY: Lazy<Regex> = Lazy::new(|| {
        Regex::new(
            r"(?im)^(test result|testsuite|ok|FAIL|PASS|FAILED|result:|Ran |test file|test from)",
        )
        .unwrap()
    });
    static RE_CARGO_LINE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?im)^\s*(running |test |doc-test|checking)").unwrap());

    // Specific: cargo test `running N tests` lines
    static RE_CARGO_RUNNING: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)^running \d+ test").unwrap());

    for line in &lines {
        let trimmed = line.trim();

        // Cargo test running line — just a header, skip
        if RE_CARGO_RUNNING.is_match(trimmed) {
            continue;
        }

        // Cargo compilation lines that leak into test output
        if RE_CARGO_LINE.is_match(trimmed) {
            continue;
        }

        // TAP `ok N` = pass, `not ok N` = fail
        if trimmed.starts_with("ok ") {
            passed += 1;
            is_inside_fail = false;
            if !current_fail_out.is_empty() {
                error_blocks.push(current_fail_out.join("\n"));
                current_fail_out.clear();
            }
            continue;
        }
        if trimmed.starts_with("not ok ") {
            failed += 1;
            let test_name = &trimmed[6..].trim();
            failed_tests.push(test_name.to_string());
            is_inside_fail = true;
            continue;
        }
        if trimmed.starts_with("ok ") && trimmed.contains("# SKIP") {
            skipped += 1;
            continue;
        }

        // pytest / Jest `PASS` / `FAIL` lines
        if RE_PASS.is_match(trimmed) {
            if !trimmed.contains("FAIL") {
                passed += 1;
                is_inside_fail = false;
            }
            continue;
        }
        if RE_FAIL.is_match(trimmed) && !RE_PASS.is_match(trimmed) {
            failed += 1;
            is_inside_fail = true;
            // Extract test name if available
            if let Some(name_part) = trimmed.split(':').next() {
                if !name_part.trim().is_empty()
                    && !name_part.contains("FAIL")
                    && !name_part.contains("fail")
                {
                    failed_tests.push(name_part.trim().to_string());
                }
            }
            continue;
        }

        // Collect failed test output blocks
        if RE_FUNC_FAIL_HEADER.is_match(trimmed) {
            is_inside_fail = true;
            if !current_fail_out.is_empty() {
                current_fail_out.push(line.to_string());
            }
            continue;
        }
        if is_inside_fail {
            // Collect lines inside the failure block
            if trimmed.starts_with("test ") && trimmed.contains("FAILED") {
                if let Some(name) = trimmed
                    .strip_prefix("test ")
                    .and_then(|s| s.split_whitespace().next())
                {
                    failed_tests.push(name.to_string());
                }
                continue;
            }
            current_fail_out.push(line.to_string());
            // End of failure block signaled by blank line after non-indented text
            if trimmed.is_empty() && current_fail_out.len() > 1
                || (RE_SUMMARY.is_match(trimmed) && !current_fail_out.is_empty())
            {
                error_blocks.push(current_fail_out.join("\n"));
                current_fail_out.clear();
                is_inside_fail = false;
            }
        }

        // Track summary lines
        if RE_SUMMARY.is_match(trimmed) {
            summary_lines.push(trimmed.to_string());
        }
    }

    // Flush any remaining failure output
    if !current_fail_out.is_empty() {
        error_blocks.push(current_fail_out.join("\n"));
    }

    // Build the compressed output
    let mut out = String::new();

    if passed > 0 || failed > 0 || skipped > 0 {
        out.push_str(&format!(
            "Tests: {} passed, {} failed, {} skipped",
            passed, failed, skipped
        ));

        if !failed_tests.is_empty() {
            out.push_str("\n\nFailed tests:\n");
            for ft in &failed_tests {
                out.push_str(&format!("  - {}\n", ft));
            }
        }

        if !error_blocks.is_empty() {
            out.push_str("\nError output:\n");
            for eb in error_blocks.iter().take(3) {
                out.push_str(eb);
                out.push('\n');
                out.push_str("---\n");
            }
            if error_blocks.len() > 3 {
                out.push_str(&format!(
                    "... +{} more error blocks\n",
                    error_blocks.len() - 3
                ));
            }
        }

        if !summary_lines.is_empty() {
            out.push_str("\nSummary:\n");
            for sl in summary_lines.iter().take(5) {
                out.push_str(sl);
                out.push('\n');
            }
            if summary_lines.len() > 5 {
                out.push_str(&format!(
                    "... +{} more summary lines\n",
                    summary_lines.len() - 5
                ));
            }
        }

        // If we collapsed substantial output, append a hint
        if lines.len() > TEST_RUNNER_MAX_LINES {
            out.push_str(&format!(
                "\n[original output: {} lines, compressed by rtk test-runner]\n",
                lines.len()
            ));
        }

        return out;
    }

    input.to_string()
}

/// Filter: JSON/NDJSON blob summarizer.
///
/// Openproxy extension — no 9router/`rtk-filters` counterpart; stays
/// hand-ported. Detects large JSON text dumps (API responses, config dumps,
/// etc.) and compresses to a structural summary showing keys, lengths, and
/// counts.
pub struct JsonSummaryFilter;
impl JsonSummaryFilter {
    pub fn apply(&self, text: &str) -> String {
        safe_apply(json_summary_impl, text, FILTER_JSON_SUMMARY)
    }
}

pub fn json_summary_impl(input: &str) -> String {
    if input.len() < JSON_SUMMARY_MIN_BYTES {
        return input.to_string();
    }

    // Try to parse the first meaningful chunk as JSON
    let text = input.trim();
    let count_newlines = text.chars().filter(|&c| c == '\n').count();

    // NDJSON: many lines each being a JSON object
    if count_newlines >= 5 {
        let non_empty_lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if non_empty_lines.len() >= 3 {
            let all_json = non_empty_lines
                .iter()
                .all(|l| l.trim().starts_with('{') || l.trim().starts_with('['));
            if all_json {
                let total_lines = non_empty_lines.len();
                // Show first few as samples
                let mut out = format!(
                    "NDJSON: {} records\n\nFirst {}:\n",
                    total_lines,
                    JSON_SUMMARY_MAX_ITEMS.min(total_lines)
                );
                for line in non_empty_lines.iter().take(JSON_SUMMARY_MAX_ITEMS) {
                    // Truncate each line to 200 chars. `char_indices` keeps the
                    // cut on a character boundary: a byte slice panics mid
                    // multi-byte char, and release builds use panic=abort, so
                    // that would take down the process from tool output.
                    let display = if line.chars().count() > 200 {
                        let cut: String = line.chars().take(200).collect();
                        format!("{cut}...")
                    } else {
                        line.to_string()
                    };
                    out.push_str(&display);
                    out.push('\n');
                }
                if total_lines > JSON_SUMMARY_MAX_ITEMS {
                    out.push_str(&format!(
                        "... +{} more records\n",
                        total_lines - JSON_SUMMARY_MAX_ITEMS
                    ));
                }
                out.push_str(&format!(
                    "\n[original: {} lines, {} bytes — compressed by rtk json-summary]",
                    total_lines,
                    input.len()
                ));
                return out;
            }
        }
    }

    // Single large JSON object/array — show structural summary
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(text);
    match parsed {
        Ok(Value::Object(map)) => {
            let mut out = format!(
                "JSON object with {} keys ({} bytes):\n",
                map.len(),
                input.len()
            );
            let mut keys: Vec<(&str, &Value)> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            keys.sort_by(|a, b| a.0.cmp(b.0));
            for (key, val) in keys.iter().take(15) {
                let type_desc = describe_json_value(val);
                out.push_str(&format!("  {}: {}\n", key, type_desc));
            }
            if map.len() > 15 {
                out.push_str(&format!("  ... +{} more keys\n", map.len() - 15));
            }
            out.push_str(&format!(
                "\n[original: {} bytes — compressed by rtk json-summary]",
                input.len()
            ));
            out
        }
        Ok(Value::Array(arr)) => {
            let len = arr.len();
            let mut out = format!("JSON array with {} items ({} bytes):\n", len, input.len());
            for (i, item) in arr.iter().enumerate().take(JSON_SUMMARY_MAX_ITEMS) {
                let type_desc = describe_json_value(item);
                out.push_str(&format!("  [{}] {}\n", i, type_desc));
            }
            if len > JSON_SUMMARY_MAX_ITEMS {
                out.push_str(&format!(
                    "  ... +{} more items\n",
                    len - JSON_SUMMARY_MAX_ITEMS
                ));
            }
            out.push_str(&format!(
                "\n[original: {} bytes — compressed by rtk json-summary]",
                input.len()
            ));
            out
        }
        _ => input.to_string(),
    }
}

/// Describe a JSON value for summary display. String values show truncated content;
/// objects/arrays show structure; primitives show their value.
fn describe_json_value(val: &Value) -> String {
    match val {
        Value::Null => "null".into(),
        Value::Bool(b) => format!("bool({})", b),
        Value::Number(n) => format!("number({})", n),
        Value::String(s) => {
            // Character-boundary truncation, same reason as the 200-char case
            // above: byte slicing panics on multi-byte input and release uses
            // panic=abort.
            if s.chars().count() > 80 {
                let cut: String = s.chars().take(80).collect();
                format!("\"{}\"... ({} chars)", cut, s.len())
            } else {
                format!("\"{}", s)
            }
        }
        Value::Array(arr) => format!("array[{}]", arr.len()),
        Value::Object(obj) => format!("object{{{}}}", obj.len()),
    }
}

#[cfg(test)]
mod tests {
    /// Regression (audit finding #165, same class as B4): these truncations
    /// used to slice at fixed BYTE offsets, which panics mid multi-byte char.
    /// Release builds use `panic = "abort"`, and the input here is tool output
    /// the operator did not write, so the blast radius is the process.
    #[test]
    fn rtk_truncation_never_panics_on_multibyte_input() {
        // 199 ASCII + a 2-byte char = 201 bytes; byte 200 is mid-char.
        let hostile = format!("{}é", "x".repeat(199));
        let _ = super::json_summary_impl(&hostile);
        let _ = super::describe_json_value(&Value::String(format!("{}é", "y".repeat(79))));
    }

    use super::*;

    #[test]
    fn test_git_diff_basic() {
        let input = "diff --git a/src/main.rs b/src/main.rs\nindex 1234567..abcdefg 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@\n fn main() {\n+    println!(\"hello\");\n }";
        let result = git_diff_impl(input);
        assert!(result.contains("src/main.rs"));
        assert!(result.contains("+1 -0"));
    }

    #[test]
    fn test_git_status_clean() {
        let result = git_status_impl("");
        assert_eq!(result, "Clean working tree");
    }

    #[test]
    fn test_git_log_keeps_headers_drops_diff_body() {
        let input = "commit 0123456789abcdef\nAuthor: Alice <a@x>\nDate: Mon Jan 1 00:00:00 2026 +0000\n\n    Fix the bug\n    with a second line\n\n2 files changed, 10 insertions(+), 3 deletions(-)\ndiff --git a/src/main.rs b/src/main.rs\n@@ -1 +1 @@\n-old\n+new\n";
        let result = git_log_impl(input);
        assert!(result.contains("commit 0123456789abcdef"));
        assert!(result.contains("Author: Alice <a@x>"));
        assert!(result.contains("Subject: Fix the bug"));
        assert!(result.contains("2 files changed"));
        // Diff body collapsed to a marker; the actual diff lines dropped.
        assert!(result.contains("diff body omitted"));
        assert!(!result.contains("+old"));
        assert!(!result.contains("+new"));
    }

    #[test]
    fn test_git_log_never_grows_input() {
        let input = "commit 0123456789abcdef\n    Subject only\n";
        let result = git_log_impl(input);
        assert!(result.len() <= input.len(), "git-log must never grow input");
    }

    #[test]
    fn test_git_log_empty_input_returns_empty() {
        assert_eq!(git_log_impl(""), "");
    }

    #[test]
    fn test_grep_no_matches() {
        let input = "this is not grep output";
        let result = grep_impl(input);
        assert_eq!(result, input);
    }

    #[test]
    fn grep_impl_groups_by_file_and_formats_matches() {
        let input = "src/main.rs:10:fn main() {\nsrc/lib.rs:5:use std::;\n";
        assert_eq!(
            grep_impl(input),
            "2 matches in 2F:\n\n[file] src/lib.rs (1):\n     5: use std::;\n\n[file] src/main.rs (1):\n    10: fn main() {\n\n"
        );
    }

    #[test]
    fn grep_impl_passes_through_non_grep_input() {
        let input = "hello\nworld\n";
        assert_eq!(grep_impl(input), input);
    }

    #[test]
    fn test_find_empty() {
        let result = find_impl("");
        assert_eq!(result, "");
    }

    #[test]
    fn find_groups_windows_backslash_paths() {
        // Acceptance guard test (bead .103): Windows backslash separators
        // must split dir/basename, normalize labels, and use the JS format
        // `dir/  (count)` (two spaces, no colon).
        let input = "C:\\a\\b.rs\nC:\\a\\c.rs\nC:\\d.rs";
        let result = find_impl(input);
        assert!(result.contains("3 files in 2 dirs:"), "header: {result}");
        assert!(
            result.contains("C:/a/  (2)"),
            "dir label normalized: {result}"
        );
        // C:\d.rs has no sub-path — groups under "C:" (label stays "C:").
        assert!(
            result.contains("C:/  (1)"),
            "dir label normalized: {result}"
        );
        assert!(result.contains("b.rs"), "basename: {result}");
        assert!(result.contains("c.rs"), "basename: {result}");
        assert!(result.contains("d.rs"), "basename: {result}");
        // Format assertion: `  (` two spaces, no colon after dir label.
        assert!(
            result.contains("/  ("),
            "expected 'dir/  (' two-space format: {result}"
        );
    }

    #[test]
    fn test_tree_summary_stripped() {
        let input = ".\n├── src\n5 directories, 23 files";
        let result = tree_impl(input);
        assert!(!result.contains("5 directories"));
    }

    #[test]
    fn test_ls_basic() {
        let input = "total 48\n-rw-r--r--  1 user staff  1234 Jan 15 10:30 file.txt";
        let result = ls_impl(input);
        assert!(result.contains("file.txt"));
    }

    #[test]
    fn test_search_list_header() {
        let input =
            "Result of search in '/src' (total 3 files):\n- src/a.rs\n- src/b.rs\n- src/c.rs";
        let result = search_list_impl(input);
        assert!(result.contains("3 files"));
        assert!(result.contains("src/"));
    }

    #[test]
    fn test_read_numbered_truncates() {
        let lines: Vec<String> = (1..=300).map(|i| format!("  {}|content{}", i, i)).collect();
        let input = lines.join("\n");
        let result = read_numbered_impl(&input);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn test_dedup_log_deduplicates() {
        let input = "line1\nline1\nline1\nline2";
        let result = dedup_log_impl(input);
        assert!(result.contains("duplicate lines"));
    }

    #[test]
    fn test_smart_truncate_short() {
        let input = "line1\nline2\nline3";
        let result = smart_truncate_impl(input);
        assert_eq!(result, input);
    }

    #[test]
    fn build_output_keeps_cargo_errors_with_continuation() {
        let input = "   Compiling foo v1.0\n   Compiling bar v2.0\nerror[E0382]: borrow of moved value\n  --> src/main.rs:3:10\n   |\n3  | use_value(x);\n   |           ^ value borrowed here\n   = note: not Copy\n\n   Compiling baz v0.1\nwarning: unused variable\n";
        let result = build_output_impl(input);
        assert!(result.contains("error[E0382]"));
        assert!(result.contains("--> src/main.rs:3:10"));
        assert!(result.contains("note: not Copy"));
        assert!(result.contains("Compiled 3 packages"));
        assert!(result.contains("warning: unused variable"));
        assert!(!result.contains("Compiling foo"));
    }

    #[test]
    fn build_output_summarises_npm_install() {
        let input = "npm warn deprecated lodash@1\nnpm warn deprecated request@2\nnpm warn deprecated old@3\nnpm warn deprecated old@4\nadded 245 packages, audited 250 packages in 12s\n";
        let result = build_output_impl(input);
        assert!(result.contains("npm warn deprecated lodash@1"));
        assert!(result.contains("+1 more deprecated packages"));
        assert!(result.contains("added 245 packages"));
    }

    #[test]
    fn build_output_returns_input_when_nothing_matches() {
        let input = "just some prose\nthat is not a build log";
        let result = build_output_impl(input);
        assert_eq!(result, input);
    }

    // -----------------------------------------------------------------------
    // test_runner_impl
    // -----------------------------------------------------------------------

    #[test]
    fn test_runner_below_min_lines_passthrough() {
        let input = "ok 1 test_a\nnot ok 2 test_b\nok 3 test_c";
        let result = test_runner_impl(input);
        assert_eq!(result, input);
    }

    #[test]
    fn test_runner_cargo_test_output() {
        let mut lines = Vec::new();
        lines.push("running 3 tests".to_string());
        for i in 1..=10 {
            let line = format!("test test_{} ... ok", i);
            lines.push(line);
        }
        lines.push(String::new());
        lines.push(
            "test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
                .to_string(),
        );
        let input = lines.join("\n");
        let result = test_runner_impl(&input);
        assert!(result.contains("passed"));
    }

    #[test]
    fn test_runner_tap_output() {
        let mut lines: Vec<String> = (1..=12)
            .map(|i| format!("ok {} - test_case_{}", i, i))
            .collect();
        lines.push("not ok 13 - test_case_13".to_string());
        lines.push("not ok 14 - test_case_14".to_string());
        let input = lines.join("\n");
        let result = test_runner_impl(&input);
        assert!(result.contains("12 passed"));
        assert!(result.contains("2 failed"));
        assert!(result.contains("test_case_13"));
    }

    #[test]
    fn test_runner_empty_failure_block_without_panic() {
        // Failure block with header but no detail should not panic
        let mut lines: Vec<String> = (1..=12)
            .map(|i| format!("ok {} - passing_test_{}", i, i))
            .collect();
        lines.push("not ok 13 - failing_test".to_string());
        let input = lines.join("\n");
        let result = test_runner_impl(&input);
        assert!(result.contains("12 passed"));
        assert!(result.contains("1 failed"));
    }

    // -----------------------------------------------------------------------
    // json_summary_impl
    // -----------------------------------------------------------------------

    #[test]
    fn json_summary_below_min_bytes_passthrough() {
        let input = r#"{"key": "short"}"#;
        let result = json_summary_impl(input);
        assert_eq!(result, input);
    }

    #[test]
    fn json_summary_large_object() {
        let mut keys = Vec::new();
        for i in 0..20 {
            keys.push(format!(r#""key_{}": "value_{}""#, i, i));
        }
        let input = format!("{{{}}}", keys.join(","));
        // Pad to exceed JSON_SUMMARY_MIN_BYTES
        let padded = format!("{}{}", input, " ".repeat(2000));
        let result = json_summary_impl(&padded);
        assert!(result.contains("JSON object"));
        assert!(result.contains("keys"));
        assert!(result.contains("key_0"));
    }

    #[test]
    fn json_summary_large_array() {
        let items: Vec<String> = (0..25).map(|i| format!(r#""item_{}""#, i)).collect();
        let mut input = format!("[{}]", items.join(","));
        // Pad to exceed JSON_SUMMARY_MIN_BYTES
        input.push_str(&" ".repeat(2000));
        let result = json_summary_impl(&input);
        assert!(result.contains("JSON array"));
        assert!(result.contains("items"));
    }

    #[test]
    fn json_summary_ndjson_detected() {
        let mut lines = Vec::new();
        for i in 0..10 {
            lines.push(format!(r#"{{"id": {}, "name": "test_{}"}}"#, i, i));
        }
        let input = lines.join("\n");
        let padded = format!("{}\n{}", input, " ".repeat(2000));
        let result = json_summary_impl(&padded);
        assert!(result.contains("NDJSON"));
    }

    #[test]
    fn json_summary_non_json_is_passthrough() {
        let mut input = "just some plain long text that is not json\n".repeat(200);
        assert!(input.len() > 2000);
        let result = json_summary_impl(&input);
        assert_eq!(result, input);
    }
}
