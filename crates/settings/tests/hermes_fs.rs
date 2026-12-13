//! Filesystem integration tests for `dir_exists` / `is_profile_home` /
//! `list_profiles` against a temp Hermes home tree.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use openproxy_settings::hermes::{dir_exists, is_profile_home, list_profiles};
use serde_json::{Value, json};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "openproxy-hermes-fs-{tag}-{}-{n}",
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

/// Drive the (immediately-ready) async fns without a runtime.
fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = Box::pin(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

fn str_val(p: &Path) -> Value {
    json!(p.to_string_lossy().into_owned())
}

#[test]
fn fs_trio_over_temp_tree() {
    let root = TempRoot::new("tree");
    // Default profile home.
    root.write(
        "config.yaml",
        "model:\n  default: \"gpt-default\"\n  provider: \"custom\"\n  base_url: \"http://localhost:20128/v1\"\n  api_key: ${OPENAI_API_KEY}\n",
    );
    root.write("profile.yaml", "display_name: \"Default Profile\"\n");
    // Named profile with identity files (alpha sorts before the default
    // is prepended, so list order is [default, alpha]).
    root.write(
        "profiles/alpha/config.yaml",
        "model:\n  default: \"gpt-alpha\"\n  provider: \"custom\"\n  base_url: \"https://example.com/v1\"\n  api_key: ${OPENAI_API_KEY}\ndelegation:\n  model: \"gpt-delegated\"\n  provider: \"custom\"\n  base_url: \"http://127.0.0.1:20128/v1\"\n  api_key: ${OPENAI_API_KEY}\nauxiliary:\n  vision:\n    provider: \"custom\"\n    model: \"gpt-vision\"\n    base_url: \"https://example.com/v1\"\n",
    );
    root.write(
        "profiles/alpha/profile.yaml",
        "display_name: 'Alpha Profile'\n",
    );
    // Bare directory (no identity file) and an invalid profile name.
    std::fs::create_dir_all(root.path().join("profiles/bare")).unwrap();
    root.write(
        "profiles/bad-name!/config.yaml",
        "model:\n  default: \"nope\"\n",
    );

    let default_dir = root.path().to_path_buf();
    let alpha_dir = root.path().join("profiles/alpha");
    let bare_dir = root.path().join("profiles/bare");
    let config_file = root.path().join("config.yaml");
    let missing = root.path().join("profiles/missing");

    // dir_exists
    assert_eq!(
        block_on(dir_exists(str_val(&default_dir))).unwrap(),
        json!(true)
    );
    assert_eq!(
        block_on(dir_exists(str_val(&alpha_dir))).unwrap(),
        json!(true)
    );
    assert_eq!(
        block_on(dir_exists(str_val(&config_file))).unwrap(),
        json!(false)
    );
    assert_eq!(
        block_on(dir_exists(str_val(&missing))).unwrap(),
        json!(false)
    );
    assert_eq!(block_on(dir_exists(Value::Null)).unwrap(), json!(false));
    assert_eq!(block_on(dir_exists(json!(5))).unwrap(), json!(false));

    // is_profile_home
    assert_eq!(
        block_on(is_profile_home(str_val(&default_dir))).unwrap(),
        json!(true)
    );
    assert_eq!(
        block_on(is_profile_home(str_val(&alpha_dir))).unwrap(),
        json!(true)
    );
    assert_eq!(
        block_on(is_profile_home(str_val(&bare_dir))).unwrap(),
        json!(false)
    );
    assert_eq!(
        block_on(is_profile_home(str_val(&missing))).unwrap(),
        json!(false)
    );
    assert_eq!(
        block_on(is_profile_home(Value::Null)).unwrap(),
        json!(false)
    );

    // list_profiles: [default, alpha] — bare + bad-name! skipped.
    let listed = block_on(list_profiles(str_val(root.path()))).unwrap();
    let entries = listed.as_array().unwrap();
    assert_eq!(entries.len(), 2, "entries: {listed}");
    let names: Vec<&str> = entries
        .iter()
        .filter_map(|e| e.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, vec!["default", "alpha"]);

    let expected_keys = vec![
        "name",
        "dir",
        "isDefault",
        "displayName",
        "command",
        "alias",
        "model",
        "baseUrl",
        "has9Router",
    ];
    for entry in entries {
        let keys: Vec<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, expected_keys, "entry: {entry}");
    }

    assert_eq!(
        entries[0],
        json!({
            "name": "default",
            "dir": default_dir.to_string_lossy(),
            "isDefault": true,
            "displayName": "Default Profile",
            "command": "hermes",
            "alias": null,
            "model": "gpt-default",
            "baseUrl": "http://localhost:20128/v1",
            "has9Router": true,
        })
    );
    assert_eq!(
        entries[1],
        json!({
            "name": "alpha",
            "dir": alpha_dir.to_string_lossy(),
            "isDefault": false,
            "displayName": "Alpha Profile",
            "command": "hermes -p alpha",
            "alias": "alpha",
            "model": "gpt-alpha",
            "baseUrl": "https://example.com/v1",
            "has9Router": true,
        })
    );
}

#[test]
fn list_profiles_missing_profiles_dir_returns_default_only() {
    let root = TempRoot::new("bare-root");
    root.write("config.yaml", "model:\n  default: \"only-default\"\n");
    let listed = block_on(list_profiles(str_val(root.path()))).unwrap();
    let entries = listed.as_array().unwrap();
    assert_eq!(entries.len(), 1, "entries: {listed}");
    assert_eq!(
        entries[0].get("name").and_then(Value::as_str),
        Some("default")
    );
    assert_eq!(
        entries[0].get("model").and_then(Value::as_str),
        Some("only-default")
    );
    assert_eq!(entries[0].get("baseUrl"), Some(&Value::Null));
    assert_eq!(entries[0].get("has9Router"), Some(&json!(false)));
    assert_eq!(entries[0].get("displayName"), Some(&Value::Null));
}
