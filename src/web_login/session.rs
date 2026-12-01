//! In-memory login-session map — port of the `sessions`/`busyProfiles`
//! bookkeeping in `open-sse/services/webLogin.js` (9router).
//!
//! One session per provider; one browser per profile dir. Sessions are
//! fire-and-forget: `start` returns immediately and callers poll
//! [`Session::snapshot`]. The harvested credential lives only in this
//! process's memory and is dropped as soon as it is persisted — it is never
//! serialized into API responses beyond a 10-char preview.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use dashmap::DashMap;
use parking_lot::Mutex;
use serde::Serialize;

use crate::web_login::config::{web_login_config, WebLoginConfig};
use crate::web_login::profiles;

/// `POLL_INTERVAL_MS` parity (webLogin.js:21).
pub const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1500);
/// `LOGIN_TIMEOUT_MS` parity (webLogin.js:22).
pub const LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// Navigation budget for the initial `goto` (webLogin.js:204 `timeout: 60000`).
pub const NAVIGATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Running,
    Success,
    Error,
    Timeout,
    Cancelled,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Success => "success",
            Self::Error => "error",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug)]
struct SessionInner {
    status: SessionStatus,
    error: Option<String>,
    /// The harvested credential. Secret — never serialized; cleared once
    /// persisted or once the session reaches a non-success state.
    credential: Option<String>,
    saved_connection_id: Option<String>,
    account_email: Option<String>,
}

/// Public, secret-free view of a session — what `GET` returns.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub provider: String,
    pub status: SessionStatus,
    pub profile: String,
    pub error: Option<String>,
    pub connection_id: Option<String>,
    pub email: Option<String>,
    /// First 10 chars of the credential + `…` — only while an unsaved
    /// success credential is still held (route.js:113).
    pub credential_preview: Option<String>,
}

/// One login attempt. Shared between the spawned `run_login` task, the HTTP
/// handlers (status/cancel), and the save-on-first-poll path.
pub struct Session {
    pub provider: String,
    pub profile: String,
    pub started_at_ms: u64,
    /// Set by DELETE; the poll loop checks it each iteration.
    pub cancelled: AtomicBool,
    /// The spawned Chrome process, so cancel can kill the window outright
    /// instead of waiting out the poll interval.
    child: Mutex<Option<tokio::process::Child>>,
    inner: Mutex<SessionInner>,
}

impl Session {
    fn new(provider: &str, profile: &str) -> Self {
        Self {
            provider: provider.to_string(),
            profile: profile.to_string(),
            started_at_ms: now_ms(),
            cancelled: AtomicBool::new(false),
            child: Mutex::new(None),
            inner: Mutex::new(SessionInner {
                status: SessionStatus::Running,
                error: None,
                credential: None,
                saved_connection_id: None,
                account_email: None,
            }),
        }
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        let inner = self.inner.lock();
        SessionSnapshot {
            provider: self.provider.clone(),
            status: inner.status,
            profile: self.profile.clone(),
            error: inner.error.clone(),
            connection_id: inner.saved_connection_id.clone(),
            email: inner.account_email.clone(),
            credential_preview: inner
                .credential
                .as_deref()
                .map(|c| format!("{}…", c.chars().take(10).collect::<String>())),
        }
    }

    pub fn status(&self) -> SessionStatus {
        self.inner.lock().status
    }

    /// Whether the first-success save already ran (route.js `savedConnectionId`).
    pub fn needs_save(&self) -> bool {
        let inner = self.inner.lock();
        inner.status == SessionStatus::Success && inner.saved_connection_id.is_none()
    }

    /// Take the credential out for the identity probe + save. Returns `None`
    /// once consumed so a second poll cannot replay the secret.
    pub fn take_credential(&self) -> Option<String> {
        self.inner.lock().credential.take()
    }

    /// Put the credential back when the save fails before persisting —
    /// parity with 9router keeping `session.credential` on a failed save
    /// (the session is `error` anyway, so it is never re-read).
    #[allow(dead_code)]
    pub fn restore_credential(&self, credential: String) {
        self.inner.lock().credential = Some(credential);
    }

    pub fn set_running_error(&self, error: impl Into<String>) {
        let mut inner = self.inner.lock();
        inner.status = SessionStatus::Error;
        inner.error = Some(error.into());
        inner.credential = None;
    }

    pub fn set_success(&self, credential: String) {
        let mut inner = self.inner.lock();
        inner.status = SessionStatus::Success;
        inner.credential = Some(credential);
        inner.error = None;
    }

    pub fn set_terminal(&self, status: SessionStatus, error: Option<String>) {
        let mut inner = self.inner.lock();
        inner.status = status;
        inner.error = error;
        inner.credential = None;
    }

    pub fn mark_saved(&self, connection_id: &str, email: Option<String>) {
        let mut inner = self.inner.lock();
        inner.saved_connection_id = Some(connection_id.to_string());
        if let Some(email) = email {
            inner.account_email = Some(email);
        }
        inner.credential = None;
    }

    pub fn set_account_email(&self, email: Option<String>) {
        if let Some(email) = email {
            self.inner.lock().account_email = Some(email);
        }
    }

    /// Replace the status after a failed save attempt (route.js sets
    /// `session.status = "error"` inside the save `catch`).
    pub fn fail_save(&self, error: impl Into<String>) {
        let mut inner = self.inner.lock();
        inner.status = SessionStatus::Error;
        inner.error = Some(error.into());
        inner.credential = None;
    }

    pub(crate) fn set_child(&self, child: tokio::process::Child) {
        *self.child.lock() = Some(child);
    }

    /// Take the child handle out (the run loop owns it once spawned).
    pub(crate) fn take_child(&self) -> Option<tokio::process::Child> {
        self.child.lock().take()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The service owning the session map, the busy-profile map and the data
/// dir. One instance lives in `AppState`.
pub struct WebLoginService {
    sessions: DashMap<String, Arc<Session>>,
    /// profile name → provider id currently holding that profile's browser.
    busy_profiles: DashMap<String, String>,
    data_dir: PathBuf,
}

impl WebLoginService {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            sessions: DashMap::new(),
            busy_profiles: DashMap::new(),
            data_dir,
        }
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// `getWebLoginStatus(providerId)`.
    pub fn status(&self, provider: &str) -> Option<SessionSnapshot> {
        self.sessions.get(provider).map(|s| s.snapshot())
    }

    /// `getWebLoginStatus` returning the live session (for the save path).
    pub fn session(&self, provider: &str) -> Option<Arc<Session>> {
        self.sessions.get(provider).map(|s| s.clone())
    }

    /// `listWebLoginProfiles`.
    pub fn list_profiles(&self) -> Vec<String> {
        profiles::list_profiles(&self.data_dir)
    }

    /// `startWebLogin(providerId, profileName)` (webLogin.js:140-161):
    /// validate config, refuse a second run for the same provider, refuse a
    /// busy profile, then fire-and-forget `run_login`.
    ///
    /// Returns the started (or already-running) session.
    pub fn start(
        self: &Arc<Self>,
        provider: &str,
        profile_name: &str,
    ) -> Result<Arc<Session>, String> {
        let config = web_login_config(provider)
            .ok_or_else(|| format!("No web-login config for provider \"{provider}\""))?;

        if let Some(existing) = self.sessions.get(provider) {
            if existing.status() == SessionStatus::Running {
                return Ok(existing.clone());
            }
        }

        let profile = profiles::sanitize_profile_name(profile_name);
        if let Some(holder) = self
            .busy_profiles
            .get(&profile)
            .map(|entry| entry.value().clone())
        {
            return Err(format!(
                "Profile \"{profile}\" is already open for {holder} — finish that login first or pick another profile"
            ));
        }

        let session = Arc::new(Session::new(provider, &profile));
        self.sessions.insert(provider.to_string(), session.clone());
        self.busy_profiles
            .insert(profile.clone(), provider.to_string());

        // Fire-and-forget: callers poll status(); the task clears the busy
        // profile when it finishes (webLogin.js `.finally`).
        let service = Arc::clone(self);
        let config: &'static WebLoginConfig = config;
        let session_profile = session.profile.clone();
        let session_for_task = session.clone();
        tokio::spawn(async move {
            crate::web_login::browser::run_login(&service, session_for_task, config).await;
            service.busy_profiles.remove(&session_profile);
        });

        Ok(session)
    }

    /// `cancelWebLogin(providerId)` (webLogin.js:127-132): only a running
    /// session can be cancelled. Killing the Chrome child makes the poll
    /// loop's next CDP call fail fast instead of waiting out the interval.
    pub fn cancel(&self, provider: &str) -> bool {
        let Some(session) = self.sessions.get(provider) else {
            return false;
        };
        if session.status() != SessionStatus::Running {
            return false;
        }
        session.cancelled.store(true, Ordering::SeqCst);
        // Kill in place — the run loop still owns the `Child` in this slot
        // and reaps it during cleanup, so the process cannot zombie.
        if let Some(child) = session.child.lock().as_mut() {
            let _ = child.start_kill();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_never_leaks_credential() {
        let session = Session::new("grok-web", "default");
        session.set_success("super-secret-cookie-value".to_string());
        let snap = session.snapshot();
        assert_eq!(snap.status, SessionStatus::Success);
        assert_eq!(snap.credential_preview.as_deref(), Some("super-secr…"));
        // Serialized form must not contain the credential body.
        let json = serde_json::to_string(&snap).unwrap();
        assert!(!json.contains("super-secret-cookie-value"));
        assert!(!json.contains("cookie-value"));
    }

    #[test]
    fn take_credential_is_single_use() {
        let session = Session::new("deepseek-web", "default");
        session.set_success("token-123".to_string());
        assert_eq!(session.take_credential().as_deref(), Some("token-123"));
        assert!(session.take_credential().is_none());
        // After the credential is consumed the preview is gone too.
        assert!(session.snapshot().credential_preview.is_none());
    }

    #[test]
    fn needs_save_only_on_unsaved_success() {
        let session = Session::new("uc-web", "default");
        assert!(!session.needs_save());
        session.set_success("cred".to_string());
        assert!(session.needs_save());
        session.mark_saved("conn-1", Some("a@b.c".into()));
        assert!(!session.needs_save());
        assert_eq!(session.snapshot().connection_id.as_deref(), Some("conn-1"));
        assert_eq!(session.snapshot().email.as_deref(), Some("a@b.c"));
    }

    #[test]
    fn terminal_states_clear_credential() {
        let session = Session::new("uc-web", "default");
        session.inner.lock().credential = Some("x".to_string());
        session.set_terminal(SessionStatus::Timeout, Some("timed out".into()));
        assert!(session.take_credential().is_none());
        assert_eq!(session.snapshot().status, SessionStatus::Timeout);
    }
}
