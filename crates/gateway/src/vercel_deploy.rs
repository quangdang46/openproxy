//! Pure cores ported from
//! `src/app/api/proxy-pools/vercel-deploy/route.js` (input
//! validation, deploy payload assembly, poll verdicts, error
//! bodies, the deployed relay function source); Vercel API calls
//! and polling IO stay JS. `Date.now()` project-name fallback is
//! a parameter (`now_ms` → base36 stamp).

use serde_json::{Value, json};

/// `VERCEL_API` (`route.js:4`).
pub const VERCEL_API: &str = "https://api.vercel.com";

/// Project-name fallback (`route.js:57`): `relay-{Date.now().toString(36)}`.
pub fn fallback_project_name(now_ms: i64) -> String {
    format!("relay-{}", to_base36(now_ms))
}

fn to_base36(mut n: i64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let neg = n < 0;
    if neg {
        n = -n;
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize] as char);
        n /= 36;
    }
    if neg {
        out.push('-');
    }
    out.iter().rev().collect()
}

/// Input validation (`route.js:56-61`): rejection or resolved
/// `(vercel_token, project_name)`.
pub fn validate_input(body: &Value, now_ms: i64) -> Result<(String, String), (u16, Value)> {
    let token = body
        .get("vercelToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if token.is_empty() {
        return Err((400, json!({"error": "Vercel API token is required"})));
    }
    let name = body
        .get("projectName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_project_name(now_ms));
    Ok((token.to_string(), name))
}

/// Deploy request payload (`route.js:70-88`): 3 files + settings.
pub fn deploy_payload(project_name: &str) -> Value {
    json!({
        "name": project_name,
        "files": [
            {"file": "api/relay.js", "data": relay_function_code()},
            {"file": "package.json", "data": json!({"name": project_name, "version": "1.0.0"}).to_string()},
            {"file": "vercel.json", "data": json!({"rewrites": [{"source": "/(.*)", "destination": "/api/relay"}]}).to_string()},
        ],
        "projectSettings": {"framework": Value::Null},
        "target": "production",
    })
}

/// Upstream-failure body (`route.js:95-99`): error message or default.
pub fn upstream_error_body(err_body: &Value) -> Value {
    let msg = err_body
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Failed to create Vercel deployment");
    json!({"error": msg})
}

/// Poll verdict (`route.js:46-48`): terminal states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PollVerdict {
    Ready,
    Failed,
    Pending,
}

pub fn poll_verdict(ready_state: Option<&str>) -> PollVerdict {
    match ready_state {
        Some("READY") => PollVerdict::Ready,
        Some("ERROR") | Some("CANCELED") => PollVerdict::Failed,
        _ => PollVerdict::Pending,
    }
}

/// Poll failure message (`route.js:48`).
pub fn poll_failed_message(ready_state: &str) -> String {
    format!("Deployment failed: {ready_state}")
}

/// Deploy URL (`route.js:116`): `https://{ready.url}`.
pub fn deploy_url(ready_url: &str) -> String {
    format!("https://{ready_url}")
}

/// Catch body (`route.js:135`): message or `"Deploy failed"`.
pub fn error_body(message: Option<&str>) -> (u16, Value) {
    let m = message.filter(|s| !s.is_empty()).unwrap_or("Deploy failed");
    (500, json!({"error": m}))
}

/// The relay function source deployed to Vercel (`route.js:8-35`),
/// verbatim.
pub fn relay_function_code() -> &'static str {
    RELAY_CODE
}

const RELAY_CODE: &str = r###"
export const config = { runtime: "edge" };

export default async function handler(req) {
  const target = req.headers.get("x-relay-target");
  const relayPath = req.headers.get("x-relay-path") || "/";
  if (!target) {
    return new Response(JSON.stringify({ error: "Missing x-relay-target header" }), {
      status: 400,
      headers: { "content-type": "application/json" },
    });
  }

  const targetUrl = target.replace(/\\/$/, "") + relayPath;

  const rawHeaders = {};
  for (const [k, v] of req.headers.entries()) rawHeaders[k] = v;
  delete rawHeaders["x-relay-target"];
  delete rawHeaders["x-relay-path"];
  delete rawHeaders["host"];

  const response = await fetch(targetUrl, {
    method: req.method,
    headers: rawHeaders,
    body: req.method !== "GET" && req.method !== "HEAD" ? req.body : undefined,
    duplex: "half",
  });

  return new Response(response.body, {
    status: response.status,
    headers: response.headers,
  });
}
"###;

/// POST handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/proxy_pools_routes.rs vercel_deploy implements POST deploy"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements vercel deploy".to_string())
}
