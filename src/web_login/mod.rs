//! Web-login service — browser-assisted credential capture for web-cookie
//! providers. Rust port of 9router's `open-sse/services/webLogin.js` +
//! `webLoginConfig.js` + `webIdentity.js` + the profile helpers in
//! `browserExecutableCheck.js` / `browserProfileCache.js`.
//!
//! Design contract: `docs/design/web-login-service.md` (owner decisions in
//! §9). Highlights:
//!
//! - Headed **system Chrome** only (`OPENPROXY_BROWSER_BIN` / `CHROME_PATH`
//!   env + platform well-known paths). No bundled browser download.
//! - CDP via `chromiumoxide`: we spawn Chrome with
//!   `--user-data-dir=<DATA_DIR>/browser-profiles/<name>
//!   --remote-debugging-port=0` and attach to the ephemeral loopback
//!   websocket printed on stderr.
//! - Missing Chrome / missing display classify as clear, non-retryable host
//!   errors — they must never trip provider circuit breakers.
//! - The harvested credential (full cookie jar or localStorage token) is a
//!   bearer secret: held in memory only, persisted through the encrypted
//!   `api_key` path, and never returned by the API beyond a 10-char preview.
//! - Re-login refreshes the existing `authMethod:"web-login"` connection in
//!   place (owner decision §9.4) — no dedupe-to-single-row.

pub mod browser;
pub mod chrome;
pub mod config;
pub mod harvest;
pub mod identity;
pub mod profiles;
pub mod session;

pub use session::{SessionSnapshot, SessionStatus, WebLoginService};
