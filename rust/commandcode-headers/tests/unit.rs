//! Typed unit tests for `slugify_path`.

use commandcodeheaders_rs::slugify_path;

#[test]
fn path_becomes_dash_slug() {
    assert_eq!(slugify_path("/home/u/My Project"), "home-u-my-project");
    assert_eq!(
        slugify_path("src/components/Header.tsx"),
        "src-components-header-tsx"
    );
}

#[test]
fn decamelize_splits_case_boundaries() {
    assert_eq!(slugify_path("myProjectDir"), "my-project-dir");
    // RE4 splits "HTTP"+"Server2"; the trailing digit stays attached.
    assert_eq!(slugify_path("HTTPServer2"), "http-server2");
    assert_eq!(slugify_path("already-lower"), "already-lower");
}

#[test]
fn unicode_marks_are_decomposed_and_stripped() {
    assert_eq!(slugify_path("café"), "cafe");
    assert_eq!(slugify_path("naïve résumé"), "naive-resume");
}

#[test]
fn transliteration_replacements_apply() {
    assert_eq!(slugify_path("Tom & Jerry"), "tom-and-jerry");
    assert_eq!(slugify_path("straße"), "strasse");
    assert_eq!(slugify_path("a🦄b"), "a-unicorn-b");
    assert_eq!(slugify_path("I ♥ Rust"), "i-love-rust");
}

#[test]
fn non_alnum_runs_collapse_and_dashes_trim() {
    assert_eq!(slugify_path("  --Hi__There--  "), "hi-there");
    assert_eq!(slugify_path("a///b\\c"), "a-b-c");
    assert_eq!(slugify_path("___"), "");
}

#[test]
fn empty_and_punctuation_only_yield_empty() {
    assert_eq!(slugify_path(""), "");
    assert_eq!(slugify_path("   "), "");
    assert_eq!(slugify_path("!!!"), "");
}
