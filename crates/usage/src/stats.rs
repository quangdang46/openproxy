//! Usage dashboard shaping: period parsing (chart/stats routes share the
//! allow-list), provider display-name resolution, recent-logs limit/error
//! body, request-detail redaction, and SSE frame shaping. DB fetches and
//! the stream emitter stay JS-side.

pub mod period {
    use serde_json::{Value, json};

    /// `VALID_PERIODS` allow-list (`route.js:4`).
    pub const VALID_PERIODS: [&str; 6] = ["today", "24h", "7d", "30d", "60d", "all"];

    /// Period parsing (`route.js:9-13`): `searchParams.get("period") || "7d"`,
    /// then allow-list check. `period_param` is the raw query value
    /// (`None`/"" = absent). Returns the period or the error object.
    pub fn parse_period(period_param: Option<&str>) -> Result<String, Value> {
        let period = match period_param {
            Some(p) if !p.is_empty() => p,
            _ => "7d",
        };
        if VALID_PERIODS.contains(&period) {
            Ok(period.to_string())
        } else {
            Err(json!({"error": "Invalid period"}))
        }
    }
}

pub mod providers {
    use serde_json::{Map, Value, json};

    /// JS truthiness (`if (nodeMap[providerId])`, `if (providerConfig?.name)`).
    fn js_truthy(v: Option<&Value>) -> bool {
        match v {
            None => false,
            Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        }
    }

    /// Name resolution for one provider (`route.js:23-29`): node name
    /// wins when truthy; else the provider-config name when truthy;
    /// else the raw provider id.
    pub fn resolve_provider_name(
        provider_id: &Value,
        node_name: Option<&Value>,
        config_name: Option<&Value>,
    ) -> Value {
        if js_truthy(node_name) {
            return node_name.unwrap().clone();
        }
        if js_truthy(config_name) {
            return config_name.unwrap().clone();
        }
        provider_id.clone()
    }

    /// `{ providers: [...] }` shaping (`route.js:22-33`). `node_map`
    /// maps provider id -> node name; `config_names` maps provider id
    /// -> `getProviderByAlias(id)?.name ?? AI_PROVIDERS[id]?.name`
    /// (resolved JS-side from static constants).
    pub fn shape_providers(
        provider_ids: &[Value],
        node_map: &Value,
        config_names: &Value,
    ) -> Value {
        let providers: Vec<Value> = provider_ids
            .iter()
            .map(|id| {
                let key = match id {
                    Value::String(s) => s.as_str(),
                    _ => "",
                };
                let node_name = node_map.get(key);
                let config_name = config_names.get(key);
                let name = resolve_provider_name(id, node_name, config_name);
                let mut m = Map::new();
                m.insert("id".into(), id.clone());
                m.insert("name".into(), name);
                Value::Object(m)
            })
            .collect();
        json!({"providers": providers})
    }
}

pub mod logs {
    use serde_json::{Value, json};

    /// Fixed limit passed to `getRecentLogs` (`route.js:6`).
    pub const RECENT_LOGS_LIMIT: u32 = 200;

    /// Response shaping (`route.js:7`): the fetched logs array is
    /// returned as-is.
    pub fn shape_logs(logs: Value) -> Value {
        logs
    }

    /// Error body on fetch failure (`route.js:11`).
    pub fn logs_error() -> Value {
        json!({"error": "Failed to fetch logs"})
    }
}

pub mod details {
    use serde_json::{Value, json};

    /// Keys replaced with `{"redacted": true}` when present
    /// (`route.js:58`).
    pub const REDACTED_KEYS: &[&str] =
        &["request", "providerRequest", "providerResponse", "response"];

    /// `redactedDetails(details)`: shallow-copies each detail,
    /// replacing the four payload keys (when the key exists, even if
    /// null) with `{"redacted": true}`.
    pub fn redacted_details(details: &[Value]) -> Value {
        let mut out = Vec::with_capacity(details.len());
        for d in details {
            let mut copy = d.clone();
            if let Some(obj) = copy.as_object_mut() {
                for key in REDACTED_KEYS {
                    if obj.contains_key(*key) {
                        obj.insert((*key).to_string(), json!({"redacted": true}));
                    }
                }
            }
            out.push(copy);
        }
        Value::Array(out)
    }
}

pub mod stream {
    use serde_json::{Map, Value};

    /// `{...cachedStats, activeRequests, recentRequests, errorProvider}`
    /// overlay (`route.js:15,32`).
    pub fn overlay_quick(
        cached_stats: &Value,
        active_requests: &Value,
        recent_requests: &Value,
        error_provider: &Value,
    ) -> Value {
        let mut out = match cached_stats.as_object() {
            Some(o) => o.clone(),
            None => Map::new(),
        };
        out.insert("activeRequests".to_string(), active_requests.clone());
        out.insert("recentRequests".to_string(), recent_requests.clone());
        out.insert("errorProvider".to_string(), error_provider.clone());
        Value::Object(out)
    }

    /// Stats frame (`route.js:18,22,36`): `data: {json}\n\n`.
    pub fn stats_frame(stats: &Value) -> String {
        format!(
            "data: {}\n\n",
            serde_json::to_string(stats).unwrap_or_else(|_| "null".to_string())
        )
    }

    /// Keepalive ping (`route.js:44`).
    pub fn ping_frame() -> &'static str {
        ": ping\n\n"
    }
}
