//! Embedded catalog snapshots + provider classification tables used by
//! the providers/models route cores.
//!
//! - `ai-models.json`: `{alias: [{id, name}]}` extracted from the
//!   9Router registry (`open-sse/providers/registry/*.js`) — the
//!   `AI_MODELS` flat list behind `GET /api/models`.
//! - `provider-sets.json`: category/auth flag sets extracted from the
//!   same registry files (`apikey`, `freeTier`, `webCookie`,
//!   `authModesApikey`, `awsForm`).

use std::sync::LazyLock;

use serde_json::{Map, Value};

static AI_MODELS_RAW: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../ai-models.json")).expect("ai-models.json")
});

static SETS_RAW: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../provider-sets.json")).expect("provider-sets.json")
});

/// `AI_MODELS`: flat `[{provider: alias, model: id, name}]` in
/// registry order (snapshot key order preserved).
pub fn ai_models() -> Vec<Value> {
    let mut out = Vec::new();
    for (alias, models) in AI_MODELS_RAW.iter() {
        if let Some(list) = models.as_array() {
            for m in list {
                out.push(serde_json::json!({
                    "provider": alias,
                    "model": m.get("id").cloned().unwrap_or(Value::Null),
                    "name": m.get("name").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    out
}

fn set_contains(set: &Value, id: &str) -> bool {
    set.as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(id)))
}

/// `APIIKEY_PROVIDERS` membership (`byCategory("apikey")`).
pub fn is_apikey_provider(id: &str) -> bool {
    SETS_RAW.get("apikey").is_some_and(|s| set_contains(s, id))
}

/// `FREE_TIER_PROVIDERS` membership (`byCategory("freeTier")`).
pub fn is_free_tier_provider(id: &str) -> bool {
    SETS_RAW
        .get("freeTier")
        .is_some_and(|s| set_contains(s, id))
}

/// `WEB_COOKIE_PROVIDERS` membership (`byCategory("webCookie")`).
pub fn is_web_cookie_provider(id: &str) -> bool {
    SETS_RAW
        .get("webCookie")
        .is_some_and(|s| set_contains(s, id))
}

/// Provider declares an `apikey` entry in `authModes`.
pub fn supports_apikey_mode(id: &str) -> bool {
    SETS_RAW
        .get("authModesApikey")
        .is_some_and(|s| set_contains(s, id))
}

/// `usesAwsCredentialForm(provider)`: `credentialForm === "aws"`.
pub fn uses_aws_credential_form(id: &str) -> bool {
    SETS_RAW.get("awsForm").is_some_and(|s| set_contains(s, id))
}

/// `USAGE_SUPPORTED_PROVIDERS` (registry `features.usage`).
pub const USAGE_SUPPORTED: &[&str] = &[
    "antigravity",
    "claude",
    "clinepass",
    "codebuddy-cn",
    "codebuddy-intl",
    "codex",
    "commandcode",
    "cursor",
    "deepseek",
    "gemini-cli",
    "github",
    "glm-cn",
    "glm",
    "grok-cli",
    "groq",
    "kimi",
    "kiro",
    "minimax-cn",
    "minimax-code-global",
    "minimax-code",
    "minimax",
    "ollama",
    "opencode-go",
    "opencode-zen",
    "qoder-cn",
    "qoder",
    "synthetic",
    "trae",
    "vercel-ai-gateway",
    "xiaomi-mimo",
    "zed",
];

/// `USAGE_APIKEY_PROVIDERS` (registry `features.usageApikey`).
pub const USAGE_APIKEY: &[&str] = &[
    "clinepass",
    "codebuddy-cn",
    "codebuddy-intl",
    "commandcode",
    "deepseek",
    "glm-cn",
    "glm",
    "groq",
    "kimi",
    "kiro",
    "minimax-cn",
    "minimax",
    "ollama",
    "opencode-go",
    "opencode-zen",
    "qoder-cn",
    "qoder",
    "synthetic",
    "vercel-ai-gateway",
    "xiaomi-mimo",
];
