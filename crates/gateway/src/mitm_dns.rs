//! The Rust port of `src/mitm/dns/dnsConfig.js`.
//!
//! the module is entirely process/fs-bound — `execSync`/`spawn` for sudo
//! detection and DNS flushes, `fs.readFileSync`/`writeFileSync`/`renameSync`
//! on the hosts file, `runElevatedPowerShell`, module-level `IS_WIN` /
//! `IS_MAC` / `HOSTS_FILE` env-derived constants, and the `../logger`
//! dependency. `atomicWriteHostsWin`, `normalizeHostsContent`, `flushDNS`
//! and `execWithPassword`'s spawn wrapper are internal and stay with them.
//!
//! The one portable export is the `TOOL_HOSTS` data table (re-exported
//! from `../../shared/constants/mitmToolHosts.js`), bound below as the
//! extra native export `toolHosts`. Key order follows the source object
//! literal (preserve_order is enabled for serde_json).
//!
//! `record` records 0 cases because `exports` is empty; the original is
//! CommonJS requiring `child_process`, `fs`, `../logger`,
//! `../../shared/constants/mitmToolHosts.js` and `../winElevated.js`.

/// Port of the `TOOL_HOSTS` constant
/// (`src/shared/constants/mitmToolHosts.js:5-10`, re-exported by
/// `dnsConfig.js:255`). Per-tool host lists written to the hosts file as
/// `127.0.0.1` when MITM DNS is enabled. Object key order matches the
/// source literal: antigravity, copilot, kiro, cursor.
pub fn tool_hosts() -> serde_json::Value {
    serde_json::json!({
        "antigravity": [
            "daily-cloudcode-pa.googleapis.com",
            "cloudcode-pa.googleapis.com"
        ],
        "copilot": ["api.individual.githubcopilot.com"],
        "kiro": [
            "runtime.us-east-1.kiro.dev",
            "q.us-east-1.amazonaws.com",
            "codewhisperer.us-east-1.amazonaws.com"
        ],
        "cursor": ["api2.cursor.sh"]
    })
}
