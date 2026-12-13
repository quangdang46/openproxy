#![forbid(unsafe_code)]

//! Schema-migration registry — `latest_version`.
//!
//! Real-Rust port of the `latestVersion` export of 9router
//! JS-semantics scaffold. Reference behavior: the JS wrapper at
//! `js/9router/src/lib/db/migrations/index.js`.
//!
//! Semantics: `latestVersion()` returns the highest registered migration
//! `version` (`0` when the registry is empty). The JS registry sorts
//! `MIGRATIONS` by version ascending and takes the last entry; taking the
//! numeric maximum is equivalent.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Partial module.** The JS `MIGRATIONS` entries also carry an
//!   `up(db)` migration function; that half of the module is not ported
//!   (the db layer stays JS). [`MIGRATIONS`] here exposes only the
//!   version/name metadata the ported function reads.
//! - **Return type.** JS returns a JSON number; the typed API returns
//!   `u32`. Versions are small positive integers in practice.
//!
//! ## Transition artifacts
//!
//! keep working during the JS→Rust transition. They contain the
//! JS-semantics engine (`js_typeof`/`js_truthy`/marker objects) and are
//! slated for deletion — see the feature comment in `Cargo.toml`.

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// Monotonic schema version. Versions MUST be unique and increasing.
    pub version: u32,
    /// Human-readable migration name.
    pub name: &'static str,
}

/// Registered migrations — mirrors `MIGRATIONS` in
/// `js/9router/src/lib/db/migrations/index.js` (which is `[m001]` sorted by
/// version). Kept sorted by `version` ascending.
pub const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "initial",
}];

/// Highest registered migration version (`0` when empty).
///
/// Port of `latestVersion` (`src/lib/db/migrations/index.js:8` in 9router,
/// reached through the Rust bridge).
pub fn latest_version() -> u32 {
    MIGRATIONS.iter().map(|m| m.version).max().unwrap_or(0)
}
