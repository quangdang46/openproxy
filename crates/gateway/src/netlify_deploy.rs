//! Pure helper ported from
//! `src/app/api/proxy-pools/netlify-deploy/route.js`
//! (`sanitizeSiteName`); the POST handler (network IO) stays JS.

use serde_json::Value;

/// `sanitizeSiteName(raw)` (`route.js:13`): trim/lowercase,
/// non-`[a-z0-9-]` → `-`, collapse `-` runs, strip edge hyphens.
/// Empty results fall back to `relay-<base36(Date.now())>` in JS;
/// the timestamp is a parameter here so the helper stays pure.
pub fn sanitize_site_name(raw: &Value, fallback_stamp: &str) -> String {
    let fallback = format!("relay-{fallback_stamp}");
    let Some(s) = raw.as_str() else {
        return fallback;
    };
    let name = s.trim().to_lowercase();
    if name.is_empty() {
        return fallback;
    }
    let mut cleaned = String::with_capacity(name.len());
    let mut last_dash = false;
    for c in name.chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
            c
        } else {
            '-'
        };
        if c == '-' {
            if last_dash {
                continue;
            }
            last_dash = true;
        } else {
            last_dash = false;
        }
        cleaned.push(c);
    }
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        fallback
    } else {
        cleaned.to_string()
    }
}

/// POST handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/proxy_pools_routes.rs netlify_deploy implements POST deploy"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements netlify deploy".to_string())
}
