//! Filesystem integration tests for `load_content_with_root` /
//! `get_all_slugs_with_root` against temp content trees.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use openproxy_http_api::gitbook::{get_all_slugs_with_root, load_content_with_root};
use serde_json::{Value, json};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "openproxy-gitbook-fs-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, contents: &str) {
        let full = self.0.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, contents).unwrap();
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn load_content_fallback_and_missing() {
    let root = TempRoot::new("load");
    root.write("en/index.md", "# English Index\n");
    root.write("en/intro.md", "# English Intro\n");
    root.write(
        "en/getting-started/quick-start.md",
        "# English Quick Start\n",
    );
    root.write("vi/index.md", "# Vietnamese Index\n");

    // Default slug (index) in the requested lang.
    assert_eq!(
        load_content_with_root(root.path(), json!("vi"), None).unwrap(),
        json!("# Vietnamese Index\n")
    );
    // Direct hit in the requested lang.
    assert_eq!(
        load_content_with_root(root.path(), json!("en"), Some("intro".into())).unwrap(),
        json!("# English Intro\n")
    );
    // Missing in requested lang -> fallback to default lang.
    assert_eq!(
        load_content_with_root(root.path(), json!("vi"), Some("intro".into())).unwrap(),
        json!("# English Intro\n")
    );
    // Nested slug, fallback to default lang.
    assert_eq!(
        load_content_with_root(
            root.path(),
            json!("vi"),
            Some("getting-started/quick-start".into())
        )
        .unwrap(),
        json!("# English Quick Start\n")
    );
    // Missing everywhere -> null.
    assert_eq!(
        load_content_with_root(root.path(), json!("vi"), Some("nope".into())).unwrap(),
        Value::Null
    );
    // Invalid lang falls back to default lang (resolve_lang + is_valid_lang).
    assert_eq!(
        load_content_with_root(root.path(), json!("xx"), Some("intro".into())).unwrap(),
        json!("# English Intro\n")
    );
    assert_eq!(
        load_content_with_root(root.path(), Value::Null, None).unwrap(),
        json!("# English Index\n")
    );
}

#[test]
fn load_content_confines_slug_to_lang_dir() {
    let root = TempRoot::new("escape");
    root.write("en/index.md", "# English Index\n");
    root.write("secret.md", "top secret\n");
    // Secret lives outside the lang dir (at the content root level).
    root.write("en/..hidden.md", "hidden\n");

    // `../secret` escapes the lang dir -> treated as missing in both
    // the requested lang and the fallback -> null.
    assert_eq!(
        load_content_with_root(root.path(), json!("en"), Some("../secret".into())).unwrap(),
        Value::Null
    );
    assert_eq!(
        load_content_with_root(root.path(), json!("vi"), Some("../../secret".into())).unwrap(),
        Value::Null
    );
    // A `..` that stays inside still resolves normally.
    root.write("en/guide/intro.md", "# Intro\n");
    assert_eq!(
        load_content_with_root(root.path(), json!("en"), Some("guide/../intro".into())).unwrap(),
        // confined: guide/../intro -> <lang>/intro.md (missing) -> en fallback same -> null
        Value::Null
    );
    assert_eq!(
        load_content_with_root(root.path(), json!("en"), Some("guide/intro".into())).unwrap(),
        json!("# Intro\n")
    );
}

#[test]
fn get_all_slugs_excludes_index_and_lists_nested() {
    let root = TempRoot::new("slugs");
    root.write("en/index.md", "# Index\n");
    root.write("en/intro.md", "# Intro\n");
    root.write("en/guide/index.md", "# Guide Index\n");
    root.write("en/guide/quick-start.md", "# Quick Start\n");
    root.write("en/notes.txt", "not markdown\n");

    let slugs = get_all_slugs_with_root(root.path(), Some(json!("en"))).unwrap();
    let arr = slugs.as_array().unwrap();
    assert!(arr.contains(&json!(["intro"])), "slugs: {slugs}");
    assert!(
        arr.contains(&json!(["guide", "quick-start"])),
        "slugs: {slugs}"
    );
    // index.md excluded at root and nested.
    assert!(!arr.contains(&json!(["index"])), "slugs: {slugs}");
    assert!(!arr.contains(&json!(["guide", "index"])), "slugs: {slugs}");
    assert!(!arr.contains(&json!(["notes"])), "slugs: {slugs}");
    assert_eq!(arr.len(), 2, "slugs: {slugs}");

    // Default lang when omitted.
    let default_slugs = get_all_slugs_with_root(root.path(), None).unwrap();
    assert_eq!(default_slugs, slugs);

    // Missing lang dir -> empty array.
    assert_eq!(
        get_all_slugs_with_root(root.path(), Some(json!("fr"))).unwrap(),
        json!([])
    );
}
