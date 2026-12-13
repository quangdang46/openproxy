#![forbid(unsafe_code)]

//! Pure path/response shaping ported from
//! `src/app/api/oauth/xiaomi-mimo/auto-import/route.js`
//! (`getCandidatePaths` over explicit platform/env params, and the
//! auth.json response branches); fs reads and the Desktop passToken
//! read stay JS.

use serde_json::{Value, json};

/// `getCandidatePaths()` (`route.js:25-47`) with `platform`/`env`
/// as parameters (JS reads `process.platform`/`process.env.APPDATA`).
/// Paths use `/` joining here; the JS `path.join` separator is
/// platform-defined and the caller maps if needed.
pub fn candidate_paths(home: &str, platform: &str, appdata: Option<&str>) -> Vec<String> {
    let mut paths = vec![format!("{home}/.local/share/mimocode/auth.json")];
    if platform == "win32" {
        let app_data = match appdata {
            Some(v) if !v.is_empty() => v.to_string(),
            _ => format!("{home}/AppData/Roaming"),
        };
        paths.push(format!("{app_data}/Xiaomi MiMo/auth.json"));
    }
    if platform == "darwin" {
        paths.push(format!(
            "{home}/Library/Application Support/mimocode/auth.json"
        ));
    }
    paths
}

/// Not-found error body (`route.js:67-72`): candidates joined by `\n`.
pub fn not_found_body(candidates: &[String]) -> Value {
    json!({
        "found": false,
        "error": format!(
            "Xiaomi MiMo Desktop auth file not found. Checked:\n{}\n\nMake sure Xiaomi MiMo Desktop is installed and you are signed in.",
            candidates.join("\n")
        ),
    })
}

/// auth.json response shaping (`route.js:85-104,123-132`): returns
/// the found body, or the `found:false` error body. The passToken
/// fields come from the caller (JS `readDesktopPassToken`, IO).
pub fn shape_found_response(auth: &Value, source: &str, pass_token: Option<&Value>) -> Value {
    let xiaomi = auth.get("xiaomi");
    let key_present = xiaomi.and_then(|x| x.get("key")).is_some_and(|k| {
        !matches!(k, Value::Null | Value::Bool(false)) && k.as_str().is_none_or(|s| !s.is_empty())
    });
    if xiaomi.is_none() || !key_present {
        return json!({
            "found": false,
            "error": "No Xiaomi credentials found in auth.json. Please sign in to Xiaomi MiMo Desktop.",
        });
    }
    let xiaomi = xiaomi.unwrap();
    // String(key).trim() (:94)
    let key = match xiaomi.get("key") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    };
    if !key.starts_with("sk-") {
        return json!({
            "found": false,
            "error": "Xiaomi key does not appear to be a valid API key (expected sk- prefix).",
        });
    }
    let metadata = xiaomi.get("metadata").filter(|m| m.is_object());
    let uid = metadata
        .and_then(|m| m.get("uid"))
        .filter(|v| !matches!(v, Value::Null | Value::Bool(false)))
        .cloned()
        .unwrap_or(Value::Null);
    let base_url = metadata
        .and_then(|m| m.get("base_url"))
        .filter(|v| {
            !matches!(v, Value::Null | Value::Bool(false))
                && v.as_str().is_none_or(|s| !s.is_empty())
        })
        .cloned()
        .unwrap_or_else(|| Value::String("https://api.xiaomimimo.com/v1".to_string()));
    let (mimo_pass_token, mimo_user_id, mimo_c_user_id) = match pass_token {
        Some(pt) => (
            pt.get("passToken").cloned().unwrap_or(Value::Null),
            pt.get("userId").cloned().unwrap_or(Value::Null),
            pt.get("cUserId").cloned().unwrap_or(Value::Null),
        ),
        None => (Value::Null, Value::Null, Value::Null),
    };
    json!({
        "found": true,
        "apiKey": key,
        "uid": uid,
        "baseUrl": base_url,
        "source": source,
        "mimoPassToken": mimo_pass_token,
        "mimoUserId": mimo_user_id,
        "mimoCUserId": mimo_c_user_id,
    })
}

/// Invalid-JSON / missing-key error bodies (`route.js:79-91`).
pub fn invalid_json_body() -> Value {
    json!({"found": false, "error": "auth.json is not valid JSON. Please sign in to Xiaomi MiMo Desktop again."})
}

/// GET handler (`route.js`) over an explicit home/platform seam.
/// `pass_token` is the Desktop cookie-store read result (injected;
/// the cookie DB read itself is platform keychain IO owned by the
/// mimo provider slice) — `None` mirrors the oracle's non-fatal
/// passToken failure (null fields).
pub async fn get_with(
    home: &str,
    platform: &str,
    appdata: Option<&str>,
    pass_token: Option<&Value>,
) -> Result<Value, String> {
    let candidates = candidate_paths(home, platform, appdata);
    let Some(auth_path) = candidates
        .iter()
        .find(|p| std::fs::File::open(p).is_ok())
        .cloned()
    else {
        return Ok(not_found_body(&candidates));
    };
    let raw = match std::fs::read_to_string(&auth_path) {
        Ok(r) => r,
        Err(e) => return Ok(json!({"found": false, "error": e.to_string(), "status": 500})),
    };
    let auth: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Ok(invalid_json_body()),
    };
    Ok(shape_found_response(&auth, &auth_path, pass_token))
}

/// GET handler — real home/platform/env.
pub async fn get(stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let appdata = std::env::var("APPDATA").ok();
    get_with(&home, platform, appdata.as_deref(), None).await
}
