//! Headroom proxy helpers.
//!
//! Real-Rust port of the pure part of 9router `src/lib/headroom/`
//! (`isLoopbackHeadroomUrl`, `detect.js:135`), migrated off the
//! `js/9router/src/lib/headroom/detect.js`.
//!
//! Semantics: `try { return LOOPBACK_HOSTS.has(new URL(url).hostname) }
//! catch { return false }` — a WHATWG URL parse plus loopback host-set
//! membership. The `url` crate implements the same URL spec as V8's
//! `new URL()`: scheme required, ASCII tab/newline stripped, IPv4 numbers
//! normalized (`0x7f.1`, `0177.0.0.1`, `127.1`, trailing-dot
//! `127.0.0.1.` all → `127.0.0.1`), domains lowercased/punycoded, IPv6
//! hostnames keep their brackets.
//!
//! Documented divergence (`INTENTIONAL_CHANGE` candidate — see
//! docs/migration/real-crate-migration.md):
//! - **`&str` input.** JS coerces its argument with `String(v)` before
//!   `new URL()`; the typed API takes the already-stringified URL.
//!   Real callers pass URL strings.
//!
//! The remaining `src/lib/headroom/` exports (`findHeadroomBinary`,
//! `startHeadroomProxy`, `getHeadroomStatus`, …) need
//! process/fs/network/timer IO and stay not-wired — see `port.rs`'s module
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! JS→Rust transition. Slated for deletion — see the feature comment in
//! `Cargo.toml`.

/// Hosts treated as loopback headroom endpoints
/// (`LOOPBACK_HOSTS` in `detect.js`). Both IPv6 spellings are listed
/// because host serialization differs across URL parsers; the `url`
/// crate returns the bracketed form.
pub const LOOPBACK_HOSTS: [&str; 5] = ["localhost", "127.0.0.1", "::1", "[::1]", "0.0.0.0"];

/// Port of `isLoopbackHeadroomUrl` (`src/lib/headroom/detect.js:135`).
///
/// Returns `true` iff `url` parses as an absolute URL whose hostname is
/// in [`LOOPBACK_HOSTS`]. Unparseable input and cannot-be-a-base URLs
/// (`localhost:8787` parses but has no host) return `false`, matching
/// the JS `try/catch` + `hostname === ""` behavior.
pub fn is_loopback_headroom_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    LOOPBACK_HOSTS.contains(&host)
}

// ---------------------------------------------------------------------------
// Round 3: headroom remains an external native binary (headroom-ai);
// the Rust server owns its lifecycle (`misc2_routes`, other owner).
// Discovery helper shared by status/start: `HEADROOM_BIN` env, then
// `{data}/headroom/bin/headroom`, then PATH. No Node involved.
// ---------------------------------------------------------------------------

pub fn headroom_binary_name() -> &'static str {
    if cfg!(windows) {
        "headroom.exe"
    } else {
        "headroom"
    }
}

pub fn discover_headroom_binary(data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("HEADROOM_BIN") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let local = data_dir.join("headroom/bin").join(headroom_binary_name());
    if local.is_file() {
        return Some(local);
    }
    if let Ok(path) = std::env::var("PATH") {
        for d in std::env::split_paths(&path) {
            let cand = d.join(headroom_binary_name());
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(test)]
mod headroom_discover_tests {
    use super::*;

    #[test]
    fn discover_local_headroom_binary() {
        let dir = std::env::temp_dir().join(format!("op-headroom-{}", std::process::id()));
        let bin_dir = dir.join("headroom/bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join(headroom_binary_name()), b"x").unwrap();
        assert_eq!(
            discover_headroom_binary(&dir),
            Some(bin_dir.join(headroom_binary_name()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
