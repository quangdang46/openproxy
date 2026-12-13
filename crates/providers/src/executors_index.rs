#![forbid(unsafe_code)]

use serde_json::Value;

/// Own keys of the `executors` map literal (`open-sse/executors/index.js:38-92`).
pub const SPECIALIZED_EXECUTORS: &[&str] = &[
    "antigravity",
    "azure",
    "gemini-cli",
    "github",
    "iflow",
    "qoder",
    "qoder-cn",
    "kiro",
    "kimchi",
    "codex",
    "cursor",
    "cu",
    "vertex",
    "vertex-partner",
    "opencode",
    "opencode-go",
    "opencode-zen",
    "grok-web",
    "grok-cli",
    "gcli",
    "gb",
    "perplexity-web",
    "deepseek-web",
    "gemini-web",
    "muse-web",
    "veoaifree-web",
    "veo-free",
    "uc-web",
    "chatgpt-web",
    "ollama-local",
    "commandcode",
    "xiaomi-tokenplan",
    "xiaomi-mimo",
    "mimo-free",
    "mmf",
    "codebuddy-cn",
    "codebuddy-intl",
    "trae",
    "zed",
    "windsurf",
    "minimax-code",
    "minimax-code-global",
    "devin-cli",
    "bedrock",
    "br",
    "bedrock-xai",
    "brx",
];

/// `Object.prototype` members reachable through `executors[provider]`.
pub const OBJECT_PROTOTYPE_PROPS: &[&str] = &[
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "__proto__",
];

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

/// JS `ToPropertyKey` → `ToString` for the bracket lookup `executors[provider]`.
fn to_property_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    to_property_key(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$num") {
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .map(|s| match s {
                        "NaN" => f64::NAN,
                        "Infinity" => f64::INFINITY,
                        "-Infinity" => f64::NEG_INFINITY,
                        "-0" => -0.0,
                        _ => s.parse::<f64>().unwrap_or(f64::NAN),
                    })
                    .unwrap_or(f64::NAN);
                js_values::js::number_to_string(n)
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else {
                // Plain objects/arrays without a custom toString → "[object Object]".
                "[object Object]".to_string()
            }
        }
    }
}

/// Canonical executor class per specialized key (`executors/index.js:38-92`
/// map literal; aliases share the class of their target).
fn executor_class(key: &str) -> Option<&'static str> {
    Some(match key {
        "antigravity" => "AntigravityExecutor",
        "azure" => "AzureExecutor",
        "gemini-cli" => "GeminiCLIExecutor",
        "github" => "GithubExecutor",
        "iflow" => "IFlowExecutor",
        "qoder" | "qoder-cn" => "QoderExecutor",
        "kiro" => "KiroExecutor",
        "kimchi" => "KimchiExecutor",
        "codex" => "CodexExecutor",
        "cursor" | "cu" => "CursorExecutor",
        "vertex" | "vertex-partner" => "VertexExecutor",
        "opencode" => "OpenCodeExecutor",
        "opencode-go" => "OpenCodeGoExecutor",
        "opencode-zen" => "OpenCodeZenExecutor",
        "grok-web" => "GrokWebExecutor",
        "grok-cli" | "gcli" | "gb" => "GrokCliExecutor",
        "perplexity-web" => "PerplexityWebExecutor",
        "deepseek-web" => "DeepSeekWebExecutor",
        "gemini-web" => "GeminiWebExecutor",
        "muse-web" => "MuseWebExecutor",
        "veoaifree-web" | "veo-free" => "VeoAiFreeWebExecutor",
        "uc-web" => "UcWebExecutor",
        "chatgpt-web" => "ChatGptWebExecutor",
        "ollama-local" => "OllamaLocalExecutor",
        "commandcode" => "CommandCodeExecutor",
        "xiaomi-tokenplan" => "XiaomiTokenplanExecutor",
        "xiaomi-mimo" => "XiaomiMimoExecutor",
        "mimo-free" | "mmf" => "MimoFreeExecutor",
        "codebuddy-cn" => "CodeBuddyExecutor",
        "codebuddy-intl" => "CodeBuddyIntlExecutor",
        "trae" => "TraeExecutor",
        "zed" => "ZedExecutor",
        "windsurf" => "WindsurfExecutor",
        "minimax-code" | "minimax-code-global" => "MinimaxCodeExecutor",
        "devin-cli" => "DevinCliExecutor",
        "bedrock" | "br" | "bedrock-xai" | "brx" => "BedrockExecutor",
        _ => return None,
    })
}

/// Port of `getExecutor` (`executors/index.js:96-100`) as a dispatch
/// descriptor: JS returns a live executor instance, which cannot cross
/// as a `Value`; this returns `{provider, executor, specialized}` where
/// `executor` is the class the JS map/default-cache would instantiate
/// (`DefaultExecutor` for unknown providers, cached per provider in JS).
/// Hosts dispatch on `executor`/`specialized` instead of an instance.
pub fn get_executor(provider: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = if is_undef(&provider) {
        "undefined".to_string()
    } else {
        to_property_key(&provider)
    };
    let (executor, specialized) = match executor_class(&key) {
        Some(class) => (class, true),
        None => ("DefaultExecutor", false),
    };
    Ok(serde_json::json!({
        "provider": key,
        "executor": executor,
        "specialized": specialized,
    }))
}

/// Port of `hasSpecializedExecutor` (`open-sse/executors/index.js:100`).
pub fn has_specialized_executor(provider: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = if is_undef(&provider) {
        // ToPropertyKey(undefined) → "undefined"
        "undefined".to_string()
    } else {
        to_property_key(&provider)
    };
    Ok(Value::Bool(
        SPECIALIZED_EXECUTORS.contains(&key.as_str())
            || OBJECT_PROTOTYPE_PROPS.contains(&key.as_str()),
    ))
}
