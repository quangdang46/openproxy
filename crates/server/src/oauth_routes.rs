//! `/api/oauth/*` dashboard OAuth/auto-import routes.
//!
//! Currently only `GET /api/oauth/commandcode/auto-import`, mirroring
//! `js/9router/src/app/api/oauth/commandcode/auto-import/route.js`.
//! Reads the Command Code CLI's `auth.json` (same candidate paths and
//! response shapes as the JS route) so the dashboard "Import from
//! Command Code CLI" button can fill the apiKey field.
//!
//! The JS route checks `access(path, R_OK)` per candidate and then
//! `readFile`s the first readable one; a file that exists but cannot be
//! read surfaces as the outer 500. `std::fs::metadata` approximates the
//! readability probe (existence + not a permission-denied stat), which
//! matches the JS outcome for the realistic cases.

use std::path::{Path, PathBuf};

use axum::{
    extract::{Path as AxPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Map, Value};

use crate::AppState;

const INVALID_JSON_MSG: &str = "auth.json is not valid JSON. Please run 'commandcode login' again.";
const NO_API_KEY_MSG: &str =
    "No apiKey found in ~/.commandcode/auth.json. Please run 'commandcode login'.";

/// Mirrors `homedir()` in the JS route: HOME first, then USERPROFILE
/// (Windows). Same helper shape as `crates/providers` settings modules.
fn home_dir() -> PathBuf {
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(h) = std::env::var(var) {
            if !h.is_empty() {
                return PathBuf::from(h);
            }
        }
    }
    PathBuf::new()
}

/// Mirrors `getCandidatePaths()` in route.js: `~/.commandcode/auth.json`
/// first, plus `%APPDATA%/commandcode/auth.json` on Windows (falling
/// back to `<home>/AppData/Roaming` when APPDATA is unset).
fn candidate_paths(home: &Path, appdata: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".commandcode").join("auth.json")];
    if cfg!(windows) {
        let base = appdata
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        paths.push(base.join("commandcode").join("auth.json"));
    }
    paths
}

/// Mirrors `auth.userId || null` et al. — falsy values (including """)
/// collapse to null; truthy values pass through verbatim.
fn js_or_null(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Null) | None => Value::Null,
        Some(Value::Bool(false)) => Value::Null,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => Value::Null,
        Some(Value::String(s)) if s.is_empty() => Value::Null,
        Some(other) => other.clone(),
    }
}

fn found_error(msg: impl Into<String>) -> Response {
    (
        StatusCode::OK,
        Json(json!({"found": false, "error": msg.into()})),
    )
        .into_response()
}

/// Core of the route, parameterized on the candidate paths so tests do
/// not depend on the real home directory. Returns the exact response
/// the JS `GET` handler would produce.
async fn auto_import_from(candidates: &[PathBuf]) -> Response {
    // First candidate that `access(R_OK)`-style stats successfully.
    let Some(auth_path) = candidates.iter().find(|p| std::fs::metadata(p).is_ok()) else {
        let checked = candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return found_error(format!(
            "Command Code auth file not found. Checked:\n{checked}\n\nRun 'commandcode login' in your terminal first."
        ));
    };

    // JS: readFile errors here escape to the outer catch -> 500.
    let raw = match std::fs::read_to_string(auth_path) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"found": false, "error": e.to_string()})),
            )
                .into_response();
        }
    };

    let auth: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return found_error(INVALID_JSON_MSG),
    };

    let api_key = auth
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if api_key.is_empty() {
        return found_error(NO_API_KEY_MSG);
    }

    (
        StatusCode::OK,
        Json(json!({
            "found": true,
            "apiKey": api_key,
            "userId": js_or_null(auth.get("userId")),
            "userName": js_or_null(auth.get("userName")),
            "keyName": js_or_null(auth.get("keyName")),
            "authenticatedAt": js_or_null(auth.get("authenticatedAt")),
            "source": auth_path.display().to_string(),
        })),
    )
        .into_response()
}

/// `GET /api/oauth/commandcode/auto-import` — wired in
/// `crates/server/src/lib.rs`. Not added to ALWAYS_PROTECTED /
/// LOCAL_ONLY_PATHS: the JS dashboardGuard does not list it there and
/// `/api/*` deny-by-default already requires auth.
pub async fn commandcode_auto_import() -> Response {
    let home = home_dir();
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let candidates = candidate_paths(&home, appdata.as_deref());
    auto_import_from(&candidates).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("openproxy-oauth-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn body_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        (status, serde_json::from_str(&text).unwrap())
    }

    #[test]
    fn candidate_paths_unix_shape() {
        // cfg!(windows) gates the second entry; assert the invariant part.
        let home = Path::new("/home/u");
        let paths = candidate_paths(home, None);
        assert_eq!(paths[0], home.join(".commandcode/auth.json"));
        if cfg!(windows) {
            assert_eq!(paths[1], home.join("AppData/Roaming/commandcode/auth.json"));
        } else {
            assert_eq!(paths.len(), 1);
        }
    }

    #[cfg(windows)]
    #[test]
    fn candidate_paths_windows_appdata() {
        let home = Path::new("C:/Users/u");
        let appdata = Path::new("D:/Roaming");
        let paths = candidate_paths(home, Some(appdata));
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[1], appdata.join("commandcode/auth.json"));
    }

    #[test]
    fn js_or_null_collapses_falsy() {
        assert_eq!(js_or_null(None), Value::Null);
        assert_eq!(js_or_null(Some(&Value::Null)), Value::Null);
        assert_eq!(js_or_null(Some(&Value::Bool(false))), Value::Null);
        assert_eq!(js_or_null(Some(&Value::Number(0.into()))), Value::Null);
        assert_eq!(js_or_null(Some(&Value::String("".into()))), Value::Null);
        assert_eq!(
            js_or_null(Some(&Value::String("u".into()))),
            Value::String("u".into())
        );
        assert_eq!(js_or_null(Some(&Value::Bool(true))), Value::Bool(true));
    }

    #[tokio::test]
    async fn missing_file_reports_checked_paths() {
        let dir = temp_dir("missing");
        let candidates = vec![dir.join("nope/auth.json"), dir.join("also-nope.json")];
        let (status, body) = body_json(auto_import_from(&candidates).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["found"], Value::Bool(false));
        let err = body["error"].as_str().unwrap();
        assert!(
            err.contains("Command Code auth file not found. Checked:\n"),
            "{err}"
        );
        assert!(err.contains("nope/auth.json"), "{err}");
        assert!(
            err.ends_with("Run 'commandcode login' in your terminal first."),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_json_reports_login_hint() {
        let dir = temp_dir("badjson");
        let file = dir.join("auth.json");
        std::fs::write(&file, "{not json").unwrap();
        let (status, body) = body_json(auto_import_from(&[file]).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["found"], Value::Bool(false));
        assert_eq!(body["error"], INVALID_JSON_MSG);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_or_blank_apikey_reports() {
        for raw in [
            r#"{"userId":"u1"}"#,
            r#"{"apiKey":"   "}"#,
            r#"{"apiKey":42}"#,
        ] {
            let dir = temp_dir("nokey");
            let file = dir.join("auth.json");
            std::fs::write(&file, raw).unwrap();
            let (status, body) =
                body_json(auto_import_from(std::slice::from_ref(&file)).await).await;
            assert_eq!(status, StatusCode::OK, "raw: {raw}");
            assert_eq!(body["found"], Value::Bool(false), "raw: {raw}");
            assert_eq!(body["error"], NO_API_KEY_MSG, "raw: {raw}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn success_shapes_response_and_uses_first_readable() {
        let dir = temp_dir("ok");
        let second = dir.join("second/auth.json");
        std::fs::create_dir_all(second.parent().unwrap()).unwrap();
        std::fs::write(
            &second,
            r#"{"apiKey":"  sk-cc  ","userId":"u1","userName":"","keyName":"k","authenticatedAt":123}"#,
        )
        .unwrap();
        let candidates = vec![dir.join("missing/auth.json"), second.clone()];
        let (status, body) = body_json(auto_import_from(&candidates).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["found"], Value::Bool(true));
        // apiKey is trimmed.
        assert_eq!(body["apiKey"], "sk-cc");
        assert_eq!(body["userId"], "u1");
        // Empty string collapses to null like `|| null`.
        assert_eq!(body["userName"], Value::Null);
        assert_eq!(body["keyName"], "k");
        assert_eq!(body["authenticatedAt"], 123);
        assert_eq!(body["source"], second.display().to_string());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn directory_candidate_yields_500_like_js_readfile() {
        // access(dir, R_OK) succeeds in JS; readFile(dir) then throws ->
        // outer catch -> 500. Mirror: metadata ok, read_to_string errs.
        let dir = temp_dir("dironly");
        let sub = dir.join("auth.json");
        std::fs::create_dir_all(&sub).unwrap();
        let (status, body) = body_json(auto_import_from(std::slice::from_ref(&sub)).await).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["found"], Value::Bool(false));
        assert!(body["error"].is_string());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// POST /api/oauth/codex/import-token — oracle
// `oauth/codex/import-token/route.js`: import a ChatGPT access token as
// a `codex` connection with authType "access_token" (no refresh flow).
// JWT claims (profile email, chatgpt account/plan, exp) are extracted
// best-effort; a non-JWT token still imports as a raw token.
// ---------------------------------------------------------------------------

fn truthy_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Pure claim extraction behind import-token (oracle route.js:26-63):
/// returns (email, providerSpecificData).
fn codex_import_claims(token: &str) -> (Option<String>, Map<String, Value>) {
    let mut psd = Map::new();
    psd.insert("authMethod".into(), json!("access_token"));
    let mut email: Option<String> = None;
    if let Some(payload) = openproxy_auth::oauth::provider_helpers::decode_jwt_payload(token) {
        let auth = payload
            .get("https://api.openai.com/auth")
            .cloned()
            .unwrap_or(Value::Null);
        let profile = payload
            .get("https://api.openai.com/profile")
            .cloned()
            .unwrap_or(Value::Null);
        email = truthy_str(profile.get("email"))
            .or_else(|| truthy_str(payload.get("email")))
            .or_else(|| truthy_str(payload.get("preferred_username")));
        if let Some(v) = auth.get("chatgpt_account_id").filter(|v| !v.is_null()) {
            if truthy_str(Some(v)).is_some() || v.is_number() {
                psd.insert("chatgptAccountId".into(), v.clone());
            }
        }
        if let Some(v) = auth.get("chatgpt_plan_type").filter(|v| !v.is_null()) {
            if truthy_str(Some(v)).is_some() || v.is_number() {
                psd.insert("chatgptPlanType".into(), v.clone());
            }
        }
        if let Some(exp) = payload.get("exp").filter(|v| !v.is_null()) {
            psd.insert("jwtExp".into(), exp.clone());
        }
    }
    // extractCodexAccountInfo fallback (id_token-style claims).
    if email.is_none() {
        let info = openproxy_auth::oauth::provider_helpers::extract_codex_account_info(token);
        email = truthy_str(info.email.as_ref());
        if let Some(v) = info
            .chatgpt_account_id
            .filter(|v| truthy_str(Some(v)).is_some())
        {
            psd.insert("chatgptAccountId".into(), v);
        }
        if let Some(v) = info
            .chatgpt_plan_type
            .filter(|v| truthy_str(Some(v)).is_some())
        {
            psd.insert("chatgptPlanType".into(), v);
        }
    }
    (email, psd)
}

pub async fn codex_import_token(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    // Oracle: `await request.json()` throws -> outer catch -> 500.
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let Some(access_token) = body.get("accessToken").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Access token is required"})),
        )
            .into_response();
    };
    if access_token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Access token is required"})),
        )
            .into_response();
    }
    let token = access_token.trim().to_string();
    let (email, psd) = codex_import_claims(&token);
    let name = truthy_str(body.get("name"))
        .or_else(|| email.clone())
        .unwrap_or_else(|| "ChatGPT Access Token".to_string());
    let conn = json!({
        "provider": "codex",
        "authType": "access_token",
        "accessToken": token,
        "name": name,
        "email": email,
        "providerSpecificData": Value::Object(psd.clone()),
        "testStatus": "active",
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => Json(json!({
            "success": true,
            "connection": {
                "id": created.get("id").cloned().unwrap_or(Value::Null),
                "provider": created.get("provider").cloned().unwrap_or(json!("codex")),
                "email": created.get("email").cloned().unwrap_or(Value::Null),
                "name": created.get("name").cloned().unwrap_or(Value::Null),
                "workspace": psd.get("chatgptAccountId").cloned().unwrap_or(Value::Null),
                "plan": psd.get("chatgptPlanType").cloned().unwrap_or(Value::Null),
            },
        }))
        .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Trae / Windsurf loopback OAuth proxies + ide-status — oracle
// `[provider]/[action]/route.js` (start-proxy/stop-proxy/
// register-session/poll-status/ide-status), `lib/oauth/utils/server.js`
// (startTraeProxy:461-540, startWindsurfProxy:560-640) and
// `lib/oauth/utils/ideDetect.js`. Dynamic-port 127.0.0.1 listener,
// singleton session per provider, 600 s idle timeout. The callback
// exchanges through the existing generic exchange handler
// (trae_exchange/windsurf_exchange in generic_oauth_routes.rs) so the
// token logic is not duplicated; poll-status then reports
// done/error exactly like the oracle session spread (no secrets in
// these sessions to leak).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdeProvider {
    Trae,
    Windsurf,
}

impl IdeProvider {
    fn id(self) -> &'static str {
        match self {
            IdeProvider::Trae => "trae",
            IdeProvider::Windsurf => "windsurf",
        }
    }
    fn label(self) -> &'static str {
        match self {
            IdeProvider::Trae => "Trae",
            IdeProvider::Windsurf => "Windsurf",
        }
    }
    fn callback_path(self) -> &'static str {
        match self {
            IdeProvider::Trae => "/callback",
            IdeProvider::Windsurf => "/windsurf-auth-callback",
        }
    }
}

#[derive(Clone)]
struct IdeSession {
    state: String,
    status: String,
    connection_id: Option<Value>,
    email: Option<Value>,
    error: Option<String>,
    created_at_ms: i64,
}

fn ide_session_slot(p: IdeProvider) -> &'static std::sync::Mutex<Option<IdeSession>> {
    static TRAE: std::sync::OnceLock<std::sync::Mutex<Option<IdeSession>>> =
        std::sync::OnceLock::new();
    static WINDSURF: std::sync::OnceLock<std::sync::Mutex<Option<IdeSession>>> =
        std::sync::OnceLock::new();
    match p {
        IdeProvider::Trae => TRAE.get_or_init(|| std::sync::Mutex::new(None)),
        IdeProvider::Windsurf => WINDSURF.get_or_init(|| std::sync::Mutex::new(None)),
    }
}

fn ide_proxy_slot(
    p: IdeProvider,
) -> &'static std::sync::Mutex<Option<(u16, tokio::task::AbortHandle)>> {
    static TRAE: std::sync::OnceLock<std::sync::Mutex<Option<(u16, tokio::task::AbortHandle)>>> =
        std::sync::OnceLock::new();
    static WINDSURF: std::sync::OnceLock<
        std::sync::Mutex<Option<(u16, tokio::task::AbortHandle)>>,
    > = std::sync::OnceLock::new();
    match p {
        IdeProvider::Trae => TRAE.get_or_init(|| std::sync::Mutex::new(None)),
        IdeProvider::Windsurf => WINDSURF.get_or_init(|| std::sync::Mutex::new(None)),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn register_ide_session(p: IdeProvider, state: &str) -> bool {
    if state.is_empty() {
        return false;
    }
    *ide_session_slot(p)
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(IdeSession {
        state: state.to_string(),
        status: "pending".into(),
        connection_id: None,
        email: None,
        error: None,
        created_at_ms: now_ms(),
    });
    true
}

fn stop_ide_proxy(p: IdeProvider) {
    if let Some((_, abort)) = ide_proxy_slot(p)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        abort.abort();
    }
}

fn ide_result_page(success: bool, message: &str) -> String {
    // Oracle renderCodexResultPage (server.js:182-192), trimmed CSS.
    let color = if success { "#22c55e" } else { "#ef4444" };
    let icon = if success { "&#10003;" } else { "&#10007;" };
    let title = if success {
        "Authentication Successful"
    } else {
        "Authentication Failed"
    };
    let safe = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:system-ui;display:flex;justify-content:center;align-items:center;height:100vh;margin:0;background:#f5f5f5\">\
         <div style=\"text-align:center;padding:2rem;background:#fff;border-radius:8px\">\
         <div style=\"color:{color};font-size:3rem\">{icon}</div><h1>{title}</h1><p>{safe}</p>\
         <p>Closing in <span id=\"cd\">3</span>s...</p>\
         <script>let n=3;const c=document.getElementById(\"cd\");const t=setInterval(()=>{{n--;c.textContent=n;if(n<=0){{clearInterval(t);window.close();}}}},1000);</script>\
         </div></body></html>"
    )
}

/// Oracle `isLoopbackOrigin` (server.js:9-12): no Origin (navigation
/// redirect) is allowed; a present Origin must be loopback http.
fn is_loopback_origin(origin: Option<&str>) -> bool {
    let Some(origin) = origin else { return true };
    let Some(rest) = origin.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(':').next().unwrap_or("");
    (host == "127.0.0.1" || host == "localhost")
        && rest[host.len()..]
            .strip_prefix(':')
            .is_none_or(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            Some(v.replace('+', " ").split('%').enumerate().fold(
                String::new(),
                |mut acc, (i, part)| {
                    if i == 0 {
                        acc.push_str(part);
                    } else if part.len() >= 2 {
                        if let Ok(b) = u8::from_str_radix(&part[..2], 16) {
                            acc.push(b as char);
                            acc.push_str(&part[2..]);
                        } else {
                            acc.push('%');
                            acc.push_str(part);
                        }
                    } else {
                        acc.push('%');
                        acc.push_str(part);
                    }
                    acc
                },
            ))
        } else {
            None
        }
    })
}

/// Dispatch one callback whose request head (`raw`, read under the
/// header budget by `oauth_extra_routes::read_callback_head`) is
/// complete. Returns true when terminal (the oracle stops the proxy
/// after a done/error exchange).
async fn handle_ide_callback(
    p: IdeProvider,
    socket: &mut tokio::net::TcpStream,
    app_state: &AppState,
    raw: &[u8],
) -> bool {
    let text = String::from_utf8_lossy(raw).into_owned();
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or("");
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((a, b)) => (a, b),
        None => (target, ""),
    };
    let origin = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("origin") {
            Some(v.trim().to_string())
        } else {
            None
        }
    });

    async fn reply(socket: &mut tokio::net::TcpStream, status: u16, body: &str) {
        use tokio::io::AsyncWriteExt as _;
        let reason = match status {
            200 => "OK",
            403 => "Forbidden",
            _ => "Not Found",
        };
        // This raw listener bypasses security_headers_middleware;
        // stamp the same CSP report-only policies (round 38).
        let csp = crate::observability::csp_report_only_header_lines(body, status == 200);
        let resp = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{csp}Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(resp.as_bytes()).await;
    }

    let path_ok = path == p.callback_path() || (p == IdeProvider::Trae && path == "/auth/callback");
    if !path_ok {
        reply(socket, 404, "Not found").await;
        return false;
    }
    let session = ide_session_slot(p)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(session) = session else {
        reply(
            socket,
            200,
            &ide_result_page(false, &format!("No active {} login session", p.label())),
        )
        .await;
        return false;
    };
    if !is_loopback_origin(origin.as_deref()) {
        reply(
            socket,
            403,
            &ide_result_page(false, "Cross-origin callback rejected"),
        )
        .await;
        return false;
    }
    let cb_state = query_param(query, "state");
    // Trae: reject only a present-but-mismatched state. Windsurf:
    // state must be present and match (server.js trae/windsurf).
    let state_bad = match p {
        IdeProvider::Trae => cb_state
            .as_deref()
            .is_some_and(|s| !s.is_empty() && s != session.state),
        IdeProvider::Windsurf => cb_state.as_deref() != Some(session.state.as_str()),
    };
    if state_bad {
        let msg = format!("{} callback state mismatch", p.label());
        if let Some(s) = ide_session_slot(p)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            s.status = "error".into();
            s.error = Some(msg.clone());
        }
        reply(socket, 200, &ide_result_page(false, &msg)).await;
        return true;
    }
    // Raw callback passed to the generic exchange (oracle
    // exchangeTokens(provider, rawCallback[, state])).
    let raw_callback = if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    };
    let exchange_body = json!({"code": raw_callback, "state": session.state}).to_string();
    let resp = crate::oauth_extra_routes::generic_oauth_routes::provider_exchange(
        State(app_state.clone()),
        AxPath(p.id().to_string()),
        axum::body::Bytes::from(exchange_body),
    )
    .await;
    let status = resp.status();
    let bytes = axum::body::to_bytes(
        resp.into_body(),
        openproxy_core::upstream_body::MAX_UPSTREAM_BODY_BYTES,
    )
    .await
    .unwrap_or_default();
    let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if status.is_success() {
        let conn = data.get("connection").cloned().unwrap_or(Value::Null);
        if let Some(s) = ide_session_slot(p)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            s.status = "done".into();
            s.connection_id = conn.get("id").cloned();
            s.email = conn.get("email").cloned();
        }
        reply(
            socket,
            200,
            &ide_result_page(true, "You can close this window."),
        )
        .await;
    } else {
        let msg = data
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{} exchange failed (HTTP {})", p.label(), status.as_u16()));
        if let Some(s) = ide_session_slot(p)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            s.status = "error".into();
            s.error = Some(msg.clone());
        }
        reply(socket, 200, &ide_result_page(false, &msg)).await;
    }
    true
}

/// Serve one IDE callback listener until a terminal callback or
/// `lifetime` expiry, with the main listener's slowloris treatment
/// (`crate::serve` budget: header-read timeout + connection cap,
/// shared accept loop in `oauth_extra_routes`). Previously this
/// loop handled one connection at a time and read its head with no
/// timeout, so one idle client blocked the real callback for the
/// listener's whole 600 s life. Head reads now run concurrently
/// under the cap and are cut at the budget; dispatch stays
/// serialized (terminal latch) so a duplicate callback cannot race
/// a second exchange, and the budget never covers the exchange.
async fn serve_ide_listener(
    listener: tokio::net::TcpListener,
    p: IdeProvider,
    app_state: AppState,
    limits: crate::serve::ServeConfig,
    lifetime: std::time::Duration,
) {
    let dispatch = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let terminal_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler: crate::oauth_extra_routes::CallbackHandler =
        std::sync::Arc::new(move |mut socket| {
            let app_state = app_state.clone();
            let dispatch = dispatch.clone();
            let terminal_done = terminal_done.clone();
            Box::pin(async move {
                use std::sync::atomic::Ordering;
                use tokio::io::AsyncWriteExt as _;
                let Some(raw) = crate::oauth_extra_routes::read_callback_head(
                    &mut socket,
                    limits.header_read_timeout,
                    64 * 1024,
                )
                .await
                else {
                    let _ = socket.shutdown().await;
                    return false;
                };
                let _guard = dispatch.lock().await;
                if terminal_done.load(Ordering::SeqCst) {
                    let _ = socket.shutdown().await;
                    return true;
                }
                let terminal = handle_ide_callback(p, &mut socket, &app_state, &raw).await;
                if terminal {
                    terminal_done.store(true, Ordering::SeqCst);
                }
                let _ = socket.shutdown().await;
                terminal
            })
        });
    crate::oauth_extra_routes::run_callback_listener(listener, limits, lifetime, handler).await;
}

async fn start_ide_proxy(p: IdeProvider, app_state: AppState) -> Response {
    {
        let guard = ide_proxy_slot(p).lock().unwrap_or_else(|e| e.into_inner());
        if let Some((port, _)) = guard.as_ref() {
            return Json(json!({
                "success": true,
                "port": port,
                "callbackUrl": format!("http://127.0.0.1:{port}{}", p.callback_path()),
            }))
            .into_response();
        }
    }
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(l) => l,
        Err(e) => {
            return Json(json!({"success": false, "reason": e.to_string()})).into_response();
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            return Json(json!({"success": false, "reason": e.to_string()})).into_response();
        }
    };
    let task = tokio::spawn(async move {
        serve_ide_listener(
            listener,
            p,
            app_state,
            crate::serve::ServeConfig::from_env(),
            std::time::Duration::from_secs(600),
        )
        .await;
        let mut guard = ide_proxy_slot(p).lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|(pt, _)| *pt == port) {
            *guard = None;
        }
    });
    *ide_proxy_slot(p).lock().unwrap_or_else(|e| e.into_inner()) =
        Some((port, task.abort_handle()));
    Json(json!({
        "success": true,
        "port": port,
        "callbackUrl": format!("http://127.0.0.1:{port}{}", p.callback_path()),
    }))
    .into_response()
}

/// GET /api/oauth/trae/start-proxy (oracle route.js start-proxy).
pub async fn trae_start_proxy(State(state): State<AppState>) -> Response {
    start_ide_proxy(IdeProvider::Trae, state).await
}

/// GET /api/oauth/windsurf/start-proxy.
pub async fn windsurf_start_proxy(State(state): State<AppState>) -> Response {
    start_ide_proxy(IdeProvider::Windsurf, state).await
}

/// GET|POST /api/oauth/trae/stop-proxy — `{success:true}`.
pub async fn trae_stop_proxy() -> Response {
    stop_ide_proxy(IdeProvider::Trae);
    Json(json!({"success": true})).into_response()
}

/// GET|POST /api/oauth/windsurf/stop-proxy.
pub async fn windsurf_stop_proxy() -> Response {
    stop_ide_proxy(IdeProvider::Windsurf);
    Json(json!({"success": true})).into_response()
}

async fn ide_register_session(
    p: IdeProvider,
    q: Map<String, Value>,
    body: axum::body::Bytes,
) -> Response {
    let body_val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let state = truthy_str(q.get("state"))
        .or_else(|| truthy_str(body_val.get("state")))
        .unwrap_or_default();
    if state.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Missing state"})),
        )
            .into_response();
    }
    Json(json!({"success": register_ide_session(p, &state)})).into_response()
}

/// POST /api/oauth/trae/register-session?state=… (or body state).
pub async fn trae_register_session(
    Query(q): Query<Map<String, Value>>,
    body: axum::body::Bytes,
) -> Response {
    ide_register_session(IdeProvider::Trae, q, body).await
}

/// POST /api/oauth/windsurf/register-session.
pub async fn windsurf_register_session(
    Query(q): Query<Map<String, Value>>,
    body: axum::body::Bytes,
) -> Response {
    ide_register_session(IdeProvider::Windsurf, q, body).await
}

fn ide_poll_status(p: IdeProvider, q: &Map<String, Value>) -> Response {
    let state = truthy_str(q.get("state")).unwrap_or_default();
    if state.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Missing state"})),
        )
            .into_response();
    }
    let session = ide_session_slot(p)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|s| s.state == state);
    let Some(session) = session else {
        return Json(json!({"status": "unknown"})).into_response();
    };
    if session.status == "done" || session.status == "error" {
        // Terminal: oracle clears the session after spreading it.
        *ide_session_slot(p)
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let mut payload = Map::new();
        payload.insert("state".into(), json!(session.state));
        payload.insert("status".into(), json!(session.status));
        payload.insert("createdAt".into(), json!(session.created_at_ms));
        if let Some(cid) = session.connection_id {
            payload.insert("connectionId".into(), cid);
        }
        if let Some(em) = session.email {
            payload.insert("email".into(), em);
        }
        if let Some(err) = session.error {
            payload.insert("error".into(), json!(err));
        }
        return Json(Value::Object(payload)).into_response();
    }
    Json(json!({"status": session.status})).into_response()
}

/// GET /api/oauth/trae/poll-status?state=… — shadows the generic
/// `{provider}/poll-status` route (which returns "unknown" for trae).
pub async fn trae_poll_status(Query(q): Query<Map<String, Value>>) -> Response {
    ide_poll_status(IdeProvider::Trae, &q)
}

/// GET /api/oauth/windsurf/poll-status?state=…
pub async fn windsurf_poll_status(Query(q): Query<Map<String, Value>>) -> Response {
    ide_poll_status(IdeProvider::Windsurf, &q)
}

/// Oracle `detectIdeInstalled` (ideDetect.js): known install paths for
/// this platform, then a PATH lookup. Returns `{installed, path}`.
fn detect_ide_installed(p: IdeProvider) -> Value {
    let name = p.id();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from(format!("/Applications/{}.app", p.label())));
    } else if cfg!(windows) {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.is_empty() {
                candidates.push(
                    PathBuf::from(local)
                        .join("Programs")
                        .join(p.label())
                        .join(format!("{}.exe", p.label())),
                );
            }
        }
        if let Ok(pf) = std::env::var("ProgramFiles") {
            if !pf.is_empty() {
                candidates.push(
                    PathBuf::from(pf)
                        .join(p.label())
                        .join(format!("{}.exe", p.label())),
                );
            }
        }
    } else {
        candidates.push(PathBuf::from(format!("/usr/bin/{name}")));
        candidates.push(PathBuf::from(format!("/usr/local/bin/{name}")));
        candidates.push(PathBuf::from(format!("/opt/{name}")));
        candidates.push(PathBuf::from(format!("/opt/{}", p.label())));
    }
    for cand in &candidates {
        if std::fs::metadata(cand).is_ok() {
            return json!({"installed": true, "path": cand.display().to_string()});
        }
    }
    // PATH lookup (oracle `which`/`where`), without spawning a shell.
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let exe = if cfg!(windows) {
                dir.join(format!("{name}.exe"))
            } else {
                dir.join(name)
            };
            if std::fs::metadata(&exe).is_ok() {
                return json!({"installed": true, "path": name});
            }
        }
    }
    json!({"installed": false, "path": Value::Null})
}

/// GET /api/oauth/trae/ide-status.
pub async fn trae_ide_status() -> Response {
    Json(detect_ide_installed(IdeProvider::Trae)).into_response()
}

/// GET /api/oauth/windsurf/ide-status.
pub async fn windsurf_ide_status() -> Response {
    Json(detect_ide_installed(IdeProvider::Windsurf)).into_response()
}

#[cfg(test)]
mod ide_listener_tests {
    use super::*;

    fn test_state() -> AppState {
        AppState {
            data_dir: None,
            store: std::sync::Arc::new(
                openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap(),
            ),
        }
    }

    async fn spawn_trae_listener(
        limits: crate::serve::ServeConfig,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        // Deterministic dispatch: no active session, so the callback
        // path answers the non-terminal "no session" page.
        *ide_session_slot(IdeProvider::Trae)
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(serve_ide_listener(
            listener,
            IdeProvider::Trae,
            test_state(),
            limits,
            std::time::Duration::from_secs(30),
        ));
        (port, task)
    }

    async fn raw_request(port: u16, raw: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_end(&mut out),
        )
        .await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn trae_callback_slowloris_cut_and_normal_flow_works() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (port, task) = spawn_trae_listener(crate::serve::ServeConfig {
            header_read_timeout: Some(std::time::Duration::from_millis(300)),
            max_connections: 8,
        })
        .await;
        // Slowloris: partial head, never terminated. Previously this
        // blocked the serial accept loop for the listener's whole
        // 600 s life (the head read had no timeout at all).
        let mut slow = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        slow.write_all(b"GET /callback HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        // Normal flow is served promptly while the slowloris is held.
        let resp = raw_request(
            port,
            "GET /callback HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("200"), "{resp}");
        assert!(resp.contains("No active Trae login session"), "{resp}");
        // The slowloris is dropped at the header budget, unanswered.
        let mut out = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            slow.read_to_end(&mut out),
        )
        .await
        .expect("slowloris callback connection not cut")
        .unwrap();
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        task.abort();
    }

    #[tokio::test]
    async fn trae_callback_connection_cap_closes_excess_and_recovers() {
        use tokio::io::AsyncWriteExt;
        let (port, task) = spawn_trae_listener(crate::serve::ServeConfig {
            header_read_timeout: Some(std::time::Duration::from_secs(30)),
            max_connections: 1,
        })
        .await;
        let mut held = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        // Partial non-terminal head: at EOF it dispatches as a 404,
        // freeing the slot without stopping the listener.
        held.write_all(b"GET /nope HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // Over cap: closed without a response.
        let resp = raw_request(
            port,
            "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(!resp.contains("404"), "over-cap request served: {resp}");
        // Freeing the slot lets normal requests through again.
        drop(held);
        let mut ok = false;
        for _ in 0..40 {
            let resp = raw_request(
                port,
                "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            )
            .await;
            if resp.contains("404") {
                ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(ok, "listener did not recover after slot freed");
        task.abort();
    }
}
