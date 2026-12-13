//! SQLite schema DDL shaping: `buildCreateTableSql` (CREATE TABLE
//! statement from a `{columns, primaryKey}` def, JS `Object.entries`
//! key ordering reproduced). The migration runner, adapter fallback
//! chain, backup/export/import and path setup are SQLite/fs IO and
//! stay JS-side — see `crate::store` for the documented seam.

/// A `{columns, primaryKey}` table definition — the shape `TABLES`
/// entries in `schema.js` take.
///
/// `columns` is `(name, definition)` pairs in JS object-insertion order;
/// the builder applies `Object.entries` ordering itself (integer-index
/// keys first, ascending). `primary_key` is appended verbatim when
/// `Some` and non-empty (JS truthiness).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableDef {
    /// Column definitions: `(column_name, column_sql)` pairs, e.g.
    /// `("id", "TEXT PRIMARY KEY")`.
    pub columns: Vec<(String, String)>,
    /// `def.primaryKey` — e.g. `"PRIMARY KEY (scope, key)"`.
    pub primary_key: Option<String>,
}

impl TableDef {
    /// Convenience constructor for the common `{columns}`-only def.
    pub fn new(columns: Vec<(String, String)>) -> Self {
        Self {
            columns,
            primary_key: None,
        }
    }
}

/// Canonical array-index key: `ToString(ToUint32(s)) === s` and `< 2^32-1`
/// (JS `Object.entries` ordering rule).
fn array_index(s: &str) -> Option<u64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = s.parse().ok()?;
    (n < 4_294_967_295).then_some(n)
}

/// Port of `buildCreateTableSql` (`src/lib/db/schema.js:167`).
///
/// ```text
/// CREATE TABLE IF NOT EXISTS <name> (<col def>, <col def>, [primaryKey])
/// ```
pub fn build_create_table_sql(name: &str, def: &TableDef) -> String {
    // Object.entries order: canonical integer-index keys ascending, then
    // remaining keys in insertion order.
    let mut indexed: Vec<(u64, usize)> = Vec::new();
    let mut rest: Vec<usize> = Vec::new();
    for (i, (k, _)) in def.columns.iter().enumerate() {
        match array_index(k) {
            Some(n) => indexed.push((n, i)),
            None => rest.push(i),
        }
    }
    indexed.sort_by_key(|(n, _)| *n);

    let mut cols: Vec<String> = Vec::with_capacity(def.columns.len() + 1);
    for (_, i) in indexed
        .into_iter()
        .chain(rest.into_iter().map(|i| (u64::MAX, i)))
    {
        let (k, v) = &def.columns[i];
        cols.push(format!("{k} {v}"));
    }

    // `if (def.primaryKey)` — truthy check; `""` is falsy in JS.
    if let Some(pk) = &def.primary_key
        && !pk.is_empty()
    {
        cols.push(pk.clone());
    }

    format!("CREATE TABLE IF NOT EXISTS {name} ({})", cols.join(", "))
}
