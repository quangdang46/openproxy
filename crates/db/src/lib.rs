//! Persistence: schema DDL shaping (`schema`), settings
//! defaults/merge and CLI-token parsing (`settings`), the storage
//! seam (`store`), and the concrete bundled-SQLite implementation
//! (`sqlite_store`) used by the HTTP server.

#![forbid(unsafe_code)]

pub mod account_locks;
pub mod schema;
pub mod settings;
pub mod sqlite_store;
pub mod store;
