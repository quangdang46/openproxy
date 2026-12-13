#![forbid(unsafe_code)]

//! Pure cores ported from
//! `src/app/api/settings/proxy-test/route.js` (request shaping +
//! result/error response shaping); the probe itself stays JS.

use serde_json::{Value, json};

/// Probe input (`route.js:8-12`): the three fields pass through
/// under exactly these keys (absent → null).
pub fn probe_input(body: &Value) -> Value {
    json!({
        "proxyUrl": body.get("proxyUrl").cloned().unwrap_or(Value::Null),
        "testUrl": body.get("testUrl").cloned().unwrap_or(Value::Null),
        "timeoutMs": body.get("timeoutMs").cloned().unwrap_or(Value::Null),
    })
}

/// Failure shaping (`route.js:17-20`): status is the numeric
/// result status else 500; error falls back to `"Proxy test failed"`.
pub fn failure_body(result: &Value) -> (u16, Value) {
    let status = result
        .get("status")
        .and_then(Value::as_u64)
        .map(|n| n as u16)
        .unwrap_or(500);
    let error = result
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Proxy test failed");
    (status, json!({"ok": false, "error": error}))
}

/// Catch shaping (`route.js:22-24`): `AbortError` → timeout text.
pub fn catch_body(name: Option<&str>, message: Option<&str>) -> Value {
    let error = if name == Some("AbortError") {
        "Proxy test timed out".to_string()
    } else {
        match message {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => "Proxy test failed".to_string(),
        }
    };
    json!({"ok": false, "error": error})
}

/// `testProxyUrl` (`src/lib/network/proxyTest.js`): HEAD `testUrl`
/// (default https://google.com/) through `proxyUrl`, timeout clamped
/// to 30s (default 8s). Returns the oracle result object
/// (`{ok,status,statusText,url,elapsedMs}` or `{ok:false,status,error}`).
pub async fn test_proxy_url(body: &Value) -> Value {
    let input = probe_input(body);
    let proxy_url = input
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if proxy_url.is_empty() {
        return json!({"ok": false, "status": 400, "error": "proxyUrl is required"});
    }
    let test_url = input
        .get("testUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://google.com/")
        .to_string();
    let timeout_ms = match input.get("timeoutMs").and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }) {
        Some(n) if n.is_finite() && n > 0.0 => (n.min(30_000.0)) as u64,
        _ => 8_000,
    };
    let proxy = match reqwest::Proxy::all(&proxy_url) {
        Ok(p) => p,
        Err(e) => {
            return json!({"ok": false, "status": 400, "error": format!("Invalid proxy URL: {e}")});
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .no_proxy()
        .proxy(proxy)
        .build()
    {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "status": 500, "error": e.to_string()}),
    };
    let started = std::time::Instant::now();
    match client
        .head(&test_url)
        .header("User-Agent", "9Router")
        .send()
        .await
    {
        Ok(res) => json!({
            "ok": res.status().is_success(),
            "status": res.status().as_u16(),
            "statusText": res.status().canonical_reason().unwrap_or_default(),
            "url": test_url,
            "elapsedMs": started.elapsed().as_millis() as u64,
        }),
        Err(e) => json!({
            "ok": false,
            "status": 500,
            "error": if e.is_timeout() {
                "Proxy test timed out".to_string()
            } else {
                e.to_string()
            },
        }),
    }
}

/// POST handler (`route.js`): probe, then oracle response shaping —
/// ok results pass through; failures map via [`failure_body`].
/// Returns `{status, body}` for the HTTP layer.
pub async fn post(request: Value) -> Result<Value, String> {
    let body = request.get("body").cloned().unwrap_or(request);
    let result = test_proxy_url(&body).await;
    if result.get("ok") == Some(&Value::Bool(true)) {
        return Ok(json!({"status": 200, "body": result}));
    }
    let (status, shaped) = failure_body(&result);
    Ok(json!({"status": status, "body": shaped}))
}
