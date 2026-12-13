//! Merged unit tests, adapted from the source crates' `tests/unit.rs`.
//! Assertions verbatim; only import paths changed. Identical source
//! pairs (usage-chart/usage-stats, usage-logs/usage-request-logs) appear once.
use serde_json::json;

// ---- lib-db ----
use openproxy_db::schema::{TableDef, build_create_table_sql};
fn cols(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn basic_table() {
    let def = TableDef::new(cols(&[
        ("id", "TEXT PRIMARY KEY"),
        ("data", "TEXT NOT NULL"),
    ]));
    assert_eq!(
        build_create_table_sql("t", &def),
        "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, data TEXT NOT NULL)"
    );
}

#[test]
fn empty_columns_and_primary_key() {
    let def = TableDef {
        columns: cols(&[("a", "TEXT")]),
        primary_key: Some("PRIMARY KEY (a)".to_string()),
    };
    assert_eq!(
        build_create_table_sql("t", &def),
        "CREATE TABLE IF NOT EXISTS t (a TEXT, PRIMARY KEY (a))"
    );

    let empty = TableDef::new(Vec::new());
    assert_eq!(
        build_create_table_sql("t", &empty),
        "CREATE TABLE IF NOT EXISTS t ()"
    );
}

#[test]
fn integer_index_keys_sort_first() {
    // JS Object.entries: canonical integer keys ascending, then strings.
    let def = TableDef::new(cols(&[
        ("b", "TEXT"),
        ("10", "TEXT"),
        ("a", "TEXT"),
        ("0", "TEXT"),
        ("2", "TEXT"),
    ]));
    assert_eq!(
        build_create_table_sql("t", &def),
        "CREATE TABLE IF NOT EXISTS t (0 TEXT, 2 TEXT, 10 TEXT, b TEXT, a TEXT)"
    );
}

#[test]
fn non_canonical_index_keys_keep_insertion_order() {
    // "01"/"4294967294"/"" are not canonical array indices → string keys.
    let def = TableDef::new(cols(&[("01", "TEXT"), ("x", "TEXT")]));
    assert_eq!(
        build_create_table_sql("t", &def),
        "CREATE TABLE IF NOT EXISTS t (01 TEXT, x TEXT)"
    );
}

#[test]
fn empty_primary_key_is_falsy() {
    let def = TableDef {
        columns: cols(&[("a", "TEXT")]),
        primary_key: Some(String::new()),
    };
    assert_eq!(
        build_create_table_sql("t", &def),
        "CREATE TABLE IF NOT EXISTS t (a TEXT)"
    );
}

// ---- lib-db-repos ----
use openproxy_db::settings::merge_with_defaults;
#[test]
fn merge_with_defaults_object_gets_defaults() {
    // Corpus row 1: mergeWithDefaults({a:{b:c}}) keeps `a` and adds defaults.
    let out = merge_with_defaults(json!({"a": {"b": "c"}})).unwrap();
    assert_eq!(out["a"], json!({"b": "c"}));
    assert_eq!(out["cloudEnabled"], json!(false));
    assert_eq!(out["tunnelProvider"], json!("cloudflare"));
    assert_eq!(out["stickyRoundRobinLimit"], json!(3));
}

// ---- settings-database ----
use openproxy_db::settings::cli_token::is_cli_request;
#[test]
fn cli_token_header_detection() {
    assert!(is_cli_request(&json!([["x-9r-cli-token", "tok"]])));
    assert!(is_cli_request(&json!([["X-9R-CLI-Token", "tok"]])));
    assert!(!is_cli_request(&json!([["x-9r-cli-token", ""]])));
    assert!(!is_cli_request(&json!([["x-9r-password", "tok"]])));
    assert!(!is_cli_request(&json!([])));
}
