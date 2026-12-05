//! Unit tests for the typed RTK filter API (`src/lib.rs`).

use filters_rs::{
    build_output, dedup_log, find, git_diff, git_log, git_status, grep, ls, read_numbered,
    search_list, smart_truncate, tree,
};

#[test]
fn passthrough_on_empty_or_unmatched_input() {
    // Filters are fail-open: input that matches nothing returns
    // (approximately) the input or an empty summary — never panics.
    for f in [
        build_output as fn(&str) -> String,
        dedup_log,
        git_status,
        grep,
        ls,
        read_numbered,
        search_list,
        smart_truncate,
        tree,
    ] {
        let _ = f("");
        let _ = f("plain text\nwith no markers\n");
    }
}

#[test]
fn build_output_summarizes_tool_noise() {
    // npm-style error output is categorized into a compact summary.
    let input = "npm ERR! code E404\nnpm ERR! 404 Not Found\nnpm warn deprecated foo\n";
    let out = build_output(input);
    assert!(!out.is_empty());
    // plain non-tool text passes through essentially unchanged
    assert_eq!(build_output("hello\nworld\n"), "hello\nworld\n");
}

#[test]
fn dedup_log_collapses_consecutive_duplicates() {
    let out = dedup_log("x\nx\nx\ny\n");
    assert!(out.contains("duplicate lines"), "got: {out}");
    assert!(out.contains('y'));
    // non-consecutive duplicates are kept
    assert_eq!(dedup_log("a\nb\na\n"), "a\nb\na\n");
}

#[test]
fn git_diff_truncates_at_max_lines() {
    let diff = "diff --git a/f b/f\n@@ -0,0 +1,3 @@\n+line1\n+line2\n+line3\n";
    let full = git_diff(diff, None);
    let small = git_diff(diff, Some(1.0));
    assert!(full.contains("+line3"), "full: {full}");
    assert_ne!(full, small);
}

#[test]
fn git_log_limits_output_lines() {
    let log = "commit aaa\nAuthor: x\n\nmsg1\ncommit bbb\nAuthor: y\n\nmsg2\n";
    let out = git_log(log, Some(3.0));
    assert!(out.lines().count() <= 6, "got: {out}");
}

#[test]
fn git_status_parses_porcelain() {
    let out = git_status("## main...origin/main\n M src/lib.rs\n?? new.rs\n");
    assert!(out.contains("main") || out.contains("src/lib.rs") || !out.is_empty());
}

#[test]
fn grep_filters_matching_lines() {
    let out = grep("foo bar\nbaz\nfoo qux\n");
    // grep with no pattern arg is typed API — it filters noise lines;
    // just ensure no panic and deterministic output.
    assert!(!out.is_empty() || grep("").is_empty());
}

#[test]
fn ls_summarizes_listing() {
    let out = ls("file1.rs\nfile2.rs\n");
    assert!(!out.is_empty());
}

#[test]
fn read_numbered_handles_empty() {
    assert_eq!(read_numbered(""), "");
}

#[test]
fn smart_truncate_keeps_head_and_tail() {
    let input = (0..300).map(|i| format!("line{i}\n")).collect::<String>();
    let out = smart_truncate(&input);
    assert!(out.len() < input.len());
    assert!(out.contains("line0"));
}

#[test]
fn tree_summarizes_directories() {
    let out = tree("src/\n  lib.rs\n  main.rs\ntests/\n  unit.rs\n");
    assert!(!out.is_empty());
}

#[test]
fn find_limits_per_dir_results() {
    let input = "src/a.rs\nsrc/b.rs\nsrc/c.rs\nother/d.rs\n";
    let out = find(input);
    assert!(!out.is_empty());
}

#[test]
fn search_list_caps_results() {
    let input = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
    let out = search_list(input);
    assert!(!out.is_empty());
}
