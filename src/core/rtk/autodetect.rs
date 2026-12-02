//! RTK output auto-detection — port of 9router `open-sse/rtk/autodetect.js`.
//!
//! Delegates to the `rtk-autodetect` crate — the rust-anything port of
//! `autoDetectFilter` verified against 461 recorded oracle cases plus fuzz
//! parity — via `rtk_autodetect::port::auto_detect_filter_name`, which returns
//! the JS filter-name string (or `null`). The name is mapped back to the
//! filter function + `FILTER_*` constant exactly like the JS `BY_NAME` table
//! (autodetect.js:28-41); an unmapped name yields `None`, matching
//! `BY_NAME[name] ?? null`.
//!
//! The crate's `Err` carries the JS `TypeError` for non-string receivers —
//! unreachable for `&str` input — and degrades to `None` here.

use serde_json::Value;

use crate::core::rtk::constants::*;
use crate::core::rtk::filters::{
    build_output_impl, dedup_log_impl, find_impl, git_diff_impl, git_log_impl, git_status_impl,
    grep_impl, ls_impl, read_numbered_impl, search_list_impl, smart_truncate_impl, tree_impl,
};

pub type FilterFn = fn(&str) -> String;

pub struct DetectedFilter {
    pub filter_fn: FilterFn,
    pub filter_name: &'static str,
}

/// JS `autoDetectFilter(text)` → the matching filter, or `None`.
///
/// The crate returns the filter *name*; this maps it to the implementation,
/// mirroring `BY_NAME` in 9router autodetect.js.
pub fn auto_detect_filter(text: &str) -> Option<DetectedFilter> {
    let name = rtk_autodetect::port::auto_detect_filter_name(Value::String(text.to_string()))
        .ok()?
        .as_str()?
        .to_string();
    let (filter_fn, filter_name): (FilterFn, &'static str) = match name.as_str() {
        FILTER_GIT_LOG => (git_log_impl, FILTER_GIT_LOG),
        FILTER_GIT_DIFF => (git_diff_impl, FILTER_GIT_DIFF),
        FILTER_GIT_STATUS => (git_status_impl, FILTER_GIT_STATUS),
        FILTER_BUILD_OUTPUT => (build_output_impl, FILTER_BUILD_OUTPUT),
        FILTER_GREP => (grep_impl, FILTER_GREP),
        FILTER_FIND => (find_impl, FILTER_FIND),
        FILTER_TREE => (tree_impl, FILTER_TREE),
        FILTER_LS => (ls_impl, FILTER_LS),
        FILTER_SEARCH_LIST => (search_list_impl, FILTER_SEARCH_LIST),
        FILTER_READ_NUMBERED => (read_numbered_impl, FILTER_READ_NUMBERED),
        FILTER_DEDUP_LOG => (dedup_log_impl, FILTER_DEDUP_LOG),
        FILTER_SMART_TRUNCATE => (smart_truncate_impl, FILTER_SMART_TRUNCATE),
        // `BY_NAME[name] ?? null` — a name the JS table does not know maps to
        // no filter.
        _ => return None,
    };
    Some(DetectedFilter {
        filter_fn,
        filter_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detects_git_diff() {
        let input = "diff --git a/file.rs b/file.rs\n@@ -1 +1 @@\n-old\n+new";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_GIT_DIFF);
    }

    #[test]
    fn test_detects_git_status() {
        let input = "On branch main\nChanges not staged:\n  modified: src/lib.rs";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_GIT_STATUS);
    }

    #[test]
    fn test_detects_git_log() {
        let input = "commit 0123456789abcdef\nAuthor: Alice\nDate: Mon Jan 1\n\n    Fix bug\n";
        let result = auto_detect_filter(input);
        assert!(result.is_some(), "git-log must be detected");
        assert_eq!(result.unwrap().filter_name, FILTER_GIT_LOG);
    }

    #[test]
    fn test_detects_grep() {
        let input = "src/main.rs:10:fn main() {\nsrc/lib.rs:5:use std::";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_GREP);
    }

    #[test]
    fn test_detects_find() {
        let input = "/home/user/project/src/main.rs\n/home/user/project/src/lib.rs\n/home/user/project/src/other.rs";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_FIND);
    }

    #[test]
    fn test_detects_tree() {
        let input = "src\n├── main.rs\n└── lib.rs";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_TREE);
    }

    #[test]
    fn test_detects_ls() {
        let input = "total 48\n-rw-r--r--  1 user staff  1234 Jan 15 10:30 file.txt\ndrwxr-xr-x   2 user staff   512 Jan 15 10:30 dir/";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_LS);
    }

    #[test]
    fn test_detects_search_list() {
        let input = "Result of search in '/src' (total 3 files):\n- src/a.rs\n- src/b.rs";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_SEARCH_LIST);
    }

    #[test]
    fn test_returns_none_for_short_text() {
        let input = "hello world";
        let result = auto_detect_filter(input);
        assert!(result.is_none());
    }

    #[test]
    fn test_detects_test_runner_cargo_output() {
        // 9router has no test-runner stage: cargo-test output falls through to
        // the `non_empty >= 5` dedup-log fallback.
        let mut lines: Vec<String> = Vec::new();
        lines.push("running 12 tests".to_string());
        for i in 0..12 {
            lines.push(format!("test case_{} ... ok", i));
        }
        lines.push("".to_string());
        lines.push(
            "test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
                .to_string(),
        );
        let input = lines.join("\n");
        let result = auto_detect_filter(&input);
        assert!(result.is_some(), "dedup-log should be selected");
        assert_eq!(result.unwrap().filter_name, FILTER_DEDUP_LOG);
    }

    #[test]
    fn test_detects_json_summary_bracket_start() {
        // 9router has no json-summary stage: a large JSON array reaches the
        // dedup-log fallback.
        let rows: Vec<String> = (0..80)
            .map(|i| format!("  {{\"id\": {i}, \"name\": \"row_{i}\"}},"))
            .collect();
        let large_json = format!("[\n{}\n]", rows.join("\n"));
        assert!(large_json.len() > JSON_SUMMARY_MIN_BYTES);
        let result = auto_detect_filter(&large_json);
        assert!(
            result.is_some(),
            "dedup-log should be selected: len={}",
            large_json.len()
        );
        assert_eq!(result.unwrap().filter_name, FILTER_DEDUP_LOG);
    }

    #[test]
    fn test_detects_ndjson_blob() {
        // 9router has no json-summary stage: an NDJSON blob reaches dedup-log.
        let lines: Vec<String> = (0..100)
            .map(|i| format!("{{\"id\": {:>4}, \"name\": \"test_value_{}\"}}", i, i))
            .collect();
        let input = lines.join("\n");
        let result = auto_detect_filter(&input);
        assert!(
            result.is_some(),
            "dedup-log should be selected: len={}",
            input.len()
        );
        assert_eq!(result.unwrap().filter_name, FILTER_DEDUP_LOG);
    }

    #[test]
    fn test_tabular_data_falls_through_to_dedup_log() {
        // 9router has no SmartCrusher stage: a CSV body reaches dedup-log.
        let mut lines: Vec<String> = Vec::new();
        lines.push("id,name,score,team,region".to_string());
        for i in 0..60 {
            lines.push(format!(
                "{i},row_value_{i},{},team_{},region_{}",
                i * 7,
                i % 5,
                i % 3
            ));
        }
        let input = lines.join("\n");
        assert!(input.len() >= MIN_COMPRESS_SIZE, "fixture must clear 500 B");
        let result = auto_detect_filter(&input);
        assert!(result.is_some(), "dedup-log should be selected");
        assert_eq!(result.unwrap().filter_name, FILTER_DEDUP_LOG);
    }

    #[test]
    fn test_detects_find_windows_drive_letter_paths() {
        let input = "C:\\Users\\me\\project\\main.js\nC:\\Users\\me\\project\\lib.js\nC:\\Users\\me\\project\\util.js\n";
        let result = auto_detect_filter(input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_FIND);
    }

    #[test]
    fn test_read_numbered_uses_the_detection_window() {
        // 300 numbered lines then 4000 bytes of prose: the whole body clears
        // SMART_TRUNCATE_MIN_LINES but the 1024-char head does not.
        let mut lines: Vec<String> = (1..=300).map(|i| format!("{i:>4}|alpha")).collect();
        lines.push("x".repeat(4000));
        let input = lines.join("\n");
        let result = auto_detect_filter(&input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_DEDUP_LOG);
    }

    #[test]
    fn test_read_numbered_fires_inside_a_short_window() {
        // The counter repeats every 100 lines purely so 260 numbered lines fit
        // inside DETECT_WINDOW — a strictly ascending 260-line dump needs
        // ~1.2 kB and would leave the head under SMART_TRUNCATE_MIN_LINES.
        let input = (0..260)
            .map(|i| format!("{}|", i % 100))
            .collect::<Vec<String>>()
            .join("\n");
        let head_line_count = input[..DETECT_WINDOW.min(input.len())].lines().count();
        assert!(
            head_line_count >= SMART_TRUNCATE_MIN_LINES,
            "fixture head holds only {head_line_count} lines"
        );
        let result = auto_detect_filter(&input);
        assert!(result.is_some());
        assert_eq!(result.unwrap().filter_name, FILTER_READ_NUMBERED);
    }
}
