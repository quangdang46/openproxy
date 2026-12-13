//! Reset-credit verdicts: Claude grant-consume and Codex reset-credit
//! connection guards, proxy-options shaping, auth-expired scanning, and
//! consume-result -> response mapping. DB loads, credential refresh and
//! upstream consume calls stay JS-side; handlers are documented there.

pub mod claude {
    use serde_json::{Value, json};

    fn truthy(v: Option<&Value>) -> bool {
        match v {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        }
    }

    fn get_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
        obj.get(key).and_then(Value::as_str)
    }

    /// Connection guard (`route.js:16-19`): `Ok(provider)` when the
    /// connection may consume a grant, `Err((status, body))` otherwise.
    /// `connection` is the already-loaded DB row (null = not found).
    pub fn connection_guard(connection: &Value) -> Result<String, (u16, Value)> {
        if connection.is_null() || !connection.is_object() {
            return Err((404, json!({"error": "Connection not found"})));
        }
        if get_str(connection, "provider") != Some("claude")
            || get_str(connection, "authType") != Some("oauth")
        {
            return Err((
                400,
                json!({"error": "Limit reset is only available for Claude OAuth connections."}),
            ));
        }
        Ok(get_str(connection, "provider")
            .unwrap_or_default()
            .to_string())
    }

    /// `proxyOptions` shaping (`route.js:22-28`):
    /// `enabled === true`, string fields `|| ""`, `strictProxy` false.
    pub fn proxy_options(proxy_config: &Value) -> Value {
        let s = |k: &str| -> &str { get_str(proxy_config, k).unwrap_or("") };
        json!({
            "connectionProxyEnabled": proxy_config.get("connectionProxyEnabled") == Some(&Value::Bool(true)),
            "connectionProxyUrl": s("connectionProxyUrl"),
            "connectionNoProxy": s("connectionNoProxy"),
            "vercelRelayUrl": s("vercelRelayUrl"),
            "strictProxy": false,
        })
    }

    /// Result→response mapping (`route.js:33-35`): ok passes through;
    /// 4xx status keeps, else 409; message falls back to
    /// `Reset not applied: {reason || result || "unknown"}`.
    pub fn consume_response(result: &Value) -> (u16, Value) {
        if truthy(result.get("ok")) {
            return (200, result.clone());
        }
        let status = result.get("status").and_then(Value::as_i64).unwrap_or(0);
        let status = if (400..500).contains(&status) {
            status as u16
        } else {
            409
        };
        let message = get_str(result, "message")
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let r = get_str(result, "reason")
                    .filter(|s| !s.is_empty())
                    .or_else(|| get_str(result, "result").filter(|s| !s.is_empty()))
                    .unwrap_or("unknown");
                Some(format!("Reset not applied: {r}"))
            })
            .unwrap();
        let mut body = match result.as_object() {
            Some(o) => o.clone(),
            None => serde_json::Map::new(),
        };
        body.insert("message".to_string(), json!(message));
        (status, Value::Object(body))
    }
}

pub mod codex {
    use serde_json::{Value, json};

    /// `AUTH_EXPIRED_PATTERNS` (`route.js:9`).
    pub const AUTH_EXPIRED_PATTERNS: &[&str] = &[
        "expired",
        "authentication",
        "unauthorized",
        "401",
        "re-authorize",
    ];

    fn truthy(v: Option<&Value>) -> bool {
        match v {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        }
    }

    fn get_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
        obj.get(key).and_then(Value::as_str)
    }

    fn js_string(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Null => "null".to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            _ => serde_json::to_string(v).unwrap_or_default(),
        }
    }

    /// `isAuthExpiredResult` (`route.js:11-16`): any of
    /// message/code/raw.detail/raw.error (JS-truthy only), stringified
    /// + lowercased, containing an auth-expired pattern.
    pub fn is_auth_expired_result(result: &Value) -> bool {
        let raw = result.get("raw");
        let candidates = [
            result.get("message"),
            result.get("code"),
            raw.and_then(|r| r.get("detail")),
            raw.and_then(|r| r.get("error")),
        ];
        candidates.iter().copied().filter(|v| truthy(*v)).any(|v| {
            let s = js_string(v.unwrap()).to_lowercase();
            AUTH_EXPIRED_PATTERNS.iter().any(|p| s.contains(p))
        })
    }

    /// `isAuthExpiredError` (`route.js:18-20`).
    pub fn is_auth_expired_error(message: Option<&str>) -> bool {
        match message {
            Some(m) => is_auth_expired_result(&json!({"message": m})),
            None => false,
        }
    }

    /// Connection guard (`route.js:50-64`, DB load excluded):
    /// `Ok((is_oauth,))`-style verdict — returns the auth-type flags
    /// or the rejection `(status, body)`.
    pub fn connection_guard(connection: &Value) -> Result<(bool, bool), (u16, Value)> {
        if connection.is_null() || !connection.is_object() {
            return Err((404, json!({"error": "Connection not found"})));
        }
        if get_str(connection, "provider") != Some("codex") {
            return Err((
                400,
                json!({"error": "Codex reset credits are only available for Codex connections."}),
            ));
        }
        let auth = get_str(connection, "authType").unwrap_or_default();
        let is_oauth = auth == "oauth";
        let is_access_token = auth == "access_token";
        if !is_oauth && !is_access_token {
            return Err((
                400,
                json!({"error": "Codex reset credits require an OAuth or access-token connection."}),
            ));
        }
        Ok((is_oauth, is_access_token))
    }

    /// `proxyOptions` shaping (`route.js:67-73`).
    pub fn proxy_options(proxy_config: &Value) -> Value {
        let s = |k: &str| -> &str { get_str(proxy_config, k).unwrap_or("") };
        json!({
            "connectionProxyEnabled": proxy_config.get("connectionProxyEnabled") == Some(&Value::Bool(true)),
            "connectionProxyUrl": s("connectionProxyUrl"),
            "connectionNoProxy": s("connectionNoProxy"),
            "vercelRelayUrl": s("vercelRelayUrl"),
            "strictProxy": false,
        })
    }

    /// `getResponseForConsumeResult` (`route.js:22-48`):
    /// `redeem_request_id` is the server-generated UUID (parameter).
    pub fn consume_response(result: &Value, redeem_request_id: &str) -> (u16, Value) {
        if truthy(result.get("ok")) {
            return (
                200,
                json!({
                    "code": result.get("code").cloned().unwrap_or(Value::Null),
                    "reset": true,
                    "windows_reset": result.get("windowsReset").cloned().unwrap_or(Value::Null),
                    "redeemRequestId": redeem_request_id,
                    "credit": result.get("raw").and_then(|r| r.get("credit")).cloned().unwrap_or(Value::Null),
                }),
            );
        }
        if truthy(result.get("noCredit")) {
            return (
                409,
                json!({
                    "code": "no_credit",
                    "reset": false,
                    "windows_reset": result.get("windowsReset").cloned().unwrap_or(Value::Null),
                    "message": "No Codex reset credits available.",
                }),
            );
        }
        let status = result.get("status").and_then(Value::as_i64).unwrap_or(0);
        let status = if (400..500).contains(&status) {
            status as u16
        } else {
            502
        };
        let message = get_str(result, "message")
            .filter(|m| !m.is_empty())
            .unwrap_or("Codex reset credit consume returned an unexpected response.");
        (
            status,
            json!({
                "code": get_str(result, "code").filter(|c| !c.is_empty()).unwrap_or("unknown_response"),
                "reset": false,
                "windows_reset": result.get("windowsReset").cloned().unwrap_or(Value::Null),
                "message": message,
            }),
        )
    }
}
