//! `migration_plan` ordering plus a recording fake `Store` impl
//! (deterministic, in-memory only).
use openproxy_db::schema::TableDef;
use openproxy_db::store::{Store, migration_plan};
use serde_json::{Value, json};
use std::cell::RefCell;

fn cols(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[derive(Debug)]
struct FakeError(String);

impl std::fmt::Display for FakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FakeError {}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Execute { sql: String, params: Vec<Value> },
    Query { sql: String, params: Vec<Value> },
}

/// In-test `Store` double: records every call, returns canned results.
struct RecordingStore {
    calls: RefCell<Vec<Call>>,
    execute_result: usize,
    query_rows: Vec<Value>,
    fail_with: Option<String>,
}

impl RecordingStore {
    fn ok() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            execute_result: 1,
            query_rows: Vec::new(),
            fail_with: None,
        }
    }
    fn failing() -> Self {
        Self {
            fail_with: Some("boom".to_string()),
            ..Self::ok()
        }
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.borrow().clone()
    }
}

impl Store for RecordingStore {
    type Error = FakeError;

    fn execute(&self, sql: &str, params: &[Value]) -> Result<usize, FakeError> {
        self.calls.borrow_mut().push(Call::Execute {
            sql: sql.to_string(),
            params: params.to_vec(),
        });
        if let Some(msg) = &self.fail_with {
            return Err(FakeError(msg.clone()));
        }
        Ok(self.execute_result)
    }

    fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<Value>, FakeError> {
        self.calls.borrow_mut().push(Call::Query {
            sql: sql.to_string(),
            params: params.to_vec(),
        });
        if let Some(msg) = &self.fail_with {
            return Err(FakeError(msg.clone()));
        }
        Ok(self.query_rows.clone())
    }
}

// ---- migration_plan ----

#[test]
fn migration_plan_empty_input_is_empty() {
    let plan: Vec<String> = migration_plan(&[]);
    assert!(plan.is_empty());
}

#[test]
fn migration_plan_preserves_registry_order() {
    // Deliberately non-alphabetical: output must follow input order.
    let zeta = TableDef::new(cols(&[("id", "TEXT PRIMARY KEY")]));
    let alpha = TableDef {
        columns: cols(&[
            ("scope", "TEXT NOT NULL"),
            ("key", "TEXT NOT NULL"),
            ("value", "TEXT"),
        ]),
        primary_key: Some("PRIMARY KEY (scope, key)".to_string()),
    };
    let middle = TableDef::new(cols(&[("n", "INTEGER DEFAULT 0")]));

    let plan = migration_plan(&[("zeta", &zeta), ("alpha", &alpha), ("middle", &middle)]);

    assert_eq!(
        plan,
        vec![
            "CREATE TABLE IF NOT EXISTS zeta (id TEXT PRIMARY KEY)".to_string(),
            "CREATE TABLE IF NOT EXISTS alpha (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT, PRIMARY KEY (scope, key))".to_string(),
            "CREATE TABLE IF NOT EXISTS middle (n INTEGER DEFAULT 0)".to_string(),
        ]
    );
}

// ---- fake Store contract ----

#[test]
fn execute_records_sql_and_params_verbatim() {
    let store = RecordingStore::ok();
    let params = vec![json!(42), json!("x"), Value::Null, json!([1, 2])];
    let affected = store
        .execute("INSERT INTO t VALUES (?, ?, ?, ?)", &params)
        .unwrap();
    assert_eq!(affected, 1);
    assert_eq!(
        store.calls(),
        vec![Call::Execute {
            sql: "INSERT INTO t VALUES (?, ?, ?, ?)".to_string(),
            params,
        }]
    );
}

#[test]
fn query_records_call_and_returns_preset_rows() {
    let rows = vec![json!({ "id": 1 }), json!({ "id": 2 })];
    let store = RecordingStore {
        query_rows: rows.clone(),
        ..RecordingStore::ok()
    };
    let got = store
        .query("SELECT id FROM t WHERE id > ?", &[json!(0)])
        .unwrap();
    assert_eq!(got, rows);
    assert_eq!(
        store.calls(),
        vec![Call::Query {
            sql: "SELECT id FROM t WHERE id > ?".to_string(),
            params: vec![json!(0)],
        }]
    );
}

#[test]
fn query_with_no_presets_returns_empty() {
    let store = RecordingStore::ok();
    assert!(store.query("SELECT 1", &[]).unwrap().is_empty());
}

#[test]
fn errors_propagate_from_both_methods() {
    let store = RecordingStore::failing();
    let exec_err = store.execute("DELETE FROM t", &[]).unwrap_err();
    assert_eq!(exec_err.to_string(), "boom");
    let query_err = store.query("SELECT 1", &[]).unwrap_err();
    assert_eq!(query_err.to_string(), "boom");
    // Calls are still recorded before the error surfaces.
    assert_eq!(store.calls().len(), 2);
}

#[test]
fn migration_plan_executes_through_store_in_order() {
    let a = TableDef::new(cols(&[("id", "TEXT PRIMARY KEY")]));
    let b = TableDef::new(cols(&[("name", "TEXT")]));
    let plan = migration_plan(&[("b_table", &b), ("a_table", &a)]);

    let store = RecordingStore {
        execute_result: 0,
        ..RecordingStore::ok()
    };
    for stmt in &plan {
        assert_eq!(store.execute(stmt, &[]).unwrap(), 0);
    }

    let recorded: Vec<String> = store
        .calls()
        .iter()
        .map(|call| match call {
            Call::Execute { sql, .. } => sql.clone(),
            Call::Query { sql, .. } => panic!("unexpected query: {sql}"),
        })
        .collect();
    assert_eq!(recorded, plan);
}
