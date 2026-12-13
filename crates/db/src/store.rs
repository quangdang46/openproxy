//! Persistence seam trait.
//!
//! The concrete store is [`crate::sqlite_store::SqliteStore`]
//! (bundled rusqlite): settings, apiKeys, combos, provider
//! connections/nodes, proxy pools, kv, usage, request details and
//! account locks, with table creation + the account-lock backfill
//! migration on open. This trait remains the minimal adapter shape
//! (`execute`/`query`) the JS `src/lib/db/` adapters exposed, for
//! callers that only need raw statement access.

/// Minimal storage seam mirroring the JS adapter interface
/// (`getAdapter()`): execute DDL/DML with bound params, and run a
/// query returning rows as JSON values. Implemented by
/// [`crate::sqlite_store::SqliteStore`].
pub trait Store {
    /// Error text as produced by the underlying driver/JS adapter.
    type Error: std::fmt::Display;

    /// Run a statement (DDL/DML) with positional params.
    fn execute(&self, sql: &str, params: &[serde_json::Value]) -> Result<usize, Self::Error>;

    /// Run a query and return rows as JSON objects.
    fn query(
        &self,
        sql: &str,
        params: &[serde_json::Value],
    ) -> Result<Vec<serde_json::Value>, Self::Error>;
}

/// Build the full migration plan as pure data: one CREATE TABLE per
/// def (via [`crate::schema::build_create_table_sql`]), in registry
/// order. (The live store creates its tables directly in
/// `SqliteStore::ensure_tables`.)
pub fn migration_plan(tables: &[(&str, &crate::schema::TableDef)]) -> Vec<String> {
    tables
        .iter()
        .map(|(name, def)| crate::schema::build_create_table_sql(name, def))
        .collect()
}
