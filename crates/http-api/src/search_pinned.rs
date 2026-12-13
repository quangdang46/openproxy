// submodule of `search` (from `rust/search-handlers/src/port/pinned.rs`)
use std::time::{SystemTime, UNIX_EPOCH};

fn var<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.parse().ok()
}

fn real_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Milliseconds since the Unix epoch, like JS `Date.now()`.
pub fn now_ms() -> f64 {
    var::<i64>("RUST_ANYTHING_NOW_MS").map_or_else(|| real_ms().floor(), |ms| ms as f64)
}
