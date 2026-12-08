//! Domain unit tests for `auto_detect_filter_name`.

use rtkautodetect_rs::{RtkFilter, auto_detect_filter_name};

#[test]
fn detects_git_formats() {
    assert_eq!(
        auto_detect_filter_name("commit abc1234\nAuthor: x\nDate: y\n\n    msg"),
        Some(RtkFilter::GitLog)
    );
    assert_eq!(
        auto_detect_filter_name("diff --git a/x b/x\nindex 1..2\n@@ -1 +1 @@"),
        Some(RtkFilter::GitDiff)
    );
    assert_eq!(
        auto_detect_filter_name("@@ -1,2 +1,2 @@ only hunk"),
        Some(RtkFilter::GitDiff)
    );
    assert_eq!(
        auto_detect_filter_name("On branch main\nnothing to commit, working tree clean"),
        Some(RtkFilter::GitStatus)
    );
}

#[test]
fn detects_grep_find_ls_tree() {
    // grep: "file:12:match"
    assert_eq!(
        auto_detect_filter_name("src/a.rs:12:let x = 1;\nother lines here"),
        Some(RtkFilter::Grep)
    );
    // find: >=3 non-empty lines, ALL path-like (contain `/` or start
    // with `.`/`/` or are Windows `X:\` paths; `:` disqualifies)
    assert_eq!(
        auto_detect_filter_name("src/a.rs\nsrc/b.rs\nsrc/c/d.rs"),
        Some(RtkFilter::Find)
    );
    // a bare filename like `README.md` is NOT path-like → no match
    assert_eq!(
        auto_detect_filter_name("src/a.rs\nsrc/b.rs\nREADME.md"),
        None
    );
    // ls: "total N" line
    assert_eq!(
        auto_detect_filter_name(
            "total 42\n-rw-r--r-- 1 u g 10 Jan 1 a\n-rw-r--r-- 1 u g 20 Jan 1 b"
        ),
        Some(RtkFilter::Ls)
    );
    // tree glyphs
    assert_eq!(
        auto_detect_filter_name("src\n├── a.rs\n└── b.rs"),
        Some(RtkFilter::Tree)
    );
}

#[test]
fn detects_build_output() {
    assert_eq!(
        auto_detect_filter_name("npm error code ELIFECYCLE\nnpm error path /x"),
        Some(RtkFilter::BuildOutput)
    );
}

#[test]
fn no_match_returns_none() {
    assert_eq!(auto_detect_filter_name("hello world"), None);
    assert_eq!(auto_detect_filter_name(""), None);
}

#[test]
fn filter_names_match_js_constants() {
    assert_eq!(RtkFilter::GitLog.as_str(), "git-log");
    assert_eq!(RtkFilter::SmartTruncate.as_str(), "smart-truncate");
    assert_eq!(RtkFilter::SearchList.as_str(), "search-list");
}
